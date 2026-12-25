use anyhow::{Context, Result};
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(windows)]
use std::os::windows::fs::FileExt;
#[cfg(unix)]
use std::os::unix::fs::FileExt;

/// Maximum size per append-only pack file (~1.5 GiB) before rolling over to the next pack id.
/// Keeping pack files bounded makes incremental backup/rsync fast and avoids single huge files.
const MAX_PACK_BYTES: u64 = 1536 * 1024 * 1024;
const PACK_MAGIC: &[u8; 4] = b"LPK1";

#[derive(Debug, Clone, Copy)]
pub struct PackLocation {
    pub pack_id: u32,
    pub offset: u64,
    pub length: u32,
}

struct ActiveWriter {
    pack_id: u32,
    file: File,
    offset: u64,
}

/// High-performance append-only blob pack store for thumbnails & previews.
/// Avoids storing millions of tiny files on NTFS/ext4 while enabling lock-free
/// concurrent O(1) positional reads (`seek_read` / `read_at`).
pub struct PackStore {
    dir: PathBuf,
    prefix: String,
    writer: Mutex<ActiveWriter>,
    readers: RwLock<HashMap<u32, Arc<File>>>,
}

impl PackStore {
    pub fn open(dir: impl AsRef<Path>, prefix: &str) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir)?;

        let mut max_id = 0u32;
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if let Some(rest) = name
                .strip_prefix(&format!("{prefix}_"))
                .and_then(|s| s.strip_suffix(".pack"))
            {
                if let Ok(id) = rest.parse::<u32>() {
                    if id > max_id {
                        max_id = id;
                    }
                }
            }
        }

        let pack_id = if max_id == 0 { 1 } else { max_id };
        let writer = Self::open_writer_file(&dir, prefix, pack_id)?;

        Ok(Self {
            dir,
            prefix: prefix.to_string(),
            writer: Mutex::new(writer),
            readers: RwLock::new(HashMap::new()),
        })
    }

    fn pack_path(dir: &Path, prefix: &str, pack_id: u32) -> PathBuf {
        dir.join(format!("{prefix}_{pack_id:04}.pack"))
    }

    fn open_writer_file(dir: &Path, prefix: &str, pack_id: u32) -> Result<ActiveWriter> {
        let path = Self::pack_path(dir, prefix, pack_id);
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("Failed to open pack file {}", path.display()))?;

        let mut offset = file.metadata()?.len();
        if offset == 0 {
            file.write_all(PACK_MAGIC)?;
            file.flush()?;
            offset = PACK_MAGIC.len() as u64;
        }
        Ok(ActiveWriter {
            pack_id,
            file,
            offset,
        })
    }

    /// Append raw blob bytes and return its exact O(1) location.
    /// Record header: [u32 len][u32 crc/reserved][payload bytes]
    /// Returned offset points directly to the payload bytes so reads need a single syscall!
    pub fn append(&self, data: &[u8]) -> Result<PackLocation> {
        let len_u32 = u32::try_from(data.len()).context("Blob exceeds u32 max length")?;
        let mut w = self.writer.lock();

        if w.offset + 8 + (data.len() as u64) > MAX_PACK_BYTES && w.offset > PACK_MAGIC.len() as u64 {
            let next_id = w.pack_id + 1;
            *w = Self::open_writer_file(&self.dir, &self.prefix, next_id)?;
        }

        let checksum = blake3::hash(data);
        let crc = u32::from_le_bytes([
            checksum.as_bytes()[0],
            checksum.as_bytes()[1],
            checksum.as_bytes()[2],
            checksum.as_bytes()[3],
        ]);

        let mut header = [0u8; 8];
        header[0..4].copy_from_slice(&len_u32.to_le_bytes());
        header[4..8].copy_from_slice(&crc.to_le_bytes());

        w.file.write_all(&header)?;
        let payload_offset = w.offset + 8;
        w.file.write_all(data)?;
        w.offset = payload_offset + data.len() as u64;

        Ok(PackLocation {
            pack_id: w.pack_id,
            offset: payload_offset,
            length: len_u32,
        })
    }

    /// Flush active writer OS buffers to disk.
    pub fn flush(&self) -> Result<()> {
        let mut w = self.writer.lock();
        w.file.flush()?;
        Ok(())
    }

    /// Lock-free concurrent O(1) read of a stored blob.
    pub fn read(&self, loc: PackLocation) -> Result<Vec<u8>> {
        let reader = self.get_reader(loc.pack_id)?;
        let mut buf = vec![0u8; loc.length as usize];
        Self::read_exact_at(&reader, loc.offset, &mut buf)?;
        Ok(buf)
    }

    fn get_reader(&self, pack_id: u32) -> Result<Arc<File>> {
        if let Some(f) = self.readers.read().get(&pack_id) {
            return Ok(Arc::clone(f));
        }
        let path = Self::pack_path(&self.dir, &self.prefix, pack_id);
        let file = Arc::new(
            File::open(&path)
                .with_context(|| format!("Failed to open pack file for read: {}", path.display()))?,
        );
        self.readers.write().insert(pack_id, Arc::clone(&file));
        Ok(file)
    }

    fn read_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> Result<()> {
        while !buf.is_empty() {
            #[cfg(windows)]
            let n = file.seek_read(buf, offset)?;
            #[cfg(unix)]
            let n = file.read_at(buf, offset)?;
            if n == 0 {
                anyhow::bail!("Unexpected EOF reading pack store at offset {offset}");
            }
            offset += n as u64;
            buf = &mut buf[n..];
        }
        Ok(())
    }

    /// Total bytes occupied on disk by all packs with this prefix.
    pub fn total_bytes(&self) -> u64 {
        let mut total = 0u64;
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with(&format!("{}_", self.prefix)) && name.ends_with(".pack") {
                    if let Ok(meta) = entry.metadata() {
                        total += meta.len();
                    }
                }
            }
        }
        total
    }
}
