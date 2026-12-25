use crate::ai::visual_embed::compute_visual_embedding;
use crate::media::raw::{extract_raw_embedded_jpeg, is_raw_extension};
use crate::media::video::{extract_video_frame_jpeg, find_ffmpeg, is_video_extension, parse_mp4_meta};
use crate::search::geo::OfflineGeocoder;
use anyhow::Result;
use base64::Engine;
use chrono::{NaiveDateTime, TimeZone, Utc};
use exif::{In, Tag, Value};
use fast_image_resize::images::Image as FirImage;
use fast_image_resize::{PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::{DynamicImage, GenericImageView, ImageFormat};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

#[derive(Debug, Default, Clone)]
pub struct ExifMetadata {
    pub taken_at_ms: Option<i64>,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens_model: Option<String>,
    pub focal_length: Option<f64>,
    pub aperture: Option<f64>,
    pub shutter_speed: Option<String>,
    pub iso: Option<i32>,
    pub gps_lat: Option<f64>,
    pub gps_lon: Option<f64>,
    pub orientation: u32,
}

pub struct ProcessedMedia {
    pub media_type: String,
    pub mime_type: String,
    pub width: i32,
    pub height: i32,
    pub taken_at_ms: i64,
    pub exif: ExifMetadata,
    pub country: Option<String>,
    pub admin1: Option<String>,
    pub city: Option<String>,
    pub location_name: Option<String>,
    pub thumbhash_b64: Option<String>,
    pub dominant_color: Option<String>,
    pub thumb_webp: Option<Vec<u8>>,
    pub preview_webp: Option<Vec<u8>>,
    pub visual_embedding: Option<Vec<f32>>,
    pub duration_ms: Option<i64>,
}

/// Process a photo/raw/video in a single decode pass:
/// EXIF -> Offline Geo -> SIMD Resize (400px thumb + 1440px preview) -> WebP -> ThumbHash -> 256d Visual Embedding.
pub fn process_media_file(
    path: &Path,
    filename: &str,
    fallback_mtime_ms: Option<i64>,
    geocoder: &OfflineGeocoder,
    models_dir: &Path,
) -> Result<ProcessedMedia> {
    let ext = Path::new(filename)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();

    let mime_type = mime_guess::from_path(filename)
        .first_or_octet_stream()
        .to_string();

    let media_type = if is_video_extension(&ext) {
        "video"
    } else if is_raw_extension(&ext) {
        "raw"
    } else {
        "photo"
    }
    .to_string();

    let exif = parse_exif(path);
    let fallback_ts = fallback_mtime_ms.unwrap_or_else(|| Utc::now().timestamp_millis());
    let taken_at_ms = exif.taken_at_ms.unwrap_or(fallback_ts);

    let (country, admin1, city, location_name) = match (exif.gps_lat, exif.gps_lon) {
        (Some(lat), Some(lon)) => match geocoder.reverse(lat, lon) {
            Some(g) => (Some(g.country), Some(g.admin1), Some(g.city), Some(g.display_name)),
            None => (None, None, None, None),
        },
        _ => (None, None, None, None),
    };

    if media_type == "video" {
        let vmeta = parse_mp4_meta(path);
        let video_taken_at = vmeta
            .creation_time_ms
            .or(exif.taken_at_ms)
            .unwrap_or(fallback_ts);
        let mut video_exif = exif;
        if video_exif.gps_lat.is_none() && vmeta.gps_lat.is_some() {
            video_exif.gps_lat = vmeta.gps_lat;
            video_exif.gps_lon = vmeta.gps_lon;
        }
        let (v_country, v_admin1, v_city, v_loc) = match (video_exif.gps_lat, video_exif.gps_lon) {
            (Some(lat), Some(lon)) => match geocoder.reverse(lat, lon) {
                Some(g) => (Some(g.country), Some(g.admin1), Some(g.city), Some(g.display_name)),
                None => (country, admin1, city, location_name),
            },
            _ => (country, admin1, city, location_name),
        };

        let mut width = vmeta.width.max(0);
        let mut height = vmeta.height.max(0);
        let mut thumb_webp = None;
        let mut preview_webp = None;
        let mut thumbhash_b64 = None;
        let mut dominant_color = None;
        let mut visual_embedding = None;

        if let Some(ffmpeg) = find_ffmpeg(models_dir) {
            let seek = vmeta
                .duration_ms
                .map(|d| ((d as f64 / 1000.0) * 0.15).min(3.0))
                .unwrap_or(0.5);
            if let Some(jpeg) = extract_video_frame_jpeg(&ffmpeg, path, seek)
                .or_else(|| extract_video_frame_jpeg(&ffmpeg, path, 0.0))
            {
                if let Ok(img) = image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg) {
                    if width == 0 || height == 0 {
                        width = img.width() as i32;
                        height = img.height() as i32;
                    }
                    let deriv = build_image_derivatives(&img);
                    thumb_webp = deriv.thumb_webp;
                    preview_webp = deriv.preview_webp;
                    thumbhash_b64 = deriv.thumbhash_b64;
                    dominant_color = deriv.dominant_color;
                    visual_embedding = deriv.visual_embedding;
                }
            }
        }

        return Ok(ProcessedMedia {
            media_type,
            mime_type,
            width: if width > 0 { width } else { 1280 },
            height: if height > 0 { height } else { 720 },
            taken_at_ms: video_taken_at,
            exif: video_exif,
            country: v_country,
            admin1: v_admin1,
            city: v_city,
            location_name: v_loc,
            thumbhash_b64,
            dominant_color,
            thumb_webp,
            preview_webp,
            visual_embedding,
            duration_ms: vmeta.duration_ms,
        });
    }

    // Decode image via magic bytes (`with_guessed_format`), never relying on temp `.part` extension!
    let decoded = if media_type == "raw" {
        extract_raw_embedded_jpeg(path)
            .and_then(|bytes| image::load_from_memory(&bytes).ok())
            .or_else(|| {
                image::ImageReader::open(path)
                    .ok()
                    .and_then(|r| r.with_guessed_format().ok())
                    .and_then(|r| r.decode().ok())
            })
    } else {
        image::ImageReader::open(path)
            .ok()
            .and_then(|r| r.with_guessed_format().ok())
            .and_then(|r| r.decode().ok())
    };

    if let Some(raw_img) = decoded {
        let img = apply_exif_orientation(raw_img, exif.orientation);
        let (w, h) = img.dimensions();
        let deriv = build_image_derivatives(&img);
        Ok(ProcessedMedia {
            media_type,
            mime_type,
            width: w as i32,
            height: h as i32,
            taken_at_ms,
            exif,
            country,
            admin1,
            city,
            location_name,
            thumbhash_b64: deriv.thumbhash_b64,
            dominant_color: deriv.dominant_color,
            thumb_webp: deriv.thumb_webp,
            preview_webp: deriv.preview_webp,
            visual_embedding: deriv.visual_embedding,
            duration_ms: None,
        })
    } else {
        Ok(ProcessedMedia {
            media_type,
            mime_type,
            width: 0,
            height: 0,
            taken_at_ms,
            exif,
            country,
            admin1,
            city,
            location_name,
            thumbhash_b64: None,
            dominant_color: None,
            thumb_webp: None,
            preview_webp: None,
            visual_embedding: None,
            duration_ms: None,
        })
    }
}

struct ImageDerivatives {
    thumb_webp: Option<Vec<u8>>,
    preview_webp: Option<Vec<u8>>,
    thumbhash_b64: Option<String>,
    dominant_color: Option<String>,
    visual_embedding: Option<Vec<f32>>,
}

fn build_image_derivatives(img: &DynamicImage) -> ImageDerivatives {
    let preview_img = simd_resize_max_edge(img, 1440);
    // Resize thumb from the already-downscaled preview -> even faster!
    let thumb_img = simd_resize_max_edge(&preview_img, 420);
    let tiny_img = simd_resize_max_edge(&thumb_img, 96);

    let preview_webp = encode_webp(&preview_img, 84.0);
    let thumb_webp = encode_webp(&thumb_img, 80.0);

    let rgba = tiny_img.to_rgba8();
    let th_bytes = thumbhash::rgba_to_thumb_hash(
        rgba.width() as usize,
        rgba.height() as usize,
        rgba.as_raw(),
    );
    let thumbhash_b64 = Some(base64::engine::general_purpose::STANDARD.encode(th_bytes));
    let dominant_color = Some(compute_dominant_hex(&tiny_img));
    let visual_embedding = Some(compute_visual_embedding(&tiny_img));

    ImageDerivatives {
        thumb_webp,
        preview_webp,
        thumbhash_b64,
        dominant_color,
        visual_embedding,
    }
}

/// Blazing-fast SIMD image downscale using `fast_image_resize`.
pub fn simd_resize_max_edge(img: &DynamicImage, max_edge: u32) -> DynamicImage {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 || (w <= max_edge && h <= max_edge) {
        return img.clone();
    }
    let scale = max_edge as f64 / w.max(h) as f64;
    let dst_w = ((w as f64 * scale).round() as u32).max(1);
    let dst_h = ((h as f64 * scale).round() as u32).max(1);

    let rgb = img.to_rgb8();
    let src_dyn = DynamicImage::ImageRgb8(rgb);
    let mut dst_img = FirImage::new(dst_w, dst_h, PixelType::U8x3);
    let mut resizer = Resizer::new();
    let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(
        fast_image_resize::FilterType::Bilinear,
    ));
    if resizer.resize(&src_dyn, &mut dst_img, Some(&opts)).is_ok() {
        if let Some(buf) = image::RgbImage::from_raw(dst_w, dst_h, dst_img.into_vec()) {
            return DynamicImage::ImageRgb8(buf);
        }
    }
    img.resize(dst_w, dst_h, image::imageops::FilterType::Triangle)
}

pub fn encode_webp(img: &DynamicImage, quality: f32) -> Option<Vec<u8>> {
    let rgb = img.to_rgb8();
    let enc = webp::Encoder::from_rgb(rgb.as_raw(), rgb.width(), rgb.height());
    let mem = enc.encode(quality);
    Some(mem.to_vec())
}

fn compute_dominant_hex(img: &DynamicImage) -> String {
    let rgb = img.to_rgb8();
    let (mut r_sum, mut g_sum, mut b_sum, mut count) = (0u64, 0u64, 0u64, 0u64);
    for p in rgb.pixels() {
        r_sum += p[0] as u64;
        g_sum += p[1] as u64;
        b_sum += p[2] as u64;
        count += 1;
    }
    if count == 0 {
        return "#20242c".to_string();
    }
    format!(
        "#{:02x}{:02x}{:02x}",
        (r_sum / count) as u8,
        (g_sum / count) as u8,
        (b_sum / count) as u8
    )
}

fn apply_exif_orientation(img: DynamicImage, orientation: u32) -> DynamicImage {
    match orientation {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}

pub fn parse_exif(path: &Path) -> ExifMetadata {
    let mut meta = ExifMetadata {
        orientation: 1,
        ..Default::default()
    };
    let Ok(file) = File::open(path) else {
        return meta;
    };
    let mut reader = BufReader::new(file);
    let Ok(exif) = exif::Reader::new().read_from_container(&mut reader) else {
        return meta;
    };

    if let Some(f) = exif.get_field(Tag::Orientation, In::PRIMARY) {
        if let Some(v) = f.value.get_uint(0) {
            meta.orientation = v;
        }
    }

    for tag in [Tag::DateTimeOriginal, Tag::DateTimeDigitized, Tag::DateTime] {
        if let Some(f) = exif.get_field(tag, In::PRIMARY) {
            let s = f.display_value().to_string();
            let cleaned = s.trim_matches('"').trim();
            for fmt in ["%Y-%m-%d %H:%M:%S", "%Y:%m:%d %H:%M:%S"] {
                if let Ok(ndt) = NaiveDateTime::parse_from_str(cleaned, fmt) {
                    meta.taken_at_ms = Some(Utc.from_utc_datetime(&ndt).timestamp_millis());
                    break;
                }
            }
            if meta.taken_at_ms.is_some() {
                break;
            }
        }
    }

    if let Some(f) = exif.get_field(Tag::Make, In::PRIMARY) {
        meta.camera_make = clean_exif_str(&f.display_value().to_string());
    }
    if let Some(f) = exif.get_field(Tag::Model, In::PRIMARY) {
        meta.camera_model = clean_exif_str(&f.display_value().to_string());
    }
    if let Some(f) = exif.get_field(Tag::LensModel, In::PRIMARY) {
        meta.lens_model = clean_exif_str(&f.display_value().to_string());
    }
    if let Some(f) = exif.get_field(Tag::FocalLength, In::PRIMARY) {
        if let Value::Rational(ref v) = f.value {
            if let Some(r) = v.first() {
                if r.denom != 0 {
                    meta.focal_length = Some((r.to_f64() * 10.0).round() / 10.0);
                }
            }
        }
    }
    if let Some(f) = exif.get_field(Tag::FNumber, In::PRIMARY) {
        if let Value::Rational(ref v) = f.value {
            if let Some(r) = v.first() {
                if r.denom != 0 {
                    meta.aperture = Some((r.to_f64() * 10.0).round() / 10.0);
                }
            }
        }
    }
    if let Some(f) = exif.get_field(Tag::ExposureTime, In::PRIMARY) {
        if let Value::Rational(ref v) = f.value {
            if let Some(r) = v.first() {
                if r.denom != 0 {
                    let secs = r.to_f64();
                    if secs > 0.0 && secs < 0.5 {
                        meta.shutter_speed = Some(format!("1/{}s", (1.0 / secs).round() as u32));
                    } else if secs > 0.0 {
                        meta.shutter_speed = Some(format!("{secs:.1}s"));
                    }
                }
            }
        }
    }
    if let Some(f) = exif.get_field(Tag::PhotographicSensitivity, In::PRIMARY) {
        if let Some(v) = f.value.get_uint(0) {
            meta.iso = Some(v as i32);
        }
    }

    // GPS Coordinates
    if let (Some(lat_f), Some(lon_f)) = (
        exif.get_field(Tag::GPSLatitude, In::PRIMARY),
        exif.get_field(Tag::GPSLongitude, In::PRIMARY),
    ) {
        if let (Some(mut lat), Some(mut lon)) = (
            dms_to_decimal(&lat_f.value),
            dms_to_decimal(&lon_f.value),
        ) {
            if let Some(r) = exif.get_field(Tag::GPSLatitudeRef, In::PRIMARY) {
                if r.display_value().to_string().contains('S') {
                    lat = -lat;
                }
            }
            if let Some(r) = exif.get_field(Tag::GPSLongitudeRef, In::PRIMARY) {
                if r.display_value().to_string().contains('W') {
                    lon = -lon;
                }
            }
            if (-90.0..=90.0).contains(&lat)
                && (-180.0..=180.0).contains(&lon)
                && (lat.abs() > 1e-5 || lon.abs() > 1e-5)
            {
                meta.gps_lat = Some(lat);
                meta.gps_lon = Some(lon);
            }
        }
    }

    meta
}

fn dms_to_decimal(val: &Value) -> Option<f64> {
    if let Value::Rational(v) = val {
        if v.len() >= 3 && v[0].denom != 0 && v[1].denom != 0 && v[2].denom != 0 {
            let deg = v[0].to_f64();
            let min = v[1].to_f64();
            let sec = v[2].to_f64();
            return Some(deg + min / 60.0 + sec / 3600.0);
        }
    }
    None
}

fn clean_exif_str(s: &str) -> Option<String> {
    let c = s.trim_matches('"').trim();
    if c.is_empty() {
        None
    } else {
        Some(c.to_string())
    }
}
