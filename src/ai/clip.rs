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

pub struct ClipEngine {
    image_session: Mutex<Session>,
    text_session: Mutex<Session>,
    tokenizer: SimpleTokenizer,
    image_size: u32,
    mean: [f32; 3],
    std: [f32; 3],
    image_output_idx: usize,
    text_output_idx: usize,
    pub is_siglip: bool,
    pub model_name: String,
}

impl ClipEngine {
    pub fn try_load(
        env: &Environment,
        models_root: &Path,
        clip_dir: &Path,
        threads: usize,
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
        // Quantized uint8 transformers run fast & cleanly across both pure CPU AVX2 and iGPU systems
        let image_session = build_session(env, models_root, &img_path, threads, false)?;
        let text_session = build_session(env, models_root, &txt_path, threads, false)?;

        // Pick `pooler_output` / `image_embeds` / `text_embeds` automatically when model has multiple outputs!
        let image_output_idx = pick_pooled_output_idx(&image_session);
        let text_output_idx = pick_pooled_output_idx(&text_session);

        let model_name = if !cfg.model_family.is_empty() {
            format!("{} ({}px)", cfg.model_family, cfg.image_size)
        } else {
            img_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("clip")
                .to_string()
        };

        Ok(Some(Self {
            image_session: Mutex::new(image_session),
            text_session: Mutex::new(text_session),
            tokenizer,
            image_size: cfg.image_size,
            mean: cfg.mean,
            std: cfg.std,
            image_output_idx,
            text_output_idx,
            is_siglip,
            model_name,
        }))
    }

    pub fn encode_image(&self, img: &DynamicImage) -> Result<Vec<f32>> {
        let sz = self.image_size;
        let resized = img
            .resize_exact(sz, sz, image::imageops::FilterType::Triangle)
            .to_rgb8();

        let mut arr = Array4::<f32>::zeros((1, 3, sz as usize, sz as usize));
        for y in 0..sz as usize {
            for x in 0..sz as usize {
                let p = resized.get_pixel(x as u32, y as u32);
                for c in 0..3 {
                    arr[[0, c, y, x]] = (p[c] as f32 / 255.0 - self.mean[c]) / self.std[c];
                }
            }
        }

        let input_tensor = Tensor::from_array(arr)?;
        let mut sess = self.image_session.lock();
        let input_name = sess
            .inputs()
            .first()
            .map(|i| i.name().to_string())
            .unwrap_or_else(|| "pixel_values".to_string());

        let outputs = sess.run(vec![(input_name, input_tensor.into_dyn())])?;
        let (_, data) = outputs[self.image_output_idx].try_extract_tensor::<f32>()?;
        Ok(l2_normalize(data))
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
            eps.push(ep::DirectML::default().build());
        }
    }
    let _ = (models_root, allow_directml);
    eps.push(ep::CPU::default().build());

    let mut builder = Session::builder(env)
        .map_err(|e| anyhow::anyhow!("Session builder failed: {e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| anyhow::anyhow!("Opt level failed: {e}"))?
        .with_intra_threads(threads.max(1))
        .map_err(|e| anyhow::anyhow!("Threads config failed: {e}"))?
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
