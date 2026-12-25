use clap::Parser;
use std::path::{Path, PathBuf};

#[derive(Parser, Debug, Clone)]
#[command(
    name = "lumina",
    version,
    about = "Lumina - Ultra-fast personal local photo album with multimodal AI search"
)]
pub struct CliArgs {
    /// Directory for all user data (originals, database, thumbnail packs, search indexes)
    #[arg(long, default_value = "./data")]
    pub data: PathBuf,

    /// Directory for ONNX Runtime library, AI models (clip/ocr/face), and optional offline geo data
    #[arg(long, default_value = "./models")]
    pub models: PathBuf,

    /// Bind host address (omit to follow saved setting, default 0.0.0.0 for LAN access; pass 127.0.0.1 for local-only)
    #[arg(long)]
    pub host: Option<String>,

    /// Force localhost-only binding (127.0.0.1) for this launch
    #[arg(long, default_value_t = false)]
    pub local_only: bool,

    /// Bind HTTP port
    #[arg(long, default_value_t = 8088)]
    pub port: u16,

    /// Optional directory to serve Web UI files from disk instead of embedded assets (dev mode)
    #[arg(long)]
    pub dev_web: Option<PathBuf>,

    /// Run live hardware performance auto-calibration (~10s) at startup and persist optimal config for this machine
    #[arg(long, default_value_t = false)]
    pub autotune: bool,
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub data_dir: PathBuf,
    pub models_dir: PathBuf,
    pub db_path: PathBuf,
    pub packs_dir: PathBuf,
    pub vectors_dir: PathBuf,
    pub fulltext_dir: PathBuf,
    pub originals_dir: PathBuf,
    pub uploads_dir: PathBuf,
    pub host_override: Option<String>,
    pub port: u16,
    pub dev_web: Option<PathBuf>,
    pub autotune: bool,
}

impl AppConfig {
    pub fn from_args(args: CliArgs) -> anyhow::Result<Self> {
        let data_dir = args.data;
        let models_dir = args.models;
        let host_override = if args.local_only {
            Some("127.0.0.1".to_string())
        } else {
            args.host
        };

        let cfg = Self {
            db_path: data_dir.join("library.db"),
            packs_dir: data_dir.join("packs"),
            vectors_dir: data_dir.join("vectors"),
            fulltext_dir: data_dir.join("fulltext"),
            originals_dir: data_dir.join("originals"),
            uploads_dir: data_dir.join("uploads"),
            data_dir,
            models_dir,
            host_override,
            port: args.port,
            dev_web: args.dev_web,
            autotune: args.autotune,
        };
        cfg.ensure_dirs()?;
        Ok(cfg)
    }

    pub fn ensure_dirs(&self) -> anyhow::Result<()> {
        for dir in [
            &self.data_dir,
            &self.packs_dir,
            &self.vectors_dir,
            &self.fulltext_dir,
            &self.originals_dir,
            &self.uploads_dir,
            &self.models_dir,
            &self.models_dir.join("clip"),
            &self.models_dir.join("ocr"),
            &self.models_dir.join("face"),
            &self.models_dir.join("geo"),
        ] {
            std::fs::create_dir_all(dir)?;
        }
        let readme = self.models_dir.join("README.txt");
        if !readme.exists() {
            let _ = std::fs::write(
                &readme,
                "Lumina Models Directory\n\
                 =======================\n\
                 Drop optional ONNX Runtime + models here and click 'Reload Models' in the Web UI:\n\
                 - onnxruntime.dll (Windows CPU / DirectML / OpenVINO build)\n\
                 - clip/ : image_encoder.onnx + text_encoder.onnx + tokenizer.json [+ config.json]\n\
                 - ocr/  : det.onnx + rec.onnx + dict.txt (PP-OCRv4 / PP-OCRv5)\n\
                 - face/ : det.onnx (SCRFD) + rec.onnx (w600k_mbf.onnx / ArcFace)\n\
                 - geo/  : optional cities500.txt (GeoNames) for fine-grained global locations\n\
                 - tools/: optional ffmpeg.exe for video poster frame extraction\n",
            );
        }
        Ok(())
    }

    pub fn resolve_original_path(&self, rel_path: &str) -> PathBuf {
        self.originals_dir.join(rel_path)
    }

    pub fn clip_dir(&self) -> PathBuf {
        self.models_dir.join("clip")
    }

    pub fn ocr_dir(&self) -> PathBuf {
        self.models_dir.join("ocr")
    }

    pub fn face_dir(&self) -> PathBuf {
        self.models_dir.join("face")
    }

    pub fn geo_dir(&self) -> PathBuf {
        self.models_dir.join("geo")
    }

    pub fn models_root(&self) -> &Path {
        &self.models_dir
    }
}
