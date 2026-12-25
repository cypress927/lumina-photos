use crate::backup::backend::{normalize_rel, BackupBackend};
use anyhow::{Context, Result};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

/// Local disk / removable USB drive / Windows SMB UNC share (`\\NAS\Photos\LuminaBackup`) backend.
/// Uses atomic `.tmp` + rename writes so interrupted backups never corrupt manifests or ZIP archives.
pub struct LocalBackend {
    root: PathBuf,
}

impl LocalBackend {
    pub fn open(root_path: &str) -> Result<Self> {
        let trimmed = root_path.trim();
        if trimmed.is_empty() {
            anyhow::bail!("备份目标路径不能为空");
        }
        let root = PathBuf::from(trimmed);
        Ok(Self { root })
    }

    fn resolve(&self, rel: &str) -> PathBuf {
        let clean = normalize_rel(rel);
        if clean.is_empty() {
            self.root.clone()
        } else {
            let mut p = self.root.clone();
            for seg in clean.split('/') {
                p.push(seg);
            }
            p
        }
    }
}

impl BackupBackend for LocalBackend {
    fn test_connection(&mut self) -> Result<String> {
        fs::create_dir_all(&self.root)
            .with_context(|| format!("无法访问或创建目录 {}", self.root.display()))?;
        let probe = self.root.join(format!(".lumina_probe_{}", Uuid::new_v4()));
        fs::write(&probe, b"ok")
            .with_context(|| format!("目标目录无写入权限: {}", self.root.display()))?;
        let _ = fs::remove_file(&probe);
        Ok(format!("本地/共享目录可正常读写：{}", self.root.display()))
    }

    fn ensure_dir(&mut self, rel_dir: &str) -> Result<()> {
        let p = self.resolve(rel_dir);
        fs::create_dir_all(&p)
            .with_context(|| format!("Failed to create backup dir {}", p.display()))?;
        Ok(())
    }

    fn exists(&mut self, rel_path: &str) -> Result<bool> {
        Ok(self.resolve(rel_path).is_file())
    }

    fn upload_bytes(&mut self, rel_path: &str, data: &[u8]) -> Result<()> {
        let dest = self.resolve(rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = dest.with_extension(format!("tmp_{}", &Uuid::new_v4().to_string()[..8]));
        {
            let mut f = File::create(&tmp)?;
            f.write_all(data)?;
            f.sync_all()?;
        }
        if dest.exists() {
            let _ = fs::remove_file(&dest);
        }
        fs::rename(&tmp, &dest).with_context(|| format!("Failed to commit {}", dest.display()))?;
        Ok(())
    }

    fn download_bytes(&mut self, rel_path: &str) -> Result<Vec<u8>> {
        let p = self.resolve(rel_path);
        fs::read(&p).with_context(|| format!("Failed to read {}", p.display()))
    }

    fn upload_file(
        &mut self,
        rel_path: &str,
        local_path: &Path,
        cancel: &AtomicBool,
        on_bytes: &mut dyn FnMut(u64),
    ) -> Result<u64> {
        let dest = self.resolve(rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = dest.with_extension(format!("tmp_{}", &Uuid::new_v4().to_string()[..8]));
        let mut src = File::open(local_path)
            .with_context(|| format!("Failed to open source {}", local_path.display()))?;
        let mut dst = File::create(&tmp)
            .with_context(|| format!("Failed to create dest {}", tmp.display()))?;

        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(dst);
                let _ = fs::remove_file(&tmp);
                anyhow::bail!("备份任务已取消");
            }
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])?;
            total += n as u64;
            on_bytes(n as u64);
        }
        dst.flush()?;
        drop(dst);

        if dest.exists() {
            let _ = fs::remove_file(&dest);
        }
        fs::rename(&tmp, &dest)?;
        Ok(total)
    }

    fn download_file(
        &mut self,
        rel_path: &str,
        local_dest: &Path,
        cancel: &AtomicBool,
        on_bytes: &mut dyn FnMut(u64),
    ) -> Result<u64> {
        let src_path = self.resolve(rel_path);
        if let Some(parent) = local_dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut src = File::open(&src_path)
            .with_context(|| format!("远端备份文件不存在: {}", src_path.display()))?;
        let mut dst = File::create(local_dest)?;

        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                drop(dst);
                let _ = fs::remove_file(local_dest);
                anyhow::bail!("恢复任务已取消");
            }
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])?;
            total += n as u64;
            on_bytes(n as u64);
        }
        dst.flush()?;
        Ok(total)
    }

    fn list_dir(&mut self, rel_dir: &str) -> Result<Vec<String>> {
        let p = self.resolve(rel_dir);
        if !p.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(&p)? {
            let entry = entry?;
            if let Some(name) = entry.file_name().to_str() {
                if !name.starts_with('.') {
                    out.push(name.to_string());
                }
            }
        }
        out.sort();
        Ok(out)
    }

    fn delete_file(&mut self, rel_path: &str) -> Result<()> {
        let p = self.resolve(rel_path);
        if p.exists() {
            fs::remove_file(&p)?;
        }
        Ok(())
    }

    fn delete_dir_all(&mut self, rel_dir: &str) -> Result<()> {
        let p = self.resolve(rel_dir);
        if p.exists() {
            fs::remove_dir_all(&p)?;
        }
        Ok(())
    }
}
