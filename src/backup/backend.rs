use crate::backup::ftp::FtpBackend;
use crate::backup::local::LocalBackend;
use crate::storage::db::BackupTargetRecord;
use anyhow::Result;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// Unified streaming remote storage abstraction shared by Local/SMB and FTP backends.
/// All `rel_path` / `rel_dir` arguments use forward-slash paths relative to the target's root.
pub trait BackupBackend {
    fn test_connection(&mut self) -> Result<String>;
    fn ensure_dir(&mut self, rel_dir: &str) -> Result<()>;
    fn exists(&mut self, rel_path: &str) -> Result<bool>;
    fn upload_bytes(&mut self, rel_path: &str, data: &[u8]) -> Result<()>;
    fn download_bytes(&mut self, rel_path: &str) -> Result<Vec<u8>>;
    fn upload_file(
        &mut self,
        rel_path: &str,
        local_path: &Path,
        cancel: &AtomicBool,
        on_bytes: &mut dyn FnMut(u64),
    ) -> Result<u64>;
    fn download_file(
        &mut self,
        rel_path: &str,
        local_dest: &Path,
        cancel: &AtomicBool,
        on_bytes: &mut dyn FnMut(u64),
    ) -> Result<u64>;
    fn list_dir(&mut self, rel_dir: &str) -> Result<Vec<String>>;
    fn delete_file(&mut self, rel_path: &str) -> Result<()>;
    fn delete_dir_all(&mut self, rel_dir: &str) -> Result<()>;
}

pub fn connect_backend(target: &BackupTargetRecord) -> Result<Box<dyn BackupBackend>> {
    match target.kind.as_str() {
        "ftp" => Ok(Box::new(FtpBackend::connect(target)?)),
        _ => Ok(Box::new(LocalBackend::open(&target.remote_path)?)),
    }
}

pub fn normalize_rel(path: &str) -> String {
    path.replace('\\', "/")
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .collect::<Vec<_>>()
        .join("/")
}
