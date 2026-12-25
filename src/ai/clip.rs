use crate::ai::hardware::PerfProfile;
use crate::ai::pool::SessionPool;
use crate::ai::tokenizer::SimpleTokenizer;
use anyhow::{Context, Result};
use image::DynamicImage;
use ndarray::Array4;
use ort::environment::Environment;
use ort::ep;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use parking_lot::Mutex;
use serde::Deserialize;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Deserialize)]
struct ClipModelConfig {
    #[serde(default)]
    model_family: String,
    #[serde(default = "default_img_size")]
    image_size: u32,
    #[serde(default = "default_mean")]
    mean: [f32; 3],
    #[serde(default = "default_std")]
    std: [f32; 3],
}

fn default_img_size() -> u32 {
    224
}
fn default_mean() -> [f32; 3] {
    [0.48145466, 0.4578275, 0.40821073]
}
fn default_std() -> [f32; 3] {
    [0.26862954, 0.26130258, 0.27577711]
}

struct BatchReq {
    pixels: Vec<f32>, // 3 * sz * sz
    reply: mpsc::SyncSender<Result<Vec<f32>>>,
}

enum ImageExecutor {
    /// Lock-free CPU SessionPool: N concurrent sessions running with tuned `intra_threads`.
    CpuPool(SessionPool<Session>),
    /// Dedicated single-queue Fixed-Batch DirectML GPU thread:
    /// Never changes tensor batch dimension -> 100% immune to DirectML dynamic-shape recompilation stalls!
    DirectMlBatcher {
        tx: Mutex<Option<mpsc::Sender<BatchReq>>>,
        handle: Mutex<Option<std::thread::JoinHandle<()>>>,
    },
}

impl Drop for ImageExecutor {
    fn drop(&mut self) {
        if let ImageExecutor::DirectMlBatcher { tx, handle } = self {
            // Closing sender terminates the background GPU thread cleanly
            let _ = tx.lock().take();
            if let Some(h) = handle.lock().take() {
                let _ = h.join();
            }
        }
    }
}

/// Lightweight image-only CLIP handle used during hardware auto-tuning so we never waste
/// seconds reloading the 270MB text encoder & 32MB tokenizer for every benchmark candidate.
pub struct ClipImageOnly {
    image_exec: ImageExecutor,
    image_size: u32,
    mean: [f32; 3],
    std: [f32; 3],
    image_output_idx: usize,
}

impl ClipImageOnly {
    pub fn try_load(
        env: &Environment,
        models_root: &Path,
        clip_dir: &Path,
        profile: &PerfProfile,
    ) -> Result<Option<Self>> {
        let Some(img_path) = find_first_existing(
            clip_dir,
            &["image_encoder.onnx", "visual.onnx", "vision_model.onnx", "vision.onnx"],
        ) else {
            return Ok(None);
        };

        let cfg: ClipModelConfig = clip_dir
            .join("config.json")
            .exists()
            .then(|| std::fs::read_to_string(clip_dir.join("config.json")).ok())
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(ClipModelConfig {
                model_family: String::new(),
                image_size: default_img_size(),
                mean: default_mean(),
                std: default_std(),
            });

        let use_dml = profile.clip_backend == "directml"
            && cfg!(target_os = "windows")
            && models_root.join("DirectML.dll").exists();

        let (image_exec, image_output_idx) = if use_dml {
            let mut dml_sess = build_session(env, models_root, &img_path, 1, true)?;
            let out_idx = pick_pooled_output_idx(&dml_sess);
            let batch_size = profile.clip_batch_size.clamp(1, 8);
            let sz = cfg.image_size as usize;
            let (tx, rx) = mpsc::channel::<BatchReq>();
            let handle = std::thread::Builder::new()
                .name("lumina-dml-bench".into())
                .spawn(move || {
                    run_fixed_batch_gpu_loop(&mut dml_sess, out_idx, sz, batch_size, false, rx);
                })?;
            (
                ImageExecutor::DirectMlBatcher {
                    tx: Mutex::new(Some(tx)),
                    handle: Mutex::new(Some(handle)),
                },
                out_idx,
            )
        } else {
            let (pool, out_idx) = build_cpu_clip_pool(
                env,
                models_root,
                &img_path,
                profile.clip_workers,
                profile.intra_threads,
            )?;
            (ImageExecutor::CpuPool(pool), out_idx)
        };

        Ok(Some(Self {
            image_exec,
            image_size: cfg.image_size,
            mean: cfg.mean,
            std: cfg.std,
            image_output_idx,
        }))
    }

    pub fn encode_image(&self, img: &DynamicImage) -> Result<Vec<f32>> {
        encode_with_executor(
            &self.image_exec,
            img,
            self.image_size,
            self.mean,
            self.std,
            self.image_output_idx,
        )
    }
}

pub struct ClipEngine {
    image_exec: ImageExecutor,
    text_session: Mutex<Session>,
    tokenizer: SimpleTokenizer,
    image_size: u32,
    mean: [f32; 3],
    std: [f32; 3],
    image_output_idx: usize,
    text_output_idx: usize,
    pub is_siglip: bool,
    pub active_backend: String,
    pub model_name: String,
}

impl ClipEngine {
    pub fn try_load(
        env: &Environment,
        models_root: &Path,
        clip_dir: &Path,
        profile: &PerfProfile,
    ) -> Result<Option<Self>> {
        let img_path = find_first_existing(
            clip_dir,
            &["image_encoder.onnx", "visual.onnx", "vision_model.onnx", "vision.onnx"],
        );
        let txt_path = find_first_existing(
            clip_dir,
            &["text_encoder.onnx", "textual.onnx", "text_model.onnx", "text.onnx"],
        );
        let tok_path = clip_dir.join("tokenizer.json");

        let (Some(img_path), Some(txt_path)) = (img_path, txt_path) else {
            return Ok(None);
        };
        if !tok_path.exists() {
            tracing::warn!(
                "CLIP ONNX files found in {}, but tokenizer.json is missing",
                clip_dir.display()
            );
            return Ok(None);
        }

        let cfg: ClipModelConfig = clip_dir
            .join("config.json")
            .exists()
            .then(|| std::fs::read_to_string(clip_dir.join("config.json")).ok())
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(ClipModelConfig {
                model_family: String::new(),
                image_size: default_img_size(),
                mean: default_mean(),
                std: default_std(),
            });

        let tokenizer = SimpleTokenizer::from_file(&tok_path)?;
        let is_siglip = cfg.model_family.to_lowercase().contains("siglip");

        // Text encoder is always lightweight CPU (4T optimal on modern CPUs, avoids DirectML UINT8 stall)
        let txt_threads = profile.intra_threads.max(2).min(4);
        let text_session = build_session(env, models_root, &txt_path, txt_threads, false)?;
        let text_output_idx = pick_pooled_output_idx(&text_session);

        // Image encoder: either Fixed-Batch DirectML dedicated worker OR lock-free CPU SessionPool!
        let use_dml = profile.clip_backend == "directml"
            && cfg!(target_os = "windows")
            && models_root.join("DirectML.dll").exists();

        let (image_exec, image_output_idx, active_backend) = if use_dml {
            match build_session(env, models_root, &img_path, 1, true) {
                Ok(mut dml_sess) => {
                    let out_idx = pick_pooled_output_idx(&dml_sess);
                    let batch_size = profile.clip_batch_size.clamp(1, 8);
                    let sz = cfg.image_size as usize;
                    let (tx, rx) = mpsc::channel::<BatchReq>();

                    let handle = std::thread::Builder::new()
                        .name("lumina-dml-clip".into())
                        .spawn(move || {
                            run_fixed_batch_gpu_loop(&mut dml_sess, out_idx, sz, batch_size, true, rx);
                        })?;

                    (
                        ImageExecutor::DirectMlBatcher {
                            tx: Mutex::new(Some(tx)),
                            handle: Mutex::new(Some(handle)),
                        },
                        out_idx,
                        format!("DirectML iGPU (fixed batch={batch_size})"),
                    )
                }
                Err(e) => {
                    tracing::warn!("DirectML CLIP load failed ({e}), falling back to CPU pool");
                    let (pool, out_idx) = build_cpu_clip_pool(
                        env,
                        models_root,
                        &img_path,
                        profile.clip_workers,
                        profile.intra_threads,
                    )?;
                    (
                        ImageExecutor::CpuPool(pool),
                        out_idx,
                        format!("CPU ({}w x {}T)", profile.clip_workers, profile.intra_threads),
                    )
                }
            }
        } else {
            let (pool, out_idx) = build_cpu_clip_pool(
                env,
                models_root,
                &img_path,
                profile.clip_workers,
                profile.intra_threads,
            )?;
            (
                ImageExecutor::CpuPool(pool),
                out_idx,
                format!("CPU ({}w x {}T)", profile.clip_workers, profile.intra_threads),
            )
        };

        let model_name = if !cfg.model_family.is_empty() {
            format!("{} ({}px · {})", cfg.model_family, cfg.image_size, active_backend)
        } else {
            format!("clip ({active_backend})")
        };

        Ok(Some(Self {
            image_exec,
            text_session: Mutex::new(text_session),
            tokenizer,
            image_size: cfg.image_size,
            mean: cfg.mean,
            std: cfg.std,
            image_output_idx,
            text_output_idx,
            is_siglip,
            active_backend,
            model_name,
        }))
    }

    pub fn encode_image(&self, img: &DynamicImage) -> Result<Vec<f32>> {
        encode_with_executor(
            &self.image_exec,
            img,
            self.image_size,
            self.mean,
            self.std,
            self.image_output_idx,
        )
    }

    pub fn encode_text(&self, text: &str) -> Result<Vec<f32>> {
        let base = if self.is_siglip {
            text.trim().to_lowercase()
        } else {
            text.trim().to_string()
        };
        let v1 = self.encode_text_raw(&base)?;
        if !self.is_siglip || base.is_empty() {
            return Ok(v1);
        }

        // Light dual-prompt ensemble (SigLIP 2 best practice): sharply separates real scenes from text documents
        let has_cjk = base.chars().any(|c| matches!(c as u32, 0x4E00..=0x9FFF));
        let templated = if has_cjk && !base.contains("照片") && !base.contains("图片") {
            Some(format!("这是一张{base}的照片"))
        } else if !has_cjk && !base.contains("photo") && !base.contains("image") {
            Some(format!("a photo of {base}"))
        } else {
            None
        };

        if let Some(t) = templated {
            if let Ok(v2) = self.encode_text_raw(&t) {
                if v1.len() == v2.len() {
                    let avg: Vec<f32> = v1.iter().zip(&v2).map(|(a, b)| a * 0.45 + b * 0.55).collect();
                    return Ok(l2_normalize(&avg));
                }
            }
        }
        Ok(v1)
    }

    fn encode_text_raw(&self, prepared: &str) -> Result<Vec<f32>> {
        let (ids, mask) = self.tokenizer.encode(prepared);
        let seq_len = ids.len();

        let mut sess = self.text_session.lock();
        let input_names: Vec<String> = sess.inputs().iter().map(|i| i.name().to_string()).collect();

        let ids_arr = ndarray::Array2::from_shape_vec((1, seq_len), ids)?;
        let ids_tensor = Tensor::from_array(ids_arr)?;

        let mut inputs = vec![(
            input_names
                .first()
                .cloned()
                .unwrap_or_else(|| "input_ids".to_string()),
            ids_tensor.into_dyn(),
        )];

        if let Some(mask_name) = input_names
            .iter()
            .find(|n| n.contains("mask") || n.contains("attention"))
        {
            let mask_arr = ndarray::Array2::from_shape_vec((1, seq_len), mask)?;
            let mask_tensor = Tensor::from_array(mask_arr)?;
            inputs.push((mask_name.clone(), mask_tensor.into_dyn()));
        }

        let outputs = sess.run(inputs)?;
        let (_, data) = outputs[self.text_output_idx].try_extract_tensor::<f32>()?;
        Ok(l2_normalize(data))
    }
}

fn encode_with_executor(
    exec: &ImageExecutor,
    img: &DynamicImage,
    image_size: u32,
    mean: [f32; 3],
    std: [f32; 3],
    image_output_idx: usize,
) -> Result<Vec<f32>> {
    let sz = image_size as usize;
    let pixels = preprocess_image_chw(img, image_size, mean, std);

    match exec {
        ImageExecutor::CpuPool(pool) => {
            let arr = Array4::from_shape_vec((1, 3, sz, sz), pixels)?;
            let input_tensor = Tensor::from_array(arr)?;
            let mut sess = pool.acquire();
            let input_name = sess
                .inputs()
                .first()
                .map(|i| i.name().to_string())
                .unwrap_or_else(|| "pixel_values".to_string());
            let outputs = sess.run(vec![(input_name, input_tensor.into_dyn())])?;
            let (_, data) = outputs[image_output_idx].try_extract_tensor::<f32>()?;
            Ok(l2_normalize(data))
        }
        ImageExecutor::DirectMlBatcher { tx, .. } => {
            let sender = tx
                .lock()
                .clone()
                .context("DirectML batcher channel closed")?;
            let (rtx, rrx) = mpsc::sync_channel(1);
            sender
                .send(BatchReq { pixels, reply: rtx })
                .map_err(|_| anyhow::anyhow!("DirectML batcher thread exited"))?;
            rrx.recv()
                .map_err(|_| anyhow::anyhow!("DirectML batcher dropped reply"))?
        }
    }
}

/// Dedicated DirectML Micro-Batching loop:
/// Collects up to `batch_size` images (waiting up to 35ms for peers), pads any partial batch
/// to the EXACT fixed `[batch_size, 3, sz, sz]` shape, executes once on GPU, and replies!
fn run_fixed_batch_gpu_loop(
    sess: &mut Session,
    out_idx: usize,
    sz: usize,
    batch_size: usize,
    prewarm: bool,
    rx: mpsc::Receiver<BatchReq>,
) {
    let input_name = sess
        .inputs()
        .first()
        .map(|i| i.name().to_string())
        .unwrap_or_else(|| "pixel_values".to_string());
    let stride = 3 * sz * sz;

    // Pre-compile fixed-shape DirectML shaders silently in the background right after server start
    if prewarm {
        if let Ok(arr) = Array4::<f32>::from_shape_vec((batch_size, 3, sz, sz), vec![0.0f32; batch_size * stride]) {
            if let Ok(tensor) = Tensor::from_array(arr) {
                let t0 = Instant::now();
                if sess.run(vec![(input_name.clone(), tensor.into_dyn())]).is_ok() {
                    tracing::info!(
                        "DirectML CLIP GPU shaders pre-warmed (fixed batch={batch_size}) in {:.2}s",
                        t0.elapsed().as_secs_f64()
                    );
                }
            }
        }
    }

    while let Ok(first) = rx.recv() {
        let mut batch = Vec::with_capacity(batch_size);
        batch.push(first);

        if batch_size > 1 {
            let deadline = Instant::now() + Duration::from_millis(35);
            while batch.len() < batch_size {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                match rx.recv_timeout(rem) {
                    Ok(req) => batch.push(req),
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }

        // Always allocate EXACT fixed `[batch_size, 3, sz, sz]` so DirectML never recompiles!
        let mut flat = vec![0.0f32; batch_size * stride];
        for (bi, req) in batch.iter().enumerate() {
            if req.pixels.len() == stride {
                flat[bi * stride..(bi + 1) * stride].copy_from_slice(&req.pixels);
            }
        }

        let res = Array4::from_shape_vec((batch_size, 3, sz, sz), flat)
            .map_err(anyhow::Error::from)
            .and_then(|arr| {
                let tensor = Tensor::from_array(arr)?;
                let outputs = sess.run(vec![(input_name.clone(), tensor.into_dyn())])?;
                let (_, data) = outputs[out_idx].try_extract_tensor::<f32>()?;
                let dim = data.len() / batch_size.max(1);
                if dim == 0 {
                    anyhow::bail!("Empty output tensor from DirectML CLIP");
                }
                let mut vecs = Vec::with_capacity(batch.len());
                for bi in 0..batch.len() {
                    vecs.push(l2_normalize(&data[bi * dim..(bi + 1) * dim]));
                }
                Ok(vecs)
            });

        match res {
            Ok(vecs) => {
                for (req, vec) in batch.into_iter().zip(vecs.into_iter()) {
                    let _ = req.reply.send(Ok(vec));
                }
            }
            Err(err) => {
                let msg = err.to_string();
                for req in batch {
                    let _ = req.reply.send(Err(anyhow::anyhow!("{msg}")));
                }
            }
        }
    }
}

fn build_cpu_clip_pool(
    env: &Environment,
    models_root: &Path,
    img_path: &Path,
    workers: usize,
    intra_threads: usize,
) -> Result<(SessionPool<Session>, usize)> {
    let count = workers.clamp(1, 8);
    let mut sessions = Vec::with_capacity(count);
    for _ in 0..count {
        sessions.push(build_session(env, models_root, img_path, intra_threads, false)?);
    }
    let out_idx = pick_pooled_output_idx(&sessions[0]);
    Ok((SessionPool::new(sessions), out_idx))
}

fn preprocess_image_chw(img: &DynamicImage, sz: u32, mean: [f32; 3], std: [f32; 3]) -> Vec<f32> {
    let resized = img
        .resize_exact(sz, sz, image::imageops::FilterType::Triangle)
        .to_rgb8();
    let s = sz as usize;
    let plane = s * s;
    let mut out = vec![0.0f32; 3 * plane];
    for y in 0..s {
        for x in 0..s {
            let p = resized.get_pixel(x as u32, y as u32);
            let idx = y * s + x;
            out[idx] = (p[0] as f32 / 255.0 - mean[0]) / std[0];
            out[plane + idx] = (p[1] as f32 / 255.0 - mean[1]) / std[1];
            out[2 * plane + idx] = (p[2] as f32 / 255.0 - mean[2]) / std[2];
        }
    }
    out
}

fn pick_pooled_output_idx(sess: &Session) -> usize {
    let outs = sess.outputs();
    for (idx, o) in outs.iter().enumerate() {
        let n = o.name().to_lowercase();
        if n.contains("pooler") || n.contains("embeds") || n.contains("projection") {
            return idx;
        }
    }
    if outs.len() > 1 {
        outs.len() - 1
    } else {
        0
    }
}

pub fn build_session(
    env: &Environment,
    models_root: &Path,
    path: &Path,
    threads: usize,
    allow_directml: bool,
) -> Result<Session> {
    let mut eps = Vec::new();
    #[cfg(target_os = "windows")]
    {
        if models_root.join("onnxruntime_providers_openvino.dll").exists() {
            eps.push(ep::OpenVINO::default().build());
        }
        if allow_directml && models_root.join("DirectML.dll").exists() {
            eps.push(ep::DirectML::default().with_device_id(0).build());
        }
    }
    let _ = models_root;
    eps.push(ep::CPU::default().build());

    let mut builder = Session::builder(env)
        .map_err(|e| anyhow::anyhow!("Session builder failed: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| anyhow::anyhow!("Opt level failed: {e}"))?
        .with_intra_threads(threads.max(1))
        .map_err(|e| anyhow::anyhow!("Threads config failed: {e}"))?;

    if allow_directml {
        // Microsoft DirectML best practices: disable memory pattern & parallel execution
        builder = builder
            .with_memory_pattern(false)
            .map_err(|e| anyhow::anyhow!("Mem pattern config failed: {e}"))?
            .with_parallel_execution(false)
            .map_err(|e| anyhow::anyhow!("Parallel exec config failed: {e}"))?;
    }

    let mut builder = builder
        .with_execution_providers(eps)
        .map_err(|e| anyhow::anyhow!("EP config failed: {e}"))?;
    let sess = builder
        .commit_from_file(path)
        .with_context(|| format!("Failed to load ONNX model {}", path.display()))?;
    Ok(sess)
}

fn find_first_existing(dir: &Path, candidates: &[&str]) -> Option<std::path::PathBuf> {
    candidates.iter().map(|c| dir.join(c)).find(|p| p.exists())
}

pub fn l2_normalize(v: &[f32]) -> Vec<f32> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-8 {
        v.iter().map(|x| x / norm).collect()
    } else {
        v.to_vec()
    }
}
