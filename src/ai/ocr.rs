use crate::ai::clip::build_session;
use crate::ai::pool::SessionPool;
use anyhow::Result;
use image::{DynamicImage, GenericImageView};
use ndarray::Array4;
use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use std::collections::VecDeque;
use std::path::Path;

/// RapidOCR / PaddleOCR (PP-OCRv4 / PP-OCRv5) ONNX Engine with **Det-First Fast Skip**
/// backed by lock-free `SessionPool`s for true multi-worker CPU parallelism!
pub struct OcrEngine {
    det_pool: SessionPool<Session>,
    rec_pool: SessionPool<Session>,
    dict: Vec<String>,
}

impl OcrEngine {
    pub fn try_load(
        env: &Environment,
        models_root: &Path,
        ocr_dir: &Path,
        workers: usize,
        threads: usize,
    ) -> Result<Option<Self>> {
        let det_path = ["det.onnx", "ch_PP-OCRv4_det_infer.onnx", "ch_PP-OCRv5_det_infer.onnx"]
            .iter()
            .map(|n| ocr_dir.join(n))
            .find(|p| p.exists());
        let rec_path = ["rec.onnx", "ch_PP-OCRv4_rec_infer.onnx", "ch_PP-OCRv5_rec_infer.onnx"]
            .iter()
            .map(|n| ocr_dir.join(n))
            .find(|p| p.exists());
        let dict_path = ["dict.txt", "ppocr_keys_v1.txt"]
            .iter()
            .map(|n| ocr_dir.join(n))
            .find(|p| p.exists());

        let (Some(det_path), Some(rec_path), Some(dict_path)) = (det_path, rec_path, dict_path) else {
            return Ok(None);
        };

        let raw_dict = std::fs::read_to_string(&dict_path)?;
        let mut dict = vec![String::new()]; // CTC blank index 0
        for line in raw_dict.lines() {
            dict.push(line.trim_end_matches('\r').to_string());
        }
        dict.push(" ".to_string());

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
            dict,
        }))
    }

    pub fn recognize(&self, img: &DynamicImage) -> Result<String> {
        let boxes = self.detect_text_boxes(img)?;
        if boxes.is_empty() {
            // Fast skip: no text detected in photo!
            return Ok(String::new());
        }

        let mut lines = Vec::new();
        for (x0, y0, x1, y1) in boxes.into_iter().take(40) {
            let bw = x1.saturating_sub(x0);
            let bh = y1.saturating_sub(y0);
            if bw < 8 || bh < 6 {
                continue;
            }
            let crop = img.crop_imm(x0, y0, bw, bh);
            if let Ok((text, conf)) = self.recognize_crop(&crop) {
                let trimmed = text.trim();
                if !trimmed.is_empty() && conf >= 0.55 {
                    lines.push(trimmed.to_string());
                }
            }
        }
        Ok(lines.join("\n"))
    }

    fn detect_text_boxes(&self, img: &DynamicImage) -> Result<Vec<(u32, u32, u32, u32)>> {
        let (orig_w, orig_h) = img.dimensions();
        if orig_w == 0 || orig_h == 0 {
            return Ok(Vec::new());
        }

        let max_side = 960.0f32;
        let ratio = (max_side / orig_w.max(orig_h) as f32).min(1.0);
        let rw = (((orig_w as f32 * ratio) / 32.0).round() as u32 * 32).max(32);
        let rh = (((orig_h as f32 * ratio) / 32.0).round() as u32 * 32).max(32);

        let resized = img
            .resize_exact(rw, rh, image::imageops::FilterType::Triangle)
            .to_rgb8();

        let mean = [0.485f32, 0.456, 0.406];
        let std = [0.229f32, 0.224, 0.225];
        let mut arr = Array4::<f32>::zeros((1, 3, rh as usize, rw as usize));
        for y in 0..rh as usize {
            for x in 0..rw as usize {
                let p = resized.get_pixel(x as u32, y as u32);
                // PaddleOCR DBNet expects BGR order
                let bgr = [p[2] as f32 / 255.0, p[1] as f32 / 255.0, p[0] as f32 / 255.0];
                for c in 0..3 {
                    arr[[0, c, y, x]] = (bgr[c] - mean[c]) / std[c];
                }
            }
        }

        let tensor = Tensor::from_array(arr)?;
        let mut sess = self.det_pool.acquire();
        let in_name = sess
            .inputs()
            .first()
            .map(|i| i.name().to_string())
            .unwrap_or_else(|| "x".to_string());

        let outputs = sess.run(vec![(in_name, tensor.into_dyn())])?;
        let (shape, prob_map) = outputs[0].try_extract_tensor::<f32>()?;
        let dims: Vec<usize> = shape.iter().map(|&d| d as usize).collect();
        let (mh, mw) = if dims.len() >= 4 {
            (dims[2], dims[3])
        } else {
            (rh as usize, rw as usize)
        };
        if prob_map.len() < mh * mw {
            return Ok(Vec::new());
        }

        // Fast connected components on 2x-downsampled binary mask (p > 0.30)
        let step = 2usize;
        let gw = (mw / step).max(1);
        let gh = (mh / step).max(1);
        let mut visited = vec![false; gw * gh];
        let mut boxes = Vec::new();
        let sx = orig_w as f32 / mw as f32;
        let sy = orig_h as f32 / mh as f32;

        for gy in 0..gh {
            for gx in 0..gw {
                let idx = gy * gw + gx;
                if visited[idx] || prob_map[(gy * step) * mw + (gx * step)] < 0.30 {
                    continue;
                }
                let mut q = VecDeque::new();
                q.push_back((gx, gy));
                visited[idx] = true;
                let (mut min_x, mut max_x, mut min_y, mut max_y) = (gx, gx, gy, gy);
                let mut count = 0usize;

                while let Some((cx, cy)) = q.pop_front() {
                    count += 1;
                    min_x = min_x.min(cx);
                    max_x = max_x.max(cx);
                    min_y = min_y.min(cy);
                    max_y = max_y.max(cy);

                    for (dx, dy) in [(-1isize, 0), (1, 0), (0, -1), (0, 1)] {
                        let nx = cx as isize + dx;
                        let ny = cy as isize + dy;
                        if nx >= 0 && ny >= 0 && (nx as usize) < gw && (ny as usize) < gh {
                            let ni = (ny as usize) * gw + (nx as usize);
                            if !visited[ni]
                                && prob_map[(ny as usize * step) * mw + (nx as usize * step)] >= 0.25
                            {
                                visited[ni] = true;
                                q.push_back((nx as usize, ny as usize));
                            }
                        }
                    }
                }

                if count >= 4 {
                    // DBNet shrinks text kernels inward; standard unclip expansion restores full glyph edges!
                    let bh_px = ((max_y - min_y + 1) * step) as f32 * sy;
                    let pad_x = (bh_px * 0.65).max(8.0);
                    let pad_y = (bh_px * 0.48).max(6.0);
                    let x0 = ((min_x * step) as f32 * sx - pad_x).max(0.0) as u32;
                    let y0 = ((min_y * step) as f32 * sy - pad_y).max(0.0) as u32;
                    let x1 = (((max_x + 1) * step) as f32 * sx + pad_x).min(orig_w as f32) as u32;
                    let y1 = (((max_y + 1) * step) as f32 * sy + pad_y).min(orig_h as f32) as u32;
                    boxes.push((x0, y0, x1, y1));
                }
            }
        }

        // Reading order: top-to-bottom, left-to-right
        boxes.sort_by_key(|b| (b.1 / 16, b.0));
        Ok(boxes)
    }

    fn recognize_crop(&self, crop: &DynamicImage) -> Result<(String, f32)> {
        let (cw, ch) = crop.dimensions();
        let target_h = 48u32;
        let target_w = (((cw as f32 / ch.max(1) as f32) * target_h as f32).ceil() as u32).clamp(16, 640);
        let resized = crop
            .resize_exact(target_w, target_h, image::imageops::FilterType::Triangle)
            .to_rgb8();

        let mut arr = Array4::<f32>::zeros((1, 3, target_h as usize, target_w as usize));
        for y in 0..target_h as usize {
            for x in 0..target_w as usize {
                let p = resized.get_pixel(x as u32, y as u32);
                // PP-OCR Rec uses BGR or RGB normalized to [-1, 1]
                arr[[0, 0, y, x]] = (p[2] as f32 / 255.0 - 0.5) / 0.5;
                arr[[0, 1, y, x]] = (p[1] as f32 / 255.0 - 0.5) / 0.5;
                arr[[0, 2, y, x]] = (p[0] as f32 / 255.0 - 0.5) / 0.5;
            }
        }

        let tensor = Tensor::from_array(arr)?;
        let mut sess = self.rec_pool.acquire();
        let in_name = sess
            .inputs()
            .first()
            .map(|i| i.name().to_string())
            .unwrap_or_else(|| "x".to_string());

        let outputs = sess.run(vec![(in_name, tensor.into_dyn())])?;
        let (shape, probs) = outputs[0].try_extract_tensor::<f32>()?;
        let dims: Vec<usize> = shape.iter().map(|&d| d as usize).collect();
        if dims.len() < 3 {
            return Ok((String::new(), 0.0));
        }
        let seq_len = dims[1];
        let vocab_sz = dims[2];

        // CTC Greedy Decode
        let mut text = String::new();
        let mut prev_idx = 0usize;
        let mut conf_sum = 0.0f32;
        let mut conf_cnt = 0usize;

        for t in 0..seq_len {
            let row = &probs[t * vocab_sz..(t + 1) * vocab_sz];
            let mut best_i = 0usize;
            let mut best_v = f32::NEG_INFINITY;
            for (i, &v) in row.iter().enumerate() {
                if v > best_v {
                    best_v = v;
                    best_i = i;
                }
            }
            if best_i != 0 && best_i != prev_idx {
                if let Some(ch) = self.dict.get(best_i) {
                    text.push_str(ch);
                    conf_sum += best_v.clamp(0.0, 1.0);
                    conf_cnt += 1;
                }
            }
            prev_idx = best_i;
        }

        let avg_conf = if conf_cnt > 0 {
            conf_sum / conf_cnt as f32
        } else {
            0.0
        };
        Ok((text, avg_conf))
    }
}
