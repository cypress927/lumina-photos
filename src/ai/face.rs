use crate::ai::clip::{build_session, l2_normalize};
use crate::ai::pool::SessionPool;
use crate::media::processor::encode_webp;
use anyhow::Result;
use image::{DynamicImage, GenericImageView};
use ndarray::Array4;
use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct DetectedFace {
    /// Normalized [0..1] bounding box
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub score: f64,
    pub embedding: Vec<f32>,
    pub avatar_webp: Option<Vec<u8>>,
}

/// InsightFace SCRFD + MobileFaceNet/ArcFace ONNX engine backed by lock-free `SessionPool`s.
pub struct FaceEngine {
    det_pool: SessionPool<Session>,
    rec_pool: SessionPool<Session>,
}

impl FaceEngine {
    pub fn try_load(
        env: &Environment,
        models_root: &Path,
        face_dir: &Path,
        workers: usize,
        threads: usize,
    ) -> Result<Option<Self>> {
        let det_path = ["det.onnx", "det_500m.onnx", "det_2.5g.onnx", "det_10g.onnx"]
            .iter()
            .map(|n| face_dir.join(n))
            .find(|p| p.exists());
        let rec_path = ["rec.onnx", "w600k_mbf.onnx", "w600k_r50.onnx", "arcface.onnx"]
            .iter()
            .map(|n| face_dir.join(n))
            .find(|p| p.exists());

        let (Some(det_path), Some(rec_path)) = (det_path, rec_path) else {
            return Ok(None);
        };

        let count = workers.clamp(1, 8);
        let mut dets = Vec::with_capacity(count);
        let mut recs = Vec::with_capacity(count);
        for _ in 0..count {
            dets.push(build_session(env, models_root, &det_path, threads, false)?);
            recs.push(build_session(env, models_root, &rec_path, threads, false)?);
        }
        Ok(Some(Self {
            det_pool: SessionPool::new(dets),
            rec_pool: SessionPool::new(recs),
        }))
    }

    pub fn detect_and_embed(&self, img: &DynamicImage) -> Result<Vec<DetectedFace>> {
        let raw_boxes = self.detect_scrfd(img, 0.55)?;
        let (iw, ih) = img.dimensions();
        if iw == 0 || ih == 0 {
            return Ok(Vec::new());
        }

        let mut results = Vec::new();
        for (x1, y1, x2, y2, score) in raw_boxes.into_iter().take(20) {
            let bw = (x2 - x1).max(1.0);
            let bh = (y2 - y1).max(1.0);
            if bw < 20.0 || bh < 20.0 {
                continue;
            }
            // Tight crop for ArcFace recognition
            let rx = (x1.max(0.0)) as u32;
            let ry = (y1.max(0.0)) as u32;
            let rw = (x2.min(iw as f32) - rx as f32).max(1.0) as u32;
            let rh = (y2.min(ih as f32) - ry as f32).max(1.0) as u32;
            let face_crop = img.crop_imm(rx, ry, rw, rh);

            let embedding = self.embed_face(&face_crop)?;

            // Padded square avatar crop for crisp UI thumbnails
            let side = bw.max(bh) * 1.45;
            let cx = (x1 + x2) * 0.5;
            let cy = (y1 + y2) * 0.5;
            let ax = (cx - side * 0.5).max(0.0) as u32;
            let ay = (cy - side * 0.5).max(0.0) as u32;
            let aw = ((cx + side * 0.5).min(iw as f32) - ax as f32).max(1.0) as u32;
            let ah = ((cy + side * 0.5).min(ih as f32) - ay as f32).max(1.0) as u32;
            let avatar = img
                .crop_imm(ax, ay, aw, ah)
                .resize_to_fill(160, 160, image::imageops::FilterType::Triangle);
            let avatar_webp = encode_webp(&avatar, 82.0);

            results.push(DetectedFace {
                x: (x1 / iw as f32).clamp(0.0, 1.0) as f64,
                y: (y1 / ih as f32).clamp(0.0, 1.0) as f64,
                w: (bw / iw as f32).clamp(0.0, 1.0) as f64,
                h: (bh / ih as f32).clamp(0.0, 1.0) as f64,
                score: score as f64,
                embedding,
                avatar_webp,
            });
        }
        Ok(results)
    }

    fn detect_scrfd(&self, img: &DynamicImage, score_thresh: f32) -> Result<Vec<(f32, f32, f32, f32, f32)>> {
        let (orig_w, orig_h) = img.dimensions();
        let input_sz = 640u32;
        let scale = (input_sz as f32 / orig_w.max(orig_h) as f32).min(1.0);
        let new_w = ((orig_w as f32 * scale).round() as u32).clamp(1, input_sz);
        let new_h = ((orig_h as f32 * scale).round() as u32).clamp(1, input_sz);
        let resized = img
            .resize_exact(new_w, new_h, image::imageops::FilterType::Triangle)
            .to_rgb8();

        let mut arr = Array4::<f32>::zeros((1, 3, input_sz as usize, input_sz as usize));
        for y in 0..new_h as usize {
            for x in 0..new_w as usize {
                let p = resized.get_pixel(x as u32, y as u32);
                arr[[0, 0, y, x]] = (p[0] as f32 - 127.5) / 128.0;
                arr[[0, 1, y, x]] = (p[1] as f32 - 127.5) / 128.0;
                arr[[0, 2, y, x]] = (p[2] as f32 - 127.5) / 128.0;
            }
        }

        let tensor = Tensor::from_array(arr)?;
        let mut sess = self.det_pool.acquire();
        let in_name = sess
            .inputs()
            .first()
            .map(|i| i.name().to_string())
            .unwrap_or_else(|| "input.1".to_string());

        let outputs = sess.run(vec![(in_name, tensor.into_dyn())])?;

        // Standard SCRFD exports 6 or 9 outputs grouped by [scores(3), bboxes(3), kps(3)] for strides 8, 16, 32
        let fmc = 3usize;
        if outputs.len() < 6 {
            return Ok(Vec::new());
        }
        let strides = [8usize, 16, 32];
        let mut proposals: Vec<(f32, f32, f32, f32, f32)> = Vec::new();

        for (si, &stride) in strides.iter().enumerate() {
            let (_, scores) = outputs[si].try_extract_tensor::<f32>()?;
            let (_, bboxes) = outputs[si + fmc].try_extract_tensor::<f32>()?;
            let grid_w = (input_sz as usize) / stride;
            let grid_h = (input_sz as usize) / stride;
            let num_anchors = scores.len() / (grid_w * grid_h).max(1);

            for i in 0..scores.len() {
                let sc = scores[i];
                if sc < score_thresh || (i * 4 + 3) >= bboxes.len() {
                    continue;
                }
                let cell = i / num_anchors.max(1);
                let cx = ((cell % grid_w) * stride) as f32;
                let cy = ((cell / grid_w) * stride) as f32;

                let x1 = (cx - bboxes[i * 4] * stride as f32) / scale;
                let y1 = (cy - bboxes[i * 4 + 1] * stride as f32) / scale;
                let x2 = (cx + bboxes[i * 4 + 2] * stride as f32) / scale;
                let y2 = (cy + bboxes[i * 4 + 3] * stride as f32) / scale;
                proposals.push((x1, y1, x2, y2, sc));
            }
        }

        Ok(nms(proposals, 0.4))
    }

    fn embed_face(&self, face_crop: &DynamicImage) -> Result<Vec<f32>> {
        let resized = face_crop
            .resize_exact(112, 112, image::imageops::FilterType::Triangle)
            .to_rgb8();
        let mut arr = Array4::<f32>::zeros((1, 3, 112, 112));
        for y in 0..112 {
            for x in 0..112 {
                let p = resized.get_pixel(x as u32, y as u32);
                arr[[0, 0, y, x]] = (p[0] as f32 - 127.5) / 127.5;
                arr[[0, 1, y, x]] = (p[1] as f32 - 127.5) / 127.5;
                arr[[0, 2, y, x]] = (p[2] as f32 - 127.5) / 127.5;
            }
        }
        let tensor = Tensor::from_array(arr)?;
        let mut sess = self.rec_pool.acquire();
        let in_name = sess
            .inputs()
            .first()
            .map(|i| i.name().to_string())
            .unwrap_or_else(|| "input.1".to_string());
        let outputs = sess.run(vec![(in_name, tensor.into_dyn())])?;
        let (_, emb) = outputs[0].try_extract_tensor::<f32>()?;
        Ok(l2_normalize(emb))
    }
}

fn nms(mut boxes: Vec<(f32, f32, f32, f32, f32)>, iou_thresh: f32) -> Vec<(f32, f32, f32, f32, f32)> {
    boxes.sort_by(|a, b| b.4.partial_cmp(&a.4).unwrap_or(std::cmp::Ordering::Equal));
    let mut keep = Vec::new();
    let mut suppressed = vec![false; boxes.len()];

    for i in 0..boxes.len() {
        if suppressed[i] {
            continue;
        }
        keep.push(boxes[i]);
        let a = boxes[i];
        let area_a = (a.2 - a.0).max(0.0) * (a.3 - a.1).max(0.0);
        for j in (i + 1)..boxes.len() {
            if suppressed[j] {
                continue;
            }
            let b = boxes[j];
            let ix1 = a.0.max(b.0);
            let iy1 = a.1.max(b.1);
            let ix2 = a.2.min(b.2);
            let iy2 = a.3.min(b.3);
            let inter = (ix2 - ix1).max(0.0) * (iy2 - iy1).max(0.0);
            let area_b = (b.2 - b.0).max(0.0) * (b.3 - b.1).max(0.0);
            let iou = inter / (area_a + area_b - inter + 1e-6);
            if iou > iou_thresh {
                suppressed[j] = true;
            }
        }
    }
    keep
}
