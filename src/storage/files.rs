use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Sanitize a filename for safe cross-platform storage while preserving Unicode/Chinese characters.
pub fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("photo.bin");

    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();

    let trimmed = cleaned.trim_matches(|c| c == '.' || c == ' ');
    if trimmed.is_empty() {
        "photo.bin".to_string()
    } else if trimmed.len() > 140 {
        let ext = Path::new(trimmed)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        let mut cut = 120usize.min(trimmed.len());
        while !trimmed.is_char_boundary(cut) {
            cut -= 1;
        }
        if ext.is_empty() {
            trimmed[..cut].to_string()
        } else {
            format!("{}.{}", &trimmed[..cut], ext)
        }
    } else {
        trimmed.to_string()
    }
}

/// Compute BLAKE3 hex hash of a file on disk using streaming I/O (low memory even for 10GB videos).
pub fn hash_file_blake3(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Move or copy a staged file into the clean `originals/YYYY/MM/<hash16>_<name>` layout.
/// Returns the relative path (always with forward slashes for cross-OS portability!).
pub fn store_original_from_temp(
    originals_dir: &Path,
    temp_path: &Path,
    blake3_hex: &str,
    orig_filename: &str,
    taken_at_ms: i64,
) -> Result<(String, PathBuf)> {
    let dt = DateTime::<Utc>::from_timestamp_millis(taken_at_ms).unwrap_or_else(Utc::now);
    let year = dt.format("%Y").to_string();
    let month = dt.format("%m").to_string();

    let subdir = originals_dir.join(&year).join(&month);
    fs::create_dir_all(&subdir)?;

    let safe_name = sanitize_filename(orig_filename);
    let prefix = &blake3_hex[..16.min(blake3_hex.len())];
    let final_name = format!("{prefix}_{safe_name}");
    let dest = subdir.join(&final_name);

    if !dest.exists() {
        if fs::rename(temp_path, &dest).is_err() {
            fs::copy(temp_path, &dest)
                .with_context(|| format!("Failed to copy original to {}", dest.display()))?;
            let _ = fs::remove_file(temp_path);
        }
    } else {
        let _ = fs::remove_file(temp_path);
    }

    let rel = format!("{year}/{month}/{final_name}");
    Ok((rel, dest))
}

/// Write a chunk into a resumable upload staging file at exact byte offset.
pub fn write_upload_chunk(staging_path: &Path, offset: u64, data: &[u8]) -> Result<()> {
    if let Some(parent) = staging_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(staging_path)?;
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(data)?;
    Ok(())
}
