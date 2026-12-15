use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use subtle_ocr_core::{
    Detector, DetectorConfig, ModelPaths, Provider, Recognizer, RecognizerConfig, SessionOptions,
    ensure_models, missing_model_count,
};

use super::{OcrLanguageInfo, postprocess, preprocess::GrayBuffer};

#[derive(Clone, Debug)]
pub struct OcrLineMetric {
    pub text: String,
    pub x: f32,
    pub y: f32,
    #[allow(dead_code)]
    pub width: f32,
    pub height: f32,
    #[allow(dead_code)]
    pub word_count: usize,
}

#[derive(Copy, Clone, Debug)]
pub struct DetectedTextBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[allow(dead_code)]
    pub score: f32,
}

#[derive(Clone, Debug, Default)]
pub struct OcrFrameOutput {
    pub text: String,
    pub confidence: f32,
    pub lines: Vec<OcrLineMetric>,
}

/// Self-contained multilingual presets (50+ languages, zero OS language pack dependency).
pub const PRESET_LANGUAGES: &[(&str, &str)] = &[
    ("auto", "自动 / 多语种通用 (PP-OCRv6 50+ Languages)"),
    ("multi", "多语言混合 (中日韩 + 英法德意西)"),
    ("zh-Hans", "简体中文 (Simplified Chinese)"),
    ("zh-Hant", "繁體中文 (Traditional Chinese)"),
    ("ja", "日本語 (Japanese)"),
    ("en", "English"),
    ("fr", "Français (French)"),
    ("de", "Deutsch (German)"),
    ("it", "Italiano (Italian)"),
    ("es", "Español (Spanish)"),
];

pub fn query_available_languages() -> Result<Vec<OcrLanguageInfo>, String> {
    Ok(PRESET_LANGUAGES
        .iter()
        .map(|&(tag, name)| OcrLanguageInfo {
            tag: tag.to_string(),
            display_name: name.to_string(),
            installed: true,
        })
        .collect())
}

#[inline]
fn is_latin_only_target(lang: &str) -> bool {
    let l = lang.trim().to_ascii_lowercase();
    matches!(l.as_str(), "en" | "fr" | "de" | "it" | "es")
}

#[inline]
fn is_cjk_target(lang: &str) -> bool {
    let l = lang.trim().to_ascii_lowercase();
    matches!(l.as_str(), "zh-hans" | "zh-hant" | "ja")
}

#[inline]
fn is_suspect_noise_token(token_str: &str) -> bool {
    let trimmed = token_str.trim();
    !trimmed.is_empty()
        && trimmed.chars().all(|c| {
            c.is_ascii_digit()
                || matches!(
                    c,
                    '?' | '？'
                        | '|'
                        | '｜'
                        | '¦'
                        | '丨'
                        | '/'
                        | '／'
                        | '\\'
                        | '＼'
                        | '_'
                        | '＿'
                        | '~'
                        | '～'
                        | '^'
                        | '`'
                        | '*'
                        | '-'
                        | '－'
                        | '—'
                        | '–'
                        | '―'
                        | 'ー'
                        | '─'
                        | '━'
                        | '+'
                        | '='
                        | '＝'
                        | '<'
                        | '>'
                        | '.'
                        | ':'
                        | ';'
                )
        })
}

#[derive(Clone, Debug)]
struct TokenSpan {
    range: Range<usize>,
    score: f32,
}

/// Strips low-confidence CTC hallucination tokens (stray `?`, digits, border strokes) from box
/// edges and interior smudges while keeping genuine high-confidence punctuation and numbers intact.
fn clean_line_with_token_spans(
    raw_text: &str,
    line_score: f32,
    tokens: Option<&[TokenSpan]>,
) -> (String, f32) {
    let Some(toks) = tokens.filter(|t| !t.is_empty()) else {
        return (postprocess::clean_ocr_text(raw_text), line_score);
    };

    if toks.iter().any(|t| raw_text.get(t.range.clone()).is_none()) {
        return (postprocess::clean_ocr_text(raw_text), line_score);
    }

    let mut start_idx = 0usize;
    let mut end_idx = toks.len();

    while start_idx < end_idx {
        let tok = &toks[start_idx];
        let s = &raw_text[tok.range.clone()];
        if s.trim().is_empty() || (is_suspect_noise_token(s) && tok.score < 0.75) {
            start_idx += 1;
        } else {
            break;
        }
    }

    while end_idx > start_idx {
        let tok = &toks[end_idx - 1];
        let s = &raw_text[tok.range.clone()];
        if s.trim().is_empty() || (is_suspect_noise_token(s) && tok.score < 0.75) {
            end_idx -= 1;
        } else {
            break;
        }
    }

    if start_idx >= end_idx {
        return (String::new(), 0.0);
    }

    let mut kept_text = String::with_capacity(raw_text.len());
    let mut score_sum = 0.0f32;
    let mut score_cnt = 0usize;

    for tok in &toks[start_idx..end_idx] {
        let s = &raw_text[tok.range.clone()];
        let trimmed = s.trim();
        if !trimmed.is_empty()
            && trimmed
                .chars()
                .all(|c| matches!(c, '?' | '？' | '|' | '¦' | '~' | '^' | '`'))
            && tok.score < 0.56
        {
            continue;
        }
        kept_text.push_str(s);
        if !trimmed.is_empty() {
            score_sum += tok.score;
            score_cnt += 1;
        }
    }

    let cleaned = postprocess::clean_ocr_text(&kept_text);
    let refined_score = if score_cnt > 0 {
        score_sum / (score_cnt as f32)
    } else {
        0.0
    };
    (cleaned, refined_score)
}

/// Evaluates whether a single detected OCR box is plausible subtitle text rather than
/// video background texture hallucinated as digits, question marks, or stray symbols.
pub(crate) fn is_plausible_text_box(
    text: &str,
    rec_score: f32,
    det_score: f32,
    target_lang: &str,
) -> bool {
    if text.is_empty() || rec_score < 0.56 || det_score < 0.55 {
        return false;
    }

    let mut total_non_space = 0usize;
    let mut letters_or_cjk = 0usize;
    let mut digits = 0usize;
    let mut cjk_chars = 0usize;
    let mut latin_chars = 0usize;
    let mut question_or_noise = 0usize;

    for ch in text.chars() {
        if ch.is_whitespace() {
            continue;
        }
        total_non_space += 1;
        if postprocess::is_true_letter_or_cjk(ch) {
            letters_or_cjk += 1;
            if postprocess::is_cjk_or_fullwidth(ch) {
                cjk_chars += 1;
            } else {
                latin_chars += 1;
            }
        } else if ch.is_ascii_digit() || ch.is_numeric() {
            digits += 1;
        } else if matches!(
            ch,
            '?' | '？'
                | '|'
                | '¦'
                | '/'
                | '\\'
                | '~'
                | '^'
                | '`'
                | '*'
                | '#'
                | '@'
                | '%'
                | '&'
                | '_'
                | '+'
                | '='
                | '<'
                | '>'
        ) {
            question_or_noise += 1;
        }
    }

    if total_non_space == 0 {
        return false;
    }

    if letters_or_cjk == 0 {
        if digits == 0 {
            return false;
        }
        if question_or_noise > 0 {
            return rec_score >= 0.93 && det_score >= 0.82 && digits >= 2;
        }
        if digits <= 2 {
            return rec_score >= 0.91 && det_score >= 0.80;
        }
        return rec_score >= 0.84 && det_score >= 0.72;
    }

    if question_or_noise * 2 >= total_non_space && rec_score < 0.90 {
        return false;
    }
    if total_non_space <= 3 && question_or_noise >= 1 && (rec_score < 0.85 || det_score < 0.72) {
        return false;
    }

    if total_non_space == 1 && latin_chars == 1 && text.is_ascii() {
        return rec_score >= 0.86 && det_score >= 0.75;
    }

    if is_latin_only_target(target_lang) && cjk_chars > 0 && latin_chars == 0 && rec_score < 0.88 {
        return false;
    }
    if is_cjk_target(target_lang)
        && cjk_chars == 0
        && total_non_space <= 2
        && text.is_ascii()
        && rec_score < 0.86
    {
        return false;
    }

    postprocess::is_meaningful_subtitle(text, rec_score, 0.56)
}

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

/// Determines whether a recognition-only line candidate requires a lightweight 2D DBNet
/// confirmation pass to reject non-subtitle background textures (nets, fences, stripes, bars).
fn needs_dbnet_verification_for_rec_only(text: &str, rec_score: f32) -> bool {
    if rec_score < 0.84 {
        return true;
    }
    let mut core_cnt = 0usize;
    let mut mesh_or_digit_cnt = 0usize;
    for ch in text.chars() {
        if postprocess::is_core_script_char(ch) {
            core_cnt += 1;
            if ch.is_ascii_digit() || postprocess::is_geometric_mesh_lookalike(ch) {
                mesh_or_digit_cnt += 1;
            }
        }
    }
    core_cnt <= 3 || (mesh_or_digit_cnt * 2 >= core_cnt.max(1) && rec_score < 0.92)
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
            provider: Provider::Auto,
        }
    }

    fn ensure_full_det(&mut self) -> Result<&mut Detector, String> {
        if self.full_det.is_none() {
            let detector = Detector::new(
                &self.model_paths,
                DetectorConfig::ppocr_v6(1280),
                self.session_options(),
            )
            .map_err(|e| format!("初始化 ONNX OCR 检测会话失败：{e}"))?;
            self.full_det = Some(detector);
        }
        Ok(self.full_det.as_mut().unwrap())
    }

    fn ensure_det_only(&mut self) -> Result<&mut Detector, String> {
        if self.det_only.is_none() {
            let detector = Detector::new(
                &self.model_paths,
                DetectorConfig::ppocr_v6(960),
                self.session_options(),
            )
            .map_err(|e| format!("初始化字幕范围预探测会话失败：{e}"))?;
            self.det_only = Some(detector);
        }
        Ok(self.det_only.as_mut().unwrap())
    }

    fn ensure_recognizer(&mut self) -> Result<&mut Recognizer, String> {
        if self.recognizer.is_none() {
            let recognizer = Recognizer::new(
                &self.model_paths,
                RecognizerConfig::default(),
                self.session_options(),
            )
            .map_err(|e| format!("初始化 ONNX OCR 识别会话失败：{e}"))?;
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
        let boxes = {
            let det = self.ensure_det_only()?;
            det.detect_boxes(img)
                .map_err(|e| format!("字幕范围预探测执行失败：{e}"))?
        };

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

        for (idx, out) in batch_out.iter_mut().enumerate() {
            if out.text.is_empty() || cancel_flag.load(Ordering::Relaxed) {
                continue;
            }
            if needs_dbnet_verification_for_rec_only(&out.text, out.confidence) {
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
                    *out = OcrFrameOutput::default();
                }
            }
        }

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

        let target_lang = self.target_lang.clone();
        let detected = {
            let det = self.ensure_full_det()?;
            det.detect_and_crop(img)
                .map_err(|e| format!("ONNX OCR 检测执行失败：{e}"))?
        };
        if detected.is_empty() || cancel_flag.load(Ordering::Relaxed) {
            return Ok(OcrFrameOutput::default());
        }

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

        Ok(OcrFrameOutput {
            text: full_text,
            confidence,
            lines,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_all_presets_as_self_contained_without_os_language_packs() {
        let langs = query_available_languages().expect("query_available_languages failed");
        assert!(langs.len() >= 9);
        assert!(langs.iter().all(|l| l.installed));
    }

    #[test]
    fn rejects_digit_and_question_mark_gibberish_while_keeping_valid_dialogue() {
        assert!(!is_plausible_text_box("?", 0.85, 0.80, "auto"));
        assert!(!is_plausible_text_box("1?", 0.78, 0.75, "auto"));
        assert!(!is_plausible_text_box("?7", 0.82, 0.79, "zh-Hans"));
        assert!(!is_plausible_text_box("12", 0.74, 0.70, "zh-Hans"));
        assert!(!is_plausible_text_box("I", 0.68, 0.70, "en"));
        assert!(!is_plausible_text_box("一", 0.95, 0.90, "zh-Hans"));
        assert!(!is_plausible_text_box("一一", 0.94, 0.90, "auto"));
        assert!(!is_plausible_text_box("ー", 0.94, 0.90, "ja"));
        assert!(!is_plausible_text_box("十", 0.92, 0.88, "zh-Hans"));
        assert!(!is_plausible_text_box("川", 0.92, 0.88, "zh-Hans"));
        assert!(!is_plausible_text_box("llll", 0.91, 0.88, "en"));

        assert!(is_plausible_text_box("真的吗？", 0.88, 0.82, "zh-Hans"));
        assert!(is_plausible_text_box("Wait 5 minutes?", 0.90, 0.85, "en"));
        assert!(is_plausible_text_box("第1集", 0.91, 0.84, "zh-Hans"));
    }

    #[test]
    fn session_handles_blank_and_batched_line_crops_when_cache_present() {
        let cache_dir = resolve_model_cache_dir();
        if missing_model_count(&cache_dir) != 0 {
            return;
        }
        let cancel = AtomicBool::new(false);
        let mut session = OcrSession::create("multi", |_| {}).expect("OcrSession init failed");
        let blank1 = image::RgbImage::from_pixel(240, 48, image::Rgb([0, 0, 0]));
        let blank2 = image::RgbImage::from_pixel(360, 48, image::Rgb([16, 16, 16]));
        // Synthetic horizontal bars / criss-cross basketball net cords without text
        let mut net_crop = image::RgbImage::from_pixel(280, 52, image::Rgb([28, 30, 34]));
        for y in 0..52u32 {
            for x in 40..240u32 {
                if (x + y) % 14 <= 1 || (x + 52 - y) % 14 <= 1 || y == 25 || y == 26 {
                    net_crop.put_pixel(x, y, image::Rgb([232, 235, 238]));
                }
            }
        }
        let batch_out = session
            .recognize_line_batch(&[blank1, blank2, net_crop], &cancel)
            .expect("recognize_line_batch failed");
        assert_eq!(batch_out.len(), 3);
        assert!(
            batch_out.iter().all(|o| o.text.is_empty()),
            "expected blanks and net cord pattern to produce empty text, got {batch_out:?}"
        );
    }
}
