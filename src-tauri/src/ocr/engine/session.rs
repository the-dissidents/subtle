use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use log::{debug, info};

use subtle_ocr_core::{
    Detector, DetectorConfig, ModelPaths, Provider, Recognizer, RecognizerConfig, SessionOptions,
    ensure_models, missing_model_count,
};

use crate::ocr::{
    postprocess,
    preprocess::GrayBuffer,
};

use super::quality::{
    TokenSpan, clean_line_with_token_spans, is_plausible_text_box,
    needs_dbnet_verification_for_rec_only,
};
use super::types::{DetectedTextBox, OcrFrameOutput, OcrLineMetric};

pub(crate) fn resolve_model_cache_dir() -> std::path::PathBuf {
    if let Ok(exe_path) = std::env::current_exe()
        && let Some(exe_dir) = exe_path.parent()
    {
        // Support bundling inside macOS `.app/Contents/Resources/ocr-models` or portable folder
        for candidate in [
            exe_dir.join("ocr-models"),
            exe_dir.join("../Resources/ocr-models"),
        ] {
            if candidate.is_dir() {
                return candidate;
            }
        }
    }
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("com.haha.subtle")
        .join("ocr-models")
}

/// Pads a single-line crop with replicated border pixels (`clamp-to-edge`) so DBNet sees
/// sufficient vertical margin around ~48px-tall strips without introducing artificial box edges.
fn pad_crop_with_replicated_border(src: &image::RgbImage, pad: u32) -> image::RgbImage {
    let sw = src.width();
    let sh = src.height();
    if sw == 0 || sh == 0 || pad == 0 {
        return src.clone();
    }
    let dw = sw + pad * 2;
    let dh = sh + pad * 2;
    let mut dst = image::RgbImage::new(dw, dh);
    let src_raw = src.as_raw();
    let dst_raw = dst.as_mut();
    let sw_u = sw as usize;
    let sh_u = sh as usize;
    let dw_u = dw as usize;
    let pad_u = pad as usize;

    for dy in 0..(dh as usize) {
        let sy = dy.saturating_sub(pad_u).min(sh_u - 1);
        let src_row = &src_raw[(sy * sw_u * 3)..((sy + 1) * sw_u * 3)];
        let dst_row = &mut dst_raw[(dy * dw_u * 3)..((dy + 1) * dw_u * 3)];

        let left_px = &src_row[0..3];
        for x in 0..pad_u {
            dst_row[(x * 3)..(x * 3 + 3)].copy_from_slice(left_px);
        }

        dst_row[(pad_u * 3)..((pad_u + sw_u) * 3)].copy_from_slice(src_row);

        let right_px = &src_row[((sw_u - 1) * 3)..(sw_u * 3)];
        for x in (pad_u + sw_u)..dw_u {
            dst_row[(x * 3)..(x * 3 + 3)].copy_from_slice(right_px);
        }
    }
    dst
}

fn convert_spans(tokens: &[subtle_ocr_core::TokenSpan]) -> Vec<TokenSpan> {
    tokens
        .iter()
        .map(|token| TokenSpan {
            range: token.range.clone(),
            score: token.score,
        })
        .collect()
}

pub struct OcrSession {
    model_paths: ModelPaths,
    intra_threads: usize,
    full_det: Option<Detector>,
    det_only: Option<Detector>,
    recognizer: Option<Recognizer>,
    target_lang: String,
    rgb_scratch: image::RgbImage,
}

impl OcrSession {
    pub fn create<F>(requested_lang: &str, mut on_notice: F) -> Result<Self, String>
    where
        F: FnMut(String),
    {
        let cache_dir = resolve_model_cache_dir();
        let missing = missing_model_count(&cache_dir);
        info!(
            "ocr: initializing session (lang={}, cache_dir={}, missing_assets={missing})",
            requested_lang.trim(),
            cache_dir.display()
        );
        if missing > 0 {
            on_notice(format!(
                "首次运行正在自动下载自包含多语种 ONNX OCR 模型（共 {missing} 个文件，约 30 MB，缓存在本地后永久免下载）…"
            ));
        }
        let model_paths = ensure_models(&cache_dir).map_err(|e| {
            format!(
                "准备本地 ONNX OCR 模型失败（目录：{}）：{e}",
                cache_dir.display()
            )
        })?;
        let intra_threads = (num_cpus::get() / 2).clamp(2, 6);
        let provider = provider_override().unwrap_or(Provider::Auto);
        info!(
            "ocr: session ready (intra_threads={intra_threads}, provider={provider:?}, det={}, rec={}, dict={})",
            model_paths.det.display(),
            model_paths.rec.display(),
            model_paths.dict.display()
        );
        Ok(Self {
            model_paths,
            intra_threads,
            full_det: None,
            det_only: None,
            recognizer: None,
            target_lang: requested_lang.trim().to_string(),
            rgb_scratch: image::RgbImage::new(1, 1),
        })
    }

    fn session_options(&self) -> SessionOptions {
        SessionOptions {
            intra_threads: self.intra_threads,
            inter_threads: 1,
            provider: provider_override().unwrap_or(Provider::Auto),
        }
    }

    fn ensure_full_det(&mut self) -> Result<&mut Detector, String> {
        if self.full_det.is_none() {
            let started = Instant::now();
            info!("ocr: creating full-image detector (max_side=1280)");
            let detector = Detector::new(
                &self.model_paths,
                DetectorConfig::ppocr_v6(1280),
                self.session_options(),
            )
            .map_err(|e| format!("初始化 ONNX OCR 检测会话失败：{e}"))?;
            info!(
                "ocr: full-image detector ready in {:.1} ms",
                started.elapsed().as_secs_f64() * 1000.0
            );
            self.full_det = Some(detector);
        }
        Ok(self.full_det.as_mut().unwrap())
    }

    fn ensure_det_only(&mut self) -> Result<&mut Detector, String> {
        if self.det_only.is_none() {
            let started = Instant::now();
            info!("ocr: creating anchor-probing detector (max_side=960)");
            let detector = Detector::new(
                &self.model_paths,
                DetectorConfig::ppocr_v6(960),
                self.session_options(),
            )
            .map_err(|e| format!("初始化字幕范围预探测会话失败：{e}"))?;
            info!(
                "ocr: anchor-probing detector ready in {:.1} ms",
                started.elapsed().as_secs_f64() * 1000.0
            );
            self.det_only = Some(detector);
        }
        Ok(self.det_only.as_mut().unwrap())
    }

    fn ensure_recognizer(&mut self) -> Result<&mut Recognizer, String> {
        if self.recognizer.is_none() {
            let started = Instant::now();
            info!("ocr: creating line recognizer");
            let recognizer = Recognizer::new(
                &self.model_paths,
                RecognizerConfig::default(),
                self.session_options(),
            )
            .map_err(|e| format!("初始化 ONNX OCR 识别会话失败：{e}"))?;
            info!(
                "ocr: line recognizer ready in {:.1} ms",
                started.elapsed().as_secs_f64() * 1000.0
            );
            self.recognizer = Some(recognizer);
        }
        Ok(self.recognizer.as_mut().unwrap())
    }

    /// Stage 1 (`predet`): Runs lightweight DBNet text-box detection ONLY on sampled keyframes
    /// to automatically lock onto subtitle line anchor bands.
    pub fn detect_boxes_only(
        &mut self,
        img: &image::RgbImage,
        cancel_flag: &AtomicBool,
    ) -> Result<Vec<DetectedTextBox>, String> {
        if img.width() == 0 || img.height() == 0 || cancel_flag.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }
        let started = Instant::now();
        let boxes = {
            let det = self.ensure_det_only()?;
            det.detect_boxes(img)
                .map_err(|e| format!("字幕范围预探测执行失败：{e}"))?
        };
        let raw_boxes = boxes.len();

        let mut out = Vec::with_capacity(boxes.len());
        for b in boxes {
            let score = b.score;
            if score < 0.54 {
                continue;
            }
            let (min_x, min_y, max_x, max_y) = b.quad.axis_aligned_bounds();
            let w = (max_x as f32 - min_x as f32).max(0.0);
            let h = (max_y as f32 - min_y as f32).max(0.0);
            if w >= 10.0 && h >= 8.0 && w >= h * 0.52 {
                out.push(DetectedTextBox {
                    x: min_x as f32,
                    y: min_y as f32,
                    width: w,
                    height: h,
                    score,
                });
            }
        }
        debug!(
            "ocr: probe detection on {}x{} -> {}/{} boxes in {:.1} ms",
            img.width(),
            img.height(),
            out.len(),
            raw_boxes,
            started.elapsed().as_secs_f64() * 1000.0
        );
        Ok(out)
    }

    /// Stage 2 (`pipeline`): Batched single-line recognition, guarded by an on-demand DBNet
    /// textness verification pass ONLY on suspicious outputs.
    pub fn recognize_line_batch(
        &mut self,
        crops: &[image::RgbImage],
        cancel_flag: &AtomicBool,
    ) -> Result<Vec<OcrFrameOutput>, String> {
        if crops.is_empty() || cancel_flag.load(Ordering::Relaxed) {
            return Ok(vec![OcrFrameOutput::default(); crops.len()]);
        }
        let started = Instant::now();
        let target_lang = self.target_lang.clone();
        let recognized = {
            let rec = self.ensure_recognizer()?;
            rec.recognize(crops)
                .map_err(|e| format!("批量 ONNX 行识别推理失败：{e}"))?
        };

        let mut batch_out = vec![OcrFrameOutput::default(); crops.len()];
        for (idx, (crop, line)) in crops.iter().zip(recognized).enumerate() {
            if cancel_flag.load(Ordering::Relaxed) {
                continue;
            }
            if line.text.trim().is_empty() || line.score < 0.58 {
                continue;
            }
            let spans = convert_spans(&line.tokens);
            let (cleaned, refined_score) =
                clean_line_with_token_spans(&line.text, line.score, Some(&spans));
            if !is_plausible_text_box(&cleaned, refined_score, 0.85, &target_lang) {
                continue;
            }
            batch_out[idx] = OcrFrameOutput {
                text: cleaned.clone(),
                confidence: refined_score.clamp(0.01, 0.999),
                lines: vec![OcrLineMetric {
                    text: cleaned,
                    x: 0.0,
                    y: 0.0,
                    width: crop.width() as f32,
                    height: crop.height() as f32,
                    word_count: 1,
                }],
            };
        }

        let mut accepted_before_verify = 0usize;
        for out in &batch_out {
            if !out.text.is_empty() {
                accepted_before_verify += 1;
            }
        }
        let mut verified = 0usize;
        let mut rejected_by_verify = 0usize;
        for (idx, out) in batch_out.iter_mut().enumerate() {
            if out.text.is_empty() || cancel_flag.load(Ordering::Relaxed) {
                continue;
            }
            if needs_dbnet_verification_for_rec_only(&out.text, out.confidence) {
                verified += 1;
                let padded = pad_crop_with_replicated_border(&crops[idx], 16);
                let det_boxes = self.detect_boxes_only(&padded, cancel_flag)?;
                let best_det_score = det_boxes.iter().map(|b| b.score).fold(0.0f32, f32::max);
                if best_det_score < 0.58
                    || !is_plausible_text_box(
                        &out.text,
                        out.confidence,
                        best_det_score,
                        &target_lang,
                    )
                {
                    rejected_by_verify += 1;
                    *out = OcrFrameOutput::default();
                }
            }
        }

        debug!(
            "ocr: line batch crops={} recognized={} verified={} rejected_by_verify={} in {:.1} ms",
            crops.len(),
            accepted_before_verify,
            verified,
            rejected_by_verify,
            started.elapsed().as_secs_f64() * 1000.0
        );
        Ok(batch_out)
    }

    pub fn recognize_gray(
        &mut self,
        buf: &GrayBuffer,
        cancel_flag: &AtomicBool,
    ) -> Result<OcrFrameOutput, String> {
        if buf.is_empty() {
            return Ok(OcrFrameOutput::default());
        }
        if self.rgb_scratch.width() != buf.width || self.rgb_scratch.height() != buf.height {
            self.rgb_scratch = image::RgbImage::new(buf.width, buf.height);
        }
        let raw_rgb = self.rgb_scratch.as_mut();
        for (i, &g) in buf.data.iter().enumerate() {
            let base = i * 3;
            raw_rgb[base] = g;
            raw_rgb[base + 1] = g;
            raw_rgb[base + 2] = g;
        }
        let img = std::mem::replace(&mut self.rgb_scratch, image::RgbImage::new(1, 1));
        let res = self.recognize_rgb(&img, cancel_flag);
        self.rgb_scratch = img;
        res
    }

    pub fn recognize_rgb(
        &mut self,
        img: &image::RgbImage,
        cancel_flag: &AtomicBool,
    ) -> Result<OcrFrameOutput, String> {
        if img.width() == 0 || img.height() == 0 || cancel_flag.load(Ordering::Relaxed) {
            return Ok(OcrFrameOutput::default());
        }

        let started = Instant::now();
        let target_lang = self.target_lang.clone();
        let detected = {
            let det = self.ensure_full_det()?;
            det.detect_and_crop(img)
                .map_err(|e| format!("ONNX OCR 检测执行失败：{e}"))?
        };
        if detected.is_empty() || cancel_flag.load(Ordering::Relaxed) {
            debug!(
                "ocr: full-frame OCR on {}x{} detected 0 lines in {:.1} ms",
                img.width(),
                img.height(),
                started.elapsed().as_secs_f64() * 1000.0
            );
            return Ok(OcrFrameOutput::default());
        }
        let detected_count = detected.len();

        let mut boxes_meta = Vec::with_capacity(detected.len());
        let mut crops = Vec::with_capacity(detected.len());
        for line in detected {
            boxes_meta.push((line.bbox, line.score));
            crops.push(line.crop);
        }
        let recognized = {
            let rec = self.ensure_recognizer()?;
            rec.recognize(&crops)
                .map_err(|e| format!("ONNX OCR 识别执行失败：{e}"))?
        };

        struct RawBox {
            text: String,
            score: f32,
            has_letters: bool,
            min_x: f32,
            min_y: f32,
            max_x: f32,
            max_y: f32,
        }

        let mut boxes: Vec<RawBox> = Vec::with_capacity(recognized.len());
        for ((bbox, det_score), line) in boxes_meta.into_iter().zip(recognized) {
            if line.score < 0.54 || det_score < 0.55 {
                continue;
            }
            let spans = convert_spans(&line.tokens);
            let (cleaned, refined_score) =
                clean_line_with_token_spans(&line.text, line.score, Some(&spans));
            if !is_plausible_text_box(&cleaned, refined_score, det_score, &target_lang) {
                continue;
            }

            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = 0.0f32;
            let mut max_y = 0.0f32;
            for pt in &bbox.points {
                min_x = min_x.min(pt[0]);
                min_y = min_y.min(pt[1]);
                max_x = max_x.max(pt[0]);
                max_y = max_y.max(pt[1]);
            }

            let has_letters = cleaned.chars().any(postprocess::is_true_letter_or_cjk);
            boxes.push(RawBox {
                text: cleaned,
                score: refined_score,
                has_letters,
                min_x: if min_x.is_finite() { min_x } else { 0.0 },
                min_y: if min_y.is_finite() { min_y } else { 0.0 },
                max_x,
                max_y,
            });
        }

        if boxes.is_empty() {
            return Ok(OcrFrameOutput::default());
        }

        if boxes.len() >= 2 {
            let main_h = boxes
                .iter()
                .filter(|b| b.has_letters && b.score >= 0.72)
                .map(|b| (b.max_y - b.min_y).max(1.0))
                .fold(0.0f32, f32::max);
            if main_h >= 12.0 {
                boxes.retain(|b| {
                    let bh = (b.max_y - b.min_y).max(1.0);
                    if bh < main_h * 0.44 && b.score < 0.88 {
                        return false;
                    }
                    if !b.has_letters && b.score < 0.90 {
                        return false;
                    }
                    true
                });
            }
        }

        if boxes.is_empty() {
            return Ok(OcrFrameOutput::default());
        }

        boxes.sort_by(|a, b| {
            let ay = (a.min_y + a.max_y) * 0.5;
            let by = (b.min_y + b.max_y) * 0.5;
            ay.total_cmp(&by)
        });

        let mut grouped_rows: Vec<Vec<RawBox>> = Vec::new();
        for b in boxes {
            let cy = (b.min_y + b.max_y) * 0.5;
            let bh = (b.max_y - b.min_y).max(6.0);
            if let Some(last_row) = grouped_rows.last_mut() {
                let ref_b = &last_row[0];
                let ref_cy = (ref_b.min_y + ref_b.max_y) * 0.5;
                let ref_h = (ref_b.max_y - ref_b.min_y).max(6.0);
                if (cy - ref_cy).abs() <= 0.48 * bh.min(ref_h) {
                    last_row.push(b);
                    continue;
                }
            }
            grouped_rows.push(vec![b]);
        }

        let mut lines: Vec<OcrLineMetric> = Vec::with_capacity(grouped_rows.len());
        let mut weighted_conf_sum = 0.0f32;
        let mut total_weight = 0.0f32;

        for mut row in grouped_rows {
            row.sort_by(|a, b| a.min_x.total_cmp(&b.min_x));
            let min_x = row.iter().map(|r| r.min_x).fold(f32::INFINITY, f32::min);
            let min_y = row.iter().map(|r| r.min_y).fold(f32::INFINITY, f32::min);
            let max_x = row.iter().map(|r| r.max_x).fold(0.0f32, f32::max);
            let max_y = row.iter().map(|r| r.max_y).fold(0.0f32, f32::max);

            let mut row_text = String::new();
            for (idx, part) in row.iter().enumerate() {
                if idx > 0 && !row_text.is_empty() {
                    row_text.push(' ');
                }
                row_text.push_str(&part.text);
                let w = (part.text.chars().count().max(1)) as f32;
                weighted_conf_sum += part.score * w;
                total_weight += w;
            }

            let cleaned_row = postprocess::clean_ocr_text(&row_text);
            if !cleaned_row.is_empty() {
                lines.push(OcrLineMetric {
                    text: cleaned_row,
                    x: min_x,
                    y: min_y,
                    width: (max_x - min_x).max(0.0),
                    height: (max_y - min_y).max(0.0),
                    word_count: row.len(),
                });
            }
        }

        if lines.is_empty() {
            return Ok(OcrFrameOutput::default());
        }

        let full_text = lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let confidence = if total_weight > 0.0 {
            (weighted_conf_sum / total_weight).clamp(0.01, 0.999)
        } else {
            0.0
        };

        let line_count = lines.len();
        debug!(
            "ocr: full-frame OCR on {}x{} detected={} recognized_lines={} in {:.1} ms",
            img.width(),
            img.height(),
            detected_count,
            line_count,
            started.elapsed().as_secs_f64() * 1000.0
        );
        Ok(OcrFrameOutput {
            text: full_text,
            confidence,
            lines,
        })
    }
}

fn provider_override() -> Option<Provider> {
    let value = std::env::var("SUBTLE_OCR_PROVIDER").ok()?;
    if value.eq_ignore_ascii_case("cpu") {
        info!("ocr: provider override from SUBTLE_OCR_PROVIDER=cpu");
        Some(Provider::Cpu)
    } else if value.eq_ignore_ascii_case("auto") {
        info!("ocr: provider override from SUBTLE_OCR_PROVIDER=auto");
        Some(Provider::Auto)
    } else {
        None
    }
}
