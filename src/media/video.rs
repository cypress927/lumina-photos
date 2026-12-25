use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn is_video_extension(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        "mp4" | "mov" | "m4v" | "webm" | "mkv" | "avi" | "3gp" | "mts"
    )
}

#[derive(Debug, Default, Clone)]
pub struct VideoMeta {
    pub width: i32,
    pub height: i32,
    pub duration_ms: Option<i64>,
}

/// Pure-Rust ISO BMFF (MP4/MOV) basic parser for duration & dimensions without requiring ffmpeg.
pub fn parse_mp4_meta(path: &Path) -> VideoMeta {
    let mut meta = VideoMeta::default();
    let Ok(mut f) = File::open(path) else {
        return meta;
    };
    let Ok(file_len) = f.metadata().map(|m| m.len()) else {
        return meta;
    };
    scan_atoms(&mut f, 0, file_len, &mut meta, 0);
    meta
}

fn scan_atoms(f: &mut File, start: u64, end: u64, meta: &mut VideoMeta, depth: usize) {
    if depth > 6 {
        return;
    }
    let mut pos = start;
    let mut hdr = [0u8; 8];
    while pos + 8 <= end {
        if f.seek(SeekFrom::Start(pos)).is_err() || f.read_exact(&mut hdr).is_err() {
            break;
        }
        let mut size = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let kind = &hdr[4..8];
        let mut header_len = 8u64;
        if size == 1 {
            let mut ext = [0u8; 8];
            if f.read_exact(&mut ext).is_err() {
                break;
            }
            size = u64::from_be_bytes(ext);
            header_len = 16;
        } else if size == 0 {
            size = end - pos;
        }
        if size < header_len || pos + size > end {
            break;
        }

        let payload_start = pos + header_len;
        let payload_end = pos + size;

        match kind {
            b"moov" | b"trak" => {
                scan_atoms(f, payload_start, payload_end, meta, depth + 1);
            }
            b"mvhd" => {
                let mut buf = [0u8; 32];
                let to_read = ((payload_end - payload_start) as usize).min(buf.len());
                if f.read_exact(&mut buf[..to_read]).is_ok() && to_read >= 20 {
                    let version = buf[0];
                    if version == 0 && to_read >= 20 {
                        let timescale = u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]) as u64;
                        let duration = u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]) as u64;
                        if timescale > 0 {
                            meta.duration_ms = Some(((duration * 1000) / timescale) as i64);
                        }
                    } else if version == 1 && to_read >= 32 {
                        let timescale = u32::from_be_bytes([buf[20], buf[21], buf[22], buf[23]]) as u64;
                        let duration = u64::from_be_bytes([
                            buf[24], buf[25], buf[26], buf[27], buf[28], buf[29], buf[30], buf[31],
                        ]);
                        if timescale > 0 {
                            meta.duration_ms = Some(((duration * 1000) / timescale) as i64);
                        }
                    }
                }
            }
            b"tkhd" => {
                let mut buf = [0u8; 96];
                let to_read = ((payload_end - payload_start) as usize).min(buf.len());
                if f.read_exact(&mut buf[..to_read]).is_ok() {
                    let version = buf[0];
                    let off = if version == 1 { 88 } else { 76 };
                    if to_read >= off + 8 {
                        let w = u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]) >> 16;
                        let h = u32::from_be_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]) >> 16;
                        if w > 0 && h > 0 {
                            meta.width = w as i32;
                            meta.height = h as i32;
                        }
                    }
                }
            }
            _ => {}
        }
        pos += size;
    }
}

/// Detect optional `ffmpeg` binary in `models/tools/ffmpeg[.exe]` or system PATH.
pub fn find_ffmpeg(models_dir: &Path) -> Option<PathBuf> {
    let candidates = [
        models_dir.join("tools").join("ffmpeg.exe"),
        models_dir.join("tools").join("ffmpeg"),
        models_dir.join("ffmpeg.exe"),
    ];
    for c in candidates {
        if c.exists() {
            return Some(c);
        }
    }
    if Command::new("ffmpeg").arg("-version").output().is_ok() {
        return Some(PathBuf::from("ffmpeg"));
    }
    None
}

/// Extract a single JPEG poster frame from a video if `ffmpeg` is available.
pub fn extract_video_frame_jpeg(ffmpeg: &Path, video_path: &Path, seek_sec: f64) -> Option<Vec<u8>> {
    let out = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-ss",
            &format!("{seek_sec:.2}"),
            "-i",
        ])
        .arg(video_path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "scale='min(1280,iw)':-2",
            "-f",
            "image2pipe",
            "-vcodec",
            "mjpeg",
            "-q:v",
            "3",
            "pipe:1",
        ])
        .output()
        .ok()?;
    if out.status.success() && !out.stdout.is_empty() {
        Some(out.stdout)
    } else {
        None
    }
}
