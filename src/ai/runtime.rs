use crate::ai::clip::ClipEngine;
use crate::ai::face::{DetectedFace, FaceEngine};
use crate::ai::ocr::OcrEngine;
use crate::config::AppConfig;
use crate::media::video::find_ffmpeg;
use anyhow::Result;
use image::DynamicImage;
use ort::environment::Environment;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelStatus {
    pub onnx_runtime_loaded: bool,
    pub onnx_runtime_path: Option<String>,
    pub execution_providers: Vec<String>,
    pub clip_loaded: bool,
    pub clip_name: Option<String>,
    pub ocr_loaded: bool,
    pub face_loaded: bool,
    pub visual_embed_loaded: bool,
    pub ffmpeg_available: bool,
    pub models_dir: String,
    pub notes: Vec<String>,
}

struct LoadedEngines {
    env: Option<Arc<Environment>>,
    ort_path: Option<String>,
    clip: Option<Arc<ClipEngine>>,
    ocr: Option<Arc<OcrEngine>>,
    face: Option<Arc<FaceEngine>>,
    notes: Vec<String>,
}

pub struct AiManager {
    cfg: AppConfig,
    inner: RwLock<LoadedEngines>,
}

impl AiManager {
    pub fn new(cfg: &AppConfig) -> Self {
        let mgr = Self {
            cfg: cfg.clone(),
            inner: RwLock::new(LoadedEngines {
                env: None,
                ort_path: None,
                clip: None,
                ocr: None,
                face: None,
                notes: Vec::new(),
            }),
        };
        mgr.reload_models(Self::default_threads());
        mgr
    }

    fn default_threads() -> usize {
        (num_cpus::get() / 2).clamp(2, 8)
    }

    pub fn reload_models(&self, threads: usize) {
        let mut notes = Vec::new();
        let ort_candidate = Self::find_onnxruntime_lib(self.cfg.models_root());

        let (env, ort_path) = {
            let guard = self.inner.read();
            if guard.env.is_some() {
                (guard.env.clone(), guard.ort_path.clone())
            } else {
                drop(guard);
                match ort_candidate {
                    Some(lib_path) => match ort::init_from(&lib_path) {
                        Ok(builder) => match builder.with_name("lumina").build() {
                            Ok(env) => {
                                tracing::info!("Loaded ONNX Runtime from {}", lib_path.display());
                                (Some(Arc::new(env)), Some(lib_path.display().to_string()))
                            }
                            Err(e) => {
                                notes.push(format!("ONNX Runtime 初始化失败: {e}"));
                                (None, None)
                            }
                        },
                        Err(e) => {
                            notes.push(format!("无法加载 {}: {e}", lib_path.display()));
                            (None, None)
                        }
                    },
                    None => {
                        // Try system default dynamic library name silently
                        let sys_name = if cfg!(windows) {
                            "onnxruntime.dll"
                        } else if cfg!(target_os = "macos") {
                            "libonnxruntime.dylib"
                        } else {
                            "libonnxruntime.so"
                        };
                        match ort::init_from(sys_name)
                            .ok()
                            .and_then(|b| b.with_name("lumina").build().ok())
                        {
                            Some(env) => (Some(Arc::new(env)), Some(format!("system:{sys_name}"))),
                            None => {
                                notes.push(format!(
                                    "未检测到 {sys_name}（放入 models/ 目录即可解锁 CLIP 语义、OCR 与人脸识别；当前已启用纯 Rust 视觉相似与中文全文检索）"
                                ));
                                (None, None)
                            }
                        }
                    }
                }
            }
        };

        let mut clip = None;
        let mut ocr = None;
        let mut face = None;

        if let Some(ref e) = env {
            match ClipEngine::try_load(e, self.cfg.models_root(), &self.cfg.clip_dir(), threads) {
                Ok(Some(c)) => {
                    tracing::info!("CLIP semantic engine loaded ({})", c.model_name);
                    clip = Some(Arc::new(c));
                }
                Ok(None) => notes.push(
                    "CLIP 未加载：将 image_encoder.onnx、text_encoder.onnx 和 tokenizer.json 放入 models/clip/".into(),
                ),
                Err(err) => notes.push(format!("CLIP 加载失败: {err:#}")),
            }

            match OcrEngine::try_load(e, self.cfg.models_root(), &self.cfg.ocr_dir(), threads) {
                Ok(Some(o)) => {
                    tracing::info!("RapidOCR engine loaded");
                    ocr = Some(Arc::new(o));
                }
                Ok(None) => notes.push(
                    "OCR 未加载：将 det.onnx、rec.onnx 和 dict.txt 放入 models/ocr/".into(),
                ),
                Err(err) => notes.push(format!("OCR 加载失败: {err:#}")),
            }

            match FaceEngine::try_load(e, self.cfg.models_root(), &self.cfg.face_dir(), threads) {
                Ok(Some(f)) => {
                    tracing::info!("InsightFace engine loaded");
                    face = Some(Arc::new(f));
                }
                Ok(None) => notes.push(
                    "人脸识别未加载：将 det.onnx (SCRFD) 和 rec.onnx (MobileFaceNet/ArcFace) 放入 models/face/".into(),
                ),
                Err(err) => notes.push(format!("人脸模型加载失败: {err:#}")),
            }
        }

        let mut w = self.inner.write();
        w.env = env;
        w.ort_path = ort_path;
        w.clip = clip;
        w.ocr = ocr;
        w.face = face;
        w.notes = notes;
    }

    fn find_onnxruntime_lib(models_dir: &Path) -> Option<PathBuf> {
        let names: &[&str] = if cfg!(windows) {
            &["onnxruntime.dll"]
        } else if cfg!(target_os = "macos") {
            &["libonnxruntime.dylib"]
        } else {
            &["libonnxruntime.so"]
        };

        let mut search_dirs = vec![
            models_dir.to_path_buf(),
            models_dir.join("runtime"),
        ];
        if let Ok(exe) = std::env::current_exe() {
            if let Some(p) = exe.parent() {
                search_dirs.push(p.to_path_buf());
            }
        }
        for dir in search_dirs {
            for name in names {
                let p = dir.join(name);
                if p.exists() {
                    return Some(p);
                }
            }
        }
        None
    }

    pub fn has_clip(&self) -> bool {
        self.inner.read().clip.is_some()
    }

    pub fn is_siglip(&self) -> bool {
        self.inner
            .read()
            .clip
            .as_ref()
            .map(|c| c.is_siglip)
            .unwrap_or(false)
    }

    pub fn has_ocr(&self) -> bool {
        self.inner.read().ocr.is_some()
    }

    pub fn has_face(&self) -> bool {
        self.inner.read().face.is_some()
    }

    pub fn encode_image_clip(&self, img: &DynamicImage) -> Result<Option<Vec<f32>>> {
        let clip = self.inner.read().clip.clone();
        match clip {
            Some(c) => Ok(Some(c.encode_image(img)?)),
            None => Ok(None),
        }
    }

    pub fn encode_text(&self, text: &str) -> Result<Option<Vec<f32>>> {
        let clip = self.inner.read().clip.clone();
        match clip {
            Some(c) => Ok(Some(c.encode_text(text)?)),
            None => Ok(None),
        }
    }

    pub fn run_ocr(&self, img: &DynamicImage) -> Result<Option<String>> {
        let ocr = self.inner.read().ocr.clone();
        match ocr {
            Some(o) => Ok(Some(o.recognize(img)?)),
            None => Ok(None),
        }
    }

    pub fn run_face(&self, img: &DynamicImage) -> Result<Option<Vec<DetectedFace>>> {
        let face = self.inner.read().face.clone();
        match face {
            Some(f) => Ok(Some(f.detect_and_embed(img)?)),
            None => Ok(None),
        }
    }

    pub fn status(&self) -> ModelStatus {
        let r = self.inner.read();
        let mut eps = Vec::new();
        if r.env.is_some() {
            #[cfg(target_os = "windows")]
            {
                eps.push("OpenVINO (Intel CPU/核显)".into());
                eps.push("DirectML (Windows 核显)".into());
            }
            eps.push("CPU (AVX2)".into());
        }
        ModelStatus {
            onnx_runtime_loaded: r.env.is_some(),
            onnx_runtime_path: r.ort_path.clone(),
            execution_providers: eps,
            clip_loaded: r.clip.is_some(),
            clip_name: r.clip.as_ref().map(|c| c.model_name.clone()),
            ocr_loaded: r.ocr.is_some(),
            face_loaded: r.face.is_some(),
            visual_embed_loaded: true,
            ffmpeg_available: find_ffmpeg(self.cfg.models_root()).is_some(),
            models_dir: self.cfg.models_dir.display().to_string(),
            notes: r.notes.clone(),
        }
    }
}
