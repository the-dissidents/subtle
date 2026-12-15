use std::{fs, ops::Range, path::Path, time::Instant};

use anyhow::{Context, Result, anyhow, bail};
use image::RgbImage;
use log::{debug, info};
use ndarray::{Array4, Ix3, s};
use ort::{session::Session, value::TensorRef};

use crate::{
    model::ModelPaths,
    session::{SessionOptions, build_session},
};

const REC_H: usize = 48;
const BUCKET_STEP: usize = 64;

#[derive(Clone, Debug)]
pub struct TokenSpan {
    /// UTF-8 byte range in the recognized text.
    pub range: Range<usize>,
    pub score: f32,
}

#[derive(Clone, Debug, Default)]
pub struct RecognizedLine {
    pub text: String,
    pub score: f32,
    pub tokens: Vec<TokenSpan>,
}

#[derive(Clone, Copy, Debug)]
pub struct RecognizerConfig {
    pub batch_size: usize,
    pub quantize_width_buckets: bool,
    pub min_bucket_width: usize,
    pub max_bucket_width: usize,
}

impl Default for RecognizerConfig {
    fn default() -> Self {
        Self {
            batch_size: 8,
            quantize_width_buckets: true,
            min_bucket_width: 192,
            max_bucket_width: 1280,
        }
    }
}

pub struct Recognizer {
    session: Session,
    characters: Vec<String>,
    config: RecognizerConfig,
}

impl Recognizer {
    /// Loads the recognition ONNX session and dictionary from `paths`.
    ///
    /// # Errors
    ///
    /// Returns an error if the dictionary or ONNX session cannot be loaded.
    pub fn new(
        paths: &ModelPaths,
        config: RecognizerConfig,
        session: SessionOptions,
    ) -> Result<Self> {
        let characters = read_dictionary(&paths.dict)?;
        let session = build_session(&paths.rec, session)?;
        info!(
            "ocr-core: recognizer ready (dict_entries={}, batch_size={}, buckets={}..{}, quantized={})",
            characters.len(),
            config.batch_size,
            config.min_bucket_width,
            config.max_bucket_width,
            config.quantize_width_buckets
        );
        Ok(Self {
            session,
            characters,
            config,
        })
    }

    /// Recognizes a batch of line crops. Results are returned in input order.
    ///
    /// # Errors
    ///
    /// Returns an error if tensor construction or ONNX inference fails.
    pub fn recognize(&mut self, crops: &[RgbImage]) -> Result<Vec<RecognizedLine>> {
        if crops.is_empty() {
            return Ok(Vec::new());
        }

        let mut order: Vec<usize> = (0..crops.len()).collect();
        order.sort_by(|&a, &b| {
            let ra = crops[a].width() as f32 / crops[a].height().max(1) as f32;
            let rb = crops[b].width() as f32 / crops[b].height().max(1) as f32;
            ra.total_cmp(&rb)
        });

        let mut outputs = vec![RecognizedLine::default(); crops.len()];
        let batch_size = self.config.batch_size.max(1);
        let total_started = Instant::now();
        let mut batches = 0usize;

        for chunk in order.chunks(batch_size) {
            batches += 1;
            let batch_started = Instant::now();
            let max_scaled_w = chunk
                .iter()
                .map(|&idx| scaled_width(&crops[idx]))
                .max()
                .unwrap_or(0);
            if max_scaled_w == 0 {
                continue;
            }
            let bucket_w = self.bucket_width(max_scaled_w);
            let mut batch = Array4::<f32>::zeros((chunk.len(), 3, REC_H, bucket_w));

            for (bi, &crop_idx) in chunk.iter().enumerate() {
                let crop = &crops[crop_idx];
                if crop.width() == 0 || crop.height() == 0 {
                    continue;
                }
                let dst_w = scaled_width(crop).clamp(1, bucket_w);
                write_resized_bgr_norm(crop, dst_w, REC_H, &mut batch, bi);
            }

            let tensor_ref = TensorRef::from_array_view(&batch)
                .map_err(|e| anyhow!("failed to build recognition input tensor: {e}"))?;
            let ort_outputs = self
                .session
                .run(ort::inputs![tensor_ref])
                .map_err(|e| anyhow!("recognition ONNX inference failed: {e}"))?;
            let first = ort_outputs
                .values()
                .next()
                .ok_or_else(|| anyhow!("recognition model returned no output tensor"))?;
            let view = first
                .try_extract_array::<f32>()
                .map_err(|e| anyhow!("failed to extract recognition tensor: {e}"))?
                .into_dimensionality::<Ix3>()
                .map_err(|e| anyhow!("recognition output must have rank 3: {e}"))?;

            for (bi, &crop_idx) in chunk.iter().enumerate() {
                outputs[crop_idx] = decode_ctc(&view.slice(s![bi, .., ..]), &self.characters);
            }
            debug!(
                "ocr-core: rec batch {batches} crops={} width={} inference={:.2} ms",
                chunk.len(),
                bucket_w,
                batch_started.elapsed().as_secs_f64() * 1000.0
            );
        }

        let non_empty = outputs.iter().filter(|line| !line.text.is_empty()).count();
        debug!(
            "ocr-core: recognized {non_empty}/{} crops in {batches} batch(es) in {:.2} ms",
            outputs.len(),
            total_started.elapsed().as_secs_f64() * 1000.0
        );
        Ok(outputs)
    }

    fn bucket_width(&self, max_scaled_w: usize) -> usize {
        if self.config.quantize_width_buckets {
            let quantized = max_scaled_w.div_ceil(BUCKET_STEP) * BUCKET_STEP;
            quantized.clamp(self.config.min_bucket_width, self.config.max_bucket_width)
        } else {
            max_scaled_w
                .max(self.config.min_bucket_width)
                .min(self.config.max_bucket_width)
        }
    }
}

fn scaled_width(img: &RgbImage) -> usize {
    if img.width() == 0 || img.height() == 0 {
        return 0;
    }
    let ratio = img.width() as f32 / img.height() as f32;
    (REC_H as f32 * ratio).ceil() as usize
}

/// Bilinear resize + BGR `[-1, 1]` normalization directly into the batch tensor.
fn write_resized_bgr_norm(
    src: &RgbImage,
    dst_w: usize,
    dst_h: usize,
    batch: &mut Array4<f32>,
    batch_idx: usize,
) {
    const INV_HALF: f32 = 1.0 / 127.5;
    let sw = src.width() as usize;
    let sh = src.height() as usize;
    let raw = src.as_raw();
    let scale_x = sw as f32 / dst_w.max(1) as f32;
    let scale_y = sh as f32 / dst_h.max(1) as f32;

    for dy in 0..dst_h {
        let sy = ((dy as f32 + 0.5) * scale_y - 0.5).max(0.0);
        let y0 = (sy.floor() as usize).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let wy = if y0 == y1 { 0.0 } else { sy - y0 as f32 };

        for dx in 0..dst_w {
            let sx = ((dx as f32 + 0.5) * scale_x - 0.5).max(0.0);
            let x0 = (sx.floor() as usize).min(sw - 1);
            let x1 = (x0 + 1).min(sw - 1);
            let wx = if x0 == x1 { 0.0 } else { sx - x0 as f32 };

            let i00 = (y0 * sw + x0) * 3;
            let i01 = (y0 * sw + x1) * 3;
            let i10 = (y1 * sw + x0) * 3;
            let i11 = (y1 * sw + x1) * 3;

            for c in 0..3 {
                let top = f32::from(raw[i00 + c]) * (1.0 - wx) + f32::from(raw[i01 + c]) * wx;
                let bot = f32::from(raw[i10 + c]) * (1.0 - wx) + f32::from(raw[i11 + c]) * wx;
                let val = top * (1.0 - wy) + bot * wy;
                batch[[batch_idx, 2 - c, dy, dx]] = val * INV_HALF - 1.0;
            }
        }
    }
}

fn decode_ctc(logits: &ndarray::ArrayView2<'_, f32>, characters: &[String]) -> RecognizedLine {
    let mut text = String::new();
    let mut tokens = Vec::new();
    let mut conf_sum = 0.0f32;
    let mut conf_cnt = 0usize;
    let mut last_idx = usize::MAX;

    for timestep in logits.outer_iter() {
        let mut best_idx = 0usize;
        let mut best_prob = f32::NEG_INFINITY;
        for (idx, &prob) in timestep.iter().enumerate() {
            if prob > best_prob {
                best_prob = prob;
                best_idx = idx;
            }
        }
        if !best_prob.is_finite() || best_idx == 0 || best_idx == last_idx {
            last_idx = best_idx;
            continue;
        }
        if let Some(ch) = characters.get(best_idx) {
            let start = text.len();
            text.push_str(ch);
            tokens.push(TokenSpan {
                range: start..text.len(),
                score: best_prob,
            });
            conf_sum += best_prob;
            conf_cnt += 1;
        }
        last_idx = best_idx;
    }

    let score = if conf_cnt > 0 {
        conf_sum / conf_cnt as f32
    } else {
        0.0
    };
    RecognizedLine {
        text,
        score,
        tokens,
    }
}

fn read_dictionary(path: &Path) -> Result<Vec<String>> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read OCR dictionary {}", path.display()))?;
    if content.trim().is_empty() {
        bail!("OCR dictionary {} is empty", path.display());
    }
    let mut chars = Vec::with_capacity(19000);
    chars.push("blank".to_string());
    chars.extend(content.lines().map(|line| line.trim_end().to_string()));
    chars.push(" ".to_string());
    Ok(chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctc_prediction(sequence: &[(usize, f32)], classes: usize) -> ndarray::Array2<f32> {
        let mut prediction = ndarray::Array2::zeros((sequence.len(), classes));
        for (time, (label, score)) in sequence.iter().enumerate() {
            prediction[[time, *label]] = *score;
        }
        prediction
    }

    #[test]
    fn ctc_decode_preserves_text_ranges_and_scores() {
        let characters = ["blank", "a", "🇨🇳", " "].map(str::to_owned);
        let prediction = ctc_prediction(
            &[
                (0, 1.0),
                (1, 0.8),
                (1, 0.1),
                (0, 1.0),
                (1, 0.6),
                (2, 0.9),
                (2, 0.2),
                (3, 0.5),
                (0, 1.0),
            ],
            characters.len(),
        );
        let line = decode_ctc(&prediction.view(), &characters);
        assert_eq!(line.text, "aa🇨🇳 ");
        assert_eq!(
            line.tokens
                .iter()
                .map(|token| token.range.clone())
                .collect::<Vec<_>>(),
            vec![0..1, 1..2, 2..10, 10..11]
        );
        assert_eq!(
            line.tokens.iter().map(|t| t.score).collect::<Vec<_>>(),
            vec![0.8, 0.6, 0.9, 0.5]
        );
    }
}
