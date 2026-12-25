use crate::ai::clip::ClipImageOnly;
use crate::ai::face::FaceEngine;
use crate::ai::hardware::{HardwareInfo, PerfProfile};
use crate::ai::ocr::OcrEngine;
use crate::config::AppConfig;
use anyhow::Result;
use image::{DynamicImage, Rgb, RgbImage};
use ort::environment::Environment;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutotuneCandidate {
    pub label: String,
    pub clip_backend: String,
    pub clip_workers: usize,
    pub cpu_workers: usize,
    pub intra_threads: usize,
    pub clip_batch_size: usize,
    pub tps: f64,
    pub elapsed_ms: u64,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutotuneReport {
    pub hardware: HardwareInfo,
    pub candidates: Vec<AutotuneCandidate>,
    pub vector_threads: usize,
    pub vector_100k_ms: f64,
    pub selected_profile: PerfProfile,
    pub elapsed_sec: f64,
}

/// Run a live, RAM-safe, timeout-protected hardware calibration (~8-12s) on this machine.
/// Benchmarks multi-worker CPU candidates, optional Fixed-Batch DirectML iGPU hybrid mode,
/// and 100k quantized vector search parallelism, returning the empirically fastest profile.
pub fn run_autotune(
    env: Option<Arc<Environment>>,
    cfg: &AppConfig,
    hw: &HardwareInfo,
) -> Result<AutotuneReport> {
    let t_total = Instant::now();
    let (vector_threads, vector_100k_ms) = benchmark_vector_threads(hw.logical_cores);

    let Some(env) = env else {
        let mut prof = PerfProfile::heuristic(hw);
        prof.source = "autotuned".into();
        prof.vector_threads = vector_threads;
        prof.notes = Some(format!(
            "未检测到 ONNX Runtime，已完成向量引擎线程校准（{}T · 10万库 {:.2}ms）",
            vector_threads, vector_100k_ms
        ));
        return Ok(AutotuneReport {
            hardware: hw.clone(),
            candidates: Vec::new(),
            vector_threads,
            vector_100k_ms,
            selected_profile: prof,
            elapsed_sec: round2(t_total.elapsed().as_secs_f64()),
        });
    };

    // Check if any ONNX models are present at all
    let has_clip_files = has_clip_models(&cfg.clip_dir());
    let has_ocr_files = has_ocr_models(&cfg.ocr_dir());
    let has_face_files = has_face_models(&cfg.face_dir());

    if !has_clip_files && !has_ocr_files && !has_face_files {
        let mut prof = PerfProfile::heuristic(hw);
        prof.source = "autotuned".into();
        prof.vector_threads = vector_threads;
        prof.notes = Some(format!(
            "models/ 中尚未放入 ONNX 模型，已完成向量检索校准（{}T · 10万库 {:.2}ms）",
            vector_threads, vector_100k_ms
        ));
        return Ok(AutotuneReport {
            hardware: hw.clone(),
            candidates: Vec::new(),
            vector_threads,
            vector_100k_ms,
            selected_profile: prof,
            elapsed_sec: round2(t_total.elapsed().as_secs_f64()),
        });
    }

    // Build realistic synthetic test images (no heavy fake text boxes, triggers real vision + det paths)
    // Use 12 images on >4-core hosts (LCM of 2, 3, 4, 6 -> zero wave-tail distortion!), 4 on small CPUs.
    let bench_count: usize = if hw.logical_cores <= 4 { 4 } else { 12 };
    let images: Arc<Vec<DynamicImage>> = Arc::new(
        (0..bench_count)
            .map(|i| make_synthetic_photo(640, 480, i as u32))
            .collect(),
    );

    let mut candidates = Vec::new();

    // 1. RAM-safe CPU multi-worker candidates tailored to host core count & RAM
    let cpu_specs = build_cpu_candidates(hw);
    for (workers, intra_threads) in cpu_specs {
        let label = format!("CPU {}w × {}T", workers, intra_threads);
        let cand_profile = PerfProfile {
            source: "autotuned".into(),
            clip_backend: "cpu".into(),
            clip_batch_size: if hw.total_ram_mb >= 10_000 { 4 } else { 2 },
            clip_workers: workers,
            cpu_workers: workers,
            intra_threads,
            vector_threads,
            measured_tps: None,
            notes: None,
        };
        tracing::info!("Autotune: benchmarking {label} ({bench_count} imgs)...");
        let cand = bench_candidate(
            Arc::clone(&env),
            cfg.clone(),
            cand_profile,
            label,
            Arc::clone(&images),
            workers,
            Duration::from_secs(30),
        );
        tracing::info!(
            "  -> {}: ok={} tps={:.2} ({}ms) {:?}",
            cand.label,
            cand.ok,
            cand.tps,
            cand.elapsed_ms,
            cand.error
        );
        candidates.push(cand);
    }

    // 2. Fixed-Batch DirectML iGPU hybrid candidate (Windows + DirectML.dll + CLIP present)
    if cfg!(target_os = "windows") && hw.directml_dll_present && has_clip_files {
        let batch_size = if hw.total_ram_mb >= 10_000 { 4 } else { 1 };
        let cpu_workers = if hw.logical_cores <= 4 { 1 } else { 2 };
        let intra_threads = if hw.logical_cores <= 4 { 1 } else { 2 };
        let label = format!(
            "DirectML 核显(固定Batch={}) + CPU({}w×{}T)",
            batch_size, cpu_workers, intra_threads
        );
        let dml_profile = PerfProfile {
            source: "autotuned".into(),
            clip_backend: "directml".into(),
            clip_batch_size: batch_size,
            clip_workers: 1,
            cpu_workers,
            intra_threads,
            vector_threads,
            measured_tps: None,
            notes: None,
        };
        // Feed with `batch_size + cpu_workers` threads so GPU batch stays 100% full while CPU runs OCR+Face
        let feeders = (batch_size + cpu_workers).min(bench_count);
        tracing::info!("Autotune: benchmarking {label} ({bench_count} imgs, {feeders} feeders)...");
        // Allow up to 50s total so Intel/AMD/NVIDIA D3D12 first-run shader JIT compile finishes cleanly
        let cand = bench_candidate(
            Arc::clone(&env),
            cfg.clone(),
            dml_profile,
            label,
            Arc::clone(&images),
            feeders,
            Duration::from_secs(50),
        );
        tracing::info!(
            "  -> {}: ok={} tps={:.2} ({}ms) {:?}",
            cand.label,
            cand.ok,
            cand.tps,
            cand.elapsed_ms,
            cand.error
        );
        candidates.push(cand);
    }

    // 3. Select winner: DirectML hybrid must beat best CPU by >= 8% to justify GPU memory overhead
    let best_cpu = candidates
        .iter()
        .filter(|c| c.ok && c.clip_backend == "cpu")
        .max_by(|a, b| a.tps.partial_cmp(&b.tps).unwrap_or(std::cmp::Ordering::Equal));
    let best_dml = candidates
        .iter()
        .filter(|c| c.ok && c.clip_backend == "directml")
        .max_by(|a, b| a.tps.partial_cmp(&b.tps).unwrap_or(std::cmp::Ordering::Equal));

    let winner = match (best_cpu, best_dml) {
        (Some(cpu), Some(dml)) => {
            if dml.tps >= cpu.tps * 1.08 {
                Some(dml)
            } else {
                Some(cpu)
            }
        }
        (None, Some(dml)) => Some(dml),
        (Some(cpu), None) => Some(cpu),
        (None, None) => None,
    };

    let selected_profile = if let Some(w) = winner {
        let mut notes = format!(
            "本机实测优选：{} · 实测吞吐 {:.2} 张/秒 · 向量检索 {}T (10万库 {:.2}ms)",
            w.label, w.tps, vector_threads, vector_100k_ms
        );
        if let (Some(cpu), Some(dml)) = (best_cpu, best_dml) {
            if w.clip_backend == "directml" && cpu.tps > 0.0 {
                let gain = ((dml.tps / cpu.tps) - 1.0) * 100.0;
                notes.push_str(&format!(" · 相比最佳纯CPU提升 +{:.0}%", gain));
            }
        }
        PerfProfile {
            source: "autotuned".into(),
            clip_backend: w.clip_backend.clone(),
            clip_batch_size: w.clip_batch_size,
            clip_workers: w.clip_workers,
            cpu_workers: w.cpu_workers,
            intra_threads: w.intra_threads,
            vector_threads,
            measured_tps: Some(round2(w.tps)),
            notes: Some(notes),
        }
        .sanitized(hw)
    } else {
        let mut p = PerfProfile::heuristic(hw);
        p.vector_threads = vector_threads;
        p
    };

    Ok(AutotuneReport {
        hardware: hw.clone(),
        candidates,
        vector_threads,
        vector_100k_ms,
        selected_profile,
        elapsed_sec: round2(t_total.elapsed().as_secs_f64()),
    })
}

fn build_cpu_candidates(hw: &HardwareInfo) -> Vec<(usize, usize)> {
    let cores = hw.logical_cores.max(1);
    let ram_budget_mb = hw.total_ram_mb.saturating_sub(2800).max(400);
    // ~290 MB per full worker (FP16 SigLIP2 + OCR + Face)
    let max_w = ((ram_budget_mb / 290) as usize).clamp(1, 6);

    let raw: Vec<(usize, usize)> = if cores <= 4 {
        vec![(1, cores.min(2)), (2, 1), (2, 2)]
    } else if cores <= 8 {
        vec![(2, 2), (4, 2)]
    } else {
        vec![(2, 2), (4, 2), (6, 2)]
    };

    let mut out = Vec::new();
    for (w, t) in raw {
        let cw = w.min(max_w).min(cores).max(1);
        let ct = t.min(cores).max(1);
        if !out.contains(&(cw, ct)) {
            out.push((cw, ct));
        }
    }
    if out.is_empty() {
        out.push((1, 1));
    }
    out
}

fn bench_candidate(
    env: Arc<Environment>,
    cfg: AppConfig,
    profile: PerfProfile,
    label: String,
    images: Arc<Vec<DynamicImage>>,
    feeder_threads: usize,
    timeout: Duration,
) -> AutotuneCandidate {
    let (tx, rx) = mpsc::channel::<Result<(f64, u64)>>();
    let p_clone = profile.clone();

    std::thread::spawn(move || {
        let res = (|| -> Result<(f64, u64)> {
            let clip = ClipImageOnly::try_load(&env, cfg.models_root(), &cfg.clip_dir(), &p_clone)?;
            let ocr = OcrEngine::try_load(
                &env,
                cfg.models_root(),
                &cfg.ocr_dir(),
                p_clone.cpu_workers,
                p_clone.intra_threads,
            )?;
            let face = FaceEngine::try_load(
                &env,
                cfg.models_root(),
                &cfg.face_dir(),
                p_clone.cpu_workers,
                p_clone.intra_threads,
            )?;

            if clip.is_none() && ocr.is_none() && face.is_none() {
                anyhow::bail!("No AI models could be loaded");
            }

            // Warmup 1 image (compiles DirectML fixed-shape shaders & allocates ONNX arenas once)
            if let Some(first) = images.first() {
                if let Some(ref c) = clip {
                    let _ = c.encode_image(first)?;
                }
                if let Some(ref o) = ocr {
                    let _ = o.recognize(first)?;
                }
                if let Some(ref f) = face {
                    let _ = f.detect_and_embed(first)?;
                }
            }

            // Timed parallel pass over all synthetic images
            let n = images.len();
            let counter = AtomicUsize::new(0);
            let t0 = Instant::now();

            std::thread::scope(|s| {
                let mut handles = Vec::new();
                let threads = feeder_threads.clamp(1, n);
                for _ in 0..threads {
                    let c_ref = clip.as_ref();
                    let o_ref = ocr.as_ref();
                    let f_ref = face.as_ref();
                    let imgs = &images;
                    let cnt = &counter;
                    handles.push(s.spawn(move || -> Result<()> {
                        loop {
                            let idx = cnt.fetch_add(1, Ordering::Relaxed);
                            if idx >= imgs.len() {
                                break;
                            }
                            let img = &imgs[idx];
                            if let Some(c) = c_ref {
                                let _ = c.encode_image(img)?;
                            }
                            if let Some(o) = o_ref {
                                let _ = o.recognize(img)?;
                            }
                            if let Some(f) = f_ref {
                                let _ = f.detect_and_embed(img)?;
                            }
                        }
                        Ok(())
                    }));
                }
                for h in handles {
                    h.join()
                        .map_err(|_| anyhow::anyhow!("Benchmark worker panicked"))??;
                }
                Ok::<(), anyhow::Error>(())
            })?;

            let elapsed = t0.elapsed();
            let elapsed_ms = elapsed.as_millis() as u64;
            let tps = n as f64 / elapsed.as_secs_f64().max(0.001);

            // Drop all engines explicitly before replying so GPU/RAM is freed before next candidate
            drop(clip);
            drop(ocr);
            drop(face);

            Ok((tps, elapsed_ms))
        })();
        let _ = tx.send(res);
    });

    match rx.recv_timeout(timeout) {
        Ok(Ok((tps, elapsed_ms))) => AutotuneCandidate {
            label,
            clip_backend: profile.clip_backend,
            clip_workers: profile.clip_workers,
            cpu_workers: profile.cpu_workers,
            intra_threads: profile.intra_threads,
            clip_batch_size: profile.clip_batch_size,
            tps: round2(tps),
            elapsed_ms,
            ok: true,
            error: None,
        },
        Ok(Err(e)) => AutotuneCandidate {
            label,
            clip_backend: profile.clip_backend,
            clip_workers: profile.clip_workers,
            cpu_workers: profile.cpu_workers,
            intra_threads: profile.intra_threads,
            clip_batch_size: profile.clip_batch_size,
            tps: 0.0,
            elapsed_ms: 0,
            ok: false,
            error: Some(e.to_string()),
        },
        Err(_) => AutotuneCandidate {
            label,
            clip_backend: profile.clip_backend,
            clip_workers: profile.clip_workers,
            cpu_workers: profile.cpu_workers,
            intra_threads: profile.intra_threads,
            clip_batch_size: profile.clip_batch_size,
            tps: 0.0,
            elapsed_ms: timeout.as_millis() as u64,
            ok: false,
            error: Some(format!(
                "超时 (>{}s)，已自动跳过该后端",
                timeout.as_secs()
            )),
        },
    }
}

/// Fast (~30ms) benchmark of 100k 768-dim 1-bit POPCNT scan to pick optimal `vector_threads`.
fn benchmark_vector_threads(cores: usize) -> (usize, f64) {
    let n = 100_000usize;
    let words = 12usize; // 768 bits
    let mut codes = vec![0u64; n * words];
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    for slot in &mut codes {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *slot = seed;
    }
    let q = [0x5555_aaaa_3333_ccccu64; 12];

    let mut thread_opts: Vec<usize> = [2, 4, 8]
        .into_iter()
        .filter(|&t| t <= cores)
        .collect();
    if thread_opts.is_empty() {
        thread_opts.push(cores.max(1));
    }

    let mut results: Vec<(usize, f64)> = Vec::new();
    for t in thread_opts {
        let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(t).build() else {
            continue;
        };
        // 1 warmup + 2 timed passes
        let mut best_ms = f64::MAX;
        for iter in 0..3 {
            let t0 = Instant::now();
            let sum: u64 = pool.install(|| {
                (0..n)
                    .into_par_iter()
                    .map(|i| {
                        let off = i * words;
                        let mut d = 0u32;
                        for w in 0..words {
                            d += (codes[off + w] ^ q[w]).count_ones();
                        }
                        d as u64
                    })
                    .sum()
            });
            std::hint::black_box(sum);
            if iter > 0 {
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                if ms < best_ms {
                    best_ms = ms;
                }
            }
        }
        results.push((t, best_ms));
    }

    if results.is_empty() {
        return (cores.clamp(1, 4), 1.0);
    }
    let min_ms = results
        .iter()
        .map(|x| x.1)
        .fold(f64::MAX, f64::min);
    // Prefer lowest thread count within 8% of fastest latency to keep CPU overhead low
    let chosen = results
        .iter()
        .find(|(_, ms)| *ms <= min_ms * 1.08)
        .copied()
        .unwrap_or(results[0]);
    (chosen.0, round2(chosen.1))
}

/// Generate a smooth natural-looking gradient test image (no sharp sawtooth stripes that
/// would artificially trigger 40 phantom OCR text crops, accurately matching normal photos).
fn make_synthetic_photo(w: u32, h: u32, variant: u32) -> DynamicImage {
    let mut img = RgbImage::new(w, h);
    let wf = w.max(1) as f32;
    let hf = h.max(1) as f32;
    let shift = (variant % 6) as f32 * 16.0;
    for y in 0..h {
        let yf = y as f32 / hf;
        for x in 0..w {
            let xf = x as f32 / wf;
            let r = (35.0 + xf * 145.0 + shift).clamp(0.0, 255.0) as u8;
            let g = (55.0 + yf * 135.0).clamp(0.0, 255.0) as u8;
            let b = (185.0 - xf * 80.0 - yf * 45.0).clamp(0.0, 255.0) as u8;
            img.put_pixel(x, y, Rgb([r, g, b]));
        }
    }
    DynamicImage::ImageRgb8(img)
}

fn has_clip_models(dir: &std::path::Path) -> bool {
    let has_img = ["image_encoder.onnx", "visual.onnx", "vision_model.onnx", "vision.onnx"]
        .iter()
        .any(|f| dir.join(f).exists());
    let has_txt = ["text_encoder.onnx", "textual.onnx", "text_model.onnx", "text.onnx"]
        .iter()
        .any(|f| dir.join(f).exists());
    has_img && has_txt && dir.join("tokenizer.json").exists()
}

fn has_ocr_models(dir: &std::path::Path) -> bool {
    let has_det = ["det.onnx", "ch_PP-OCRv4_det_infer.onnx", "ch_PP-OCRv5_det_infer.onnx"]
        .iter()
        .any(|f| dir.join(f).exists());
    let has_rec = ["rec.onnx", "ch_PP-OCRv4_rec_infer.onnx", "ch_PP-OCRv5_rec_infer.onnx"]
        .iter()
        .any(|f| dir.join(f).exists());
    let has_dict = ["dict.txt", "ppocr_keys_v1.txt"]
        .iter()
        .any(|f| dir.join(f).exists());
    has_det && has_rec && has_dict
}

fn has_face_models(dir: &std::path::Path) -> bool {
    let has_det = ["det.onnx", "det_500m.onnx", "det_2.5g.onnx", "det_10g.onnx"]
        .iter()
        .any(|f| dir.join(f).exists());
    let has_rec = ["rec.onnx", "w600k_mbf.onnx", "w600k_r50.onnx", "arcface.onnx"]
        .iter()
        .any(|f| dir.join(f).exists());
    has_det && has_rec
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}
