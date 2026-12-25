use crate::ai::visual_embed::compute_visual_embedding;
use crate::media::processor::{encode_webp, simd_resize_max_edge};
use image::{DynamicImage, ImageFormat};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;

/// MP4 epoch is 1904-01-01 00:00:00 UTC -> 2,082,844,800 seconds before 1970-01-01.
const MP4_EPOCH_OFFSET_SECS: i64 = 2_082_844_800;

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
    pub creation_time_ms: Option<i64>,
    pub gps_lat: Option<f64>,
    pub gps_lon: Option<f64>,
}

pub struct ExtractedKeyframe {
    pub timestamp_ms: i64,
    pub image: DynamicImage,
    pub thumb_webp: Option<Vec<u8>>,
}

/// Pure-Rust ISO BMFF (MP4/MOV) parser extracting duration, dimensions,
/// `mvhd` creation_time, and mobile GPS (`©xyz` / ISO 6709 location atom) without ffmpeg.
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
    if depth > 7 {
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
        let payload_len = payload_end - payload_start;

        match kind {
            b"moov" | b"trak" | b"udta" | b"ilst" => {
                scan_atoms(f, payload_start, payload_end, meta, depth + 1);
            }
            b"meta" => {
                // QuickTime `meta` may be FullBox (+4 bytes version/flags) or plain container; scan both
                if payload_len > 12 {
                    let mut probe = [0u8; 4];
                    if f.seek(SeekFrom::Start(payload_start)).is_ok()
                        && f.read_exact(&mut probe).is_ok()
                    {
                        let inner_start = if probe == [0, 0, 0, 0] {
                            payload_start + 4
                        } else {
                            payload_start
                        };
                        scan_atoms(f, inner_start, payload_end, meta, depth + 1);
                    }
                    // Also scan raw meta bytes for ISO 6709 GPS string (e.g. Apple QuickTime location key)
                    if meta.gps_lat.is_none() && payload_len <= 256 * 1024 {
                        try_extract_iso6709_from_range(f, payload_start, payload_len as usize, meta);
                    }
                }
            }
            b"\xa9xyz" | b"loci" => {
                if meta.gps_lat.is_none() && payload_len <= 4096 {
                    try_extract_iso6709_from_range(f, payload_start, payload_len as usize, meta);
                }
            }
            b"mvhd" => {
                let mut buf = [0u8; 36];
                let to_read = (payload_len as usize).min(buf.len());
                if f.read_exact(&mut buf[..to_read]).is_ok() && to_read >= 20 {
                    let version = buf[0];
                    if version == 0 && to_read >= 20 {
                        let creation_mp4 =
                            u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as i64;
                        set_mp4_creation_time(creation_mp4, meta);
                        let timescale =
                            u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]) as u64;
                        let duration =
                            u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]) as u64;
                        if timescale > 0 {
                            meta.duration_ms = Some(((duration * 1000) / timescale) as i64);
                        }
                    } else if version == 1 && to_read >= 32 {
                        let creation_mp4 = u64::from_be_bytes([
                            buf[4], buf[5], buf[6], buf[7], buf[8], buf[9], buf[10], buf[11],
                        ]) as i64;
                        set_mp4_creation_time(creation_mp4, meta);
                        let timescale =
                            u32::from_be_bytes([buf[20], buf[21], buf[22], buf[23]]) as u64;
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
                let to_read = (payload_len as usize).min(buf.len());
                if f.read_exact(&mut buf[..to_read]).is_ok() {
                    let version = buf[0];
                    let off = if version == 1 { 88 } else { 76 };
                    if to_read >= off + 8 {
                        let w = u32::from_be_bytes([
                            buf[off],
                            buf[off + 1],
                            buf[off + 2],
                            buf[off + 3],
                        ]) >> 16;
                        let h = u32::from_be_bytes([
                            buf[off + 4],
                            buf[off + 5],
                            buf[off + 6],
                            buf[off + 7],
                        ]) >> 16;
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

fn set_mp4_creation_time(creation_mp4_secs: i64, meta: &mut VideoMeta) {
    if creation_mp4_secs > MP4_EPOCH_OFFSET_SECS {
        let unix_secs = creation_mp4_secs - MP4_EPOCH_OFFSET_SECS;
        // Sanity check: between 1995-01-01 and 2100-01-01
        if (788_918_400..4_102_444_800).contains(&unix_secs) {
            meta.creation_time_ms = Some(unix_secs * 1000);
        }
    }
}

fn try_extract_iso6709_from_range(f: &mut File, start: u64, len: usize, meta: &mut VideoMeta) {
    let mut buf = vec![0u8; len];
    if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut buf).is_err() {
        return;
    }
    let text = String::from_utf8_lossy(&buf);
    if let Some((lat, lon)) = parse_iso6709_gps(&text) {
        meta.gps_lat = Some(lat);
        meta.gps_lon = Some(lon);
    }
}

/// Parse ISO 6709 coordinate strings embedded in iPhone/Android/FFmpeg MP4 & MOV files,
/// e.g. `+35.6762+139.6503/`, `+39.9042+116.4074+043.000/`, `-33.8688+151.2093/`.
pub fn parse_iso6709_gps(s: &str) -> Option<(f64, f64)> {
    let bytes = s.as_bytes();
    let n = bytes.len();
    for i in 0..n {
        if bytes[i] != b'+' && bytes[i] != b'-' {
            continue;
        }
        // Parse latitude `[+-]DD.DDDD`
        let mut j = i + 1;
        let mut saw_dot_lat = false;
        while j < n && (bytes[j].is_ascii_digit() || (bytes[j] == b'.' && !saw_dot_lat)) {
            if bytes[j] == b'.' {
                saw_dot_lat = true;
            }
            j += 1;
        }
        if !saw_dot_lat || j - i < 5 || j >= n || (bytes[j] != b'+' && bytes[j] != b'-') {
            continue;
        }
        // Parse longitude `[+-]DDD.DDDD`
        let lon_start = j;
        let mut k = lon_start + 1;
        let mut saw_dot_lon = false;
        while k < n && (bytes[k].is_ascii_digit() || (bytes[k] == b'.' && !saw_dot_lon)) {
            if bytes[k] == b'.' {
                saw_dot_lon = true;
            }
            k += 1;
        }
        if !saw_dot_lon || k - lon_start < 5 {
            continue;
        }
        if let (Ok(lat), Ok(lon)) = (s[i..lon_start].parse::<f64>(), s[lon_start..k].parse::<f64>())
        {
            if (-90.0..=90.0).contains(&lat)
                && (-180.0..=180.0).contains(&lon)
                && (lat.abs() > 1e-5 || lon.abs() > 1e-5)
            {
                return Some((lat, lon));
            }
        }
    }
    None
}

/// Detect portable `ffmpeg` binary in `models/tools/ffmpeg[.exe]` or system PATH.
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

/// Extract a single JPEG frame from a video at `seek_sec` via fast input-seeking (`-ss` before `-i`).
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

/// Smart CPU-friendly multi-keyframe extractor with 256-dim visual redundancy pruning:
/// 1. Computes adaptive timestamps across the video duration (capped at 36 samples)
/// 2. Uses fast input-side seeking (`-ss` before `-i`) so ffmpeg jumps directly via MP4 keyframe index
/// 3. Deduplicates static/near-identical adjacent scenes (cosine >= 0.92) BEFORE running expensive AI!
pub fn extract_video_keyframes(
    ffmpeg: &Path,
    video_path: &Path,
    duration_ms: Option<i64>,
) -> Vec<ExtractedKeyframe> {
    let dur_sec = duration_ms
        .map(|d| (d as f64 / 1000.0).max(0.5))
        .unwrap_or(10.0);

    // Choose adaptive sampling interval so short clips catch rapid scene changes and long videos stay bounded
    let step_sec = if dur_sec <= 16.0 {
        2.0
    } else if dur_sec <= 60.0 {
        3.5
    } else if dur_sec <= 180.0 {
        5.0
    } else {
        (dur_sec / 36.0).max(5.0)
    };

    let mut timestamps = Vec::new();
    let mut t = 0.25f64.min(dur_sec * 0.1);
    while t < dur_sec && timestamps.len() < 36 {
        timestamps.push(t);
        t += step_sec;
    }
    if timestamps.is_empty() {
        timestamps.push(0.0);
    }

    let mut kept: Vec<ExtractedKeyframe> = Vec::new();
    let mut last_vec: Option<Vec<f32>> = None;

    for ts in timestamps {
        let Some(jpeg) = extract_video_frame_jpeg(ffmpeg, video_path, ts) else {
            continue;
        };
        let Ok(img) = image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg) else {
            continue;
        };

        // Fast 256-dim visual dedup (< 0.5ms): skip static/redundant frames to save 60-80% CPU AI time
        let small = simd_resize_max_edge(&img, 128);
        let vis = compute_visual_embedding(&small);
        if let Some(ref prev) = last_vec {
            let sim: f32 = prev.iter().zip(&vis).map(|(a, b)| a * b).sum();
            if sim >= 0.92 {
                continue;
            }
        }
        last_vec = Some(vis);

        let thumb_img = simd_resize_max_edge(&img, 360);
        let thumb_webp = encode_webp(&thumb_img, 78.0);
        kept.push(ExtractedKeyframe {
            timestamp_ms: (ts * 1000.0).round() as i64,
            image: img,
            thumb_webp,
        });
    }

    kept
}
