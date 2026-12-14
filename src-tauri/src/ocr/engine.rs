use std::ops::Range;
#[cfg(test)]
use std::sync::atomic::AtomicBool;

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

// ================================================================================================
// Primary Hardware-Accelerated ONNX Backend
// - macOS Apple Silicon (`aarch64-apple-darwin`): CoreML (Apple Neural Engine + Metal GPU) + CPU
// - Windows (`x86_64` / `aarch64`): DirectML (DirectX 12 GPU) + CPU
// - Linux: Multi-threaded CPU
// ================================================================================================
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
mod imp {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};

    use ndarray::{Array4, Ix3, s};
    use ort::{
        session::{Session, builder::GraphOptimizationLevel},
        value::TensorRef,
    };
    use rapidocr_core::{
        OcrRuntime, RapidOcr,
        cancellation::{OcrCancellationToken, is_cancelled_error},
        config::{InferenceOptions, LimitType, PipelineConfig},
        model::{ModelCache, ModelDownloadMode, PPOCRV6_SMALL},
    };

    use super::{
        DetectedTextBox, GrayBuffer, OcrFrameOutput, OcrLineMetric, TokenSpan,
        clean_line_with_token_spans, is_plausible_text_box, postprocess,
    };

    pub(crate) fn resolve_model_cache_dir() -> PathBuf {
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

    fn read_rec_dictionary(dict_path: &Path) -> Result<Vec<String>, String> {
        let content = std::fs::read_to_string(dict_path)
            .map_err(|e| format!("读取 OCR 词表失败（{}）：{e}", dict_path.display()))?;
        if content.trim().is_empty() {
            return Err("OCR 识别词表为空".to_string());
        }
        let mut chars = Vec::with_capacity(19000);
        chars.push("blank".to_string());
        chars.extend(content.lines().map(|l| l.trim_end().to_string()));
        chars.push(" ".to_string());
        Ok(chars)
    }

    fn build_hw_ort_session(model_path: &Path, intra_threads: usize) -> Result<Session, String> {
        let runtime = OcrRuntime::new().map_err(|e| format!("初始化 ONNX Runtime 失败：{e}"))?;
        let mut providers = Vec::with_capacity(2);

        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            providers.push(
                ort::ep::CoreML::default()
                    .with_subgraphs(true)
                    .build(),
            );
        }

        #[cfg(windows)]
        {
            providers.push(ort::ep::DirectML::default().build());
        }

        providers.push(ort::ep::CPU::default().with_arena_allocator(false).build());

        let mut builder = Session::builder(runtime.environment())
            .map_err(|e| format!("创建 ONNX 会话构建器失败：{e}"))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| format!("设置 ONNX 图优化失败：{e}"))?
            .with_intra_threads(intra_threads)
            .map_err(|e| format!("设置 ONNX 线程数失败：{e}"))?
            .with_inter_threads(1)
            .map_err(|e| format!("设置 ONNX inter 线程失败：{e}"))?
            .with_parallel_execution(false)
            .map_err(|e| format!("设置 ONNX 执行模式失败：{e}"))?
            .with_memory_pattern(false)
            .map_err(|e| format!("设置 ONNX 内存模式失败：{e}"))?
            .with_execution_providers(providers)
            .map_err(|e| format!("注册硬件加速 ExecutionProvider 失败：{e}"))?;

        builder
            .commit_from_file(model_path)
            .map_err(|e| format!("加载 ONNX 模型失败（{}）：{e}", model_path.display()))
    }

    /// SubtitleOCR-style DBNet-free batched single-line recognizer (`[N, 3, 48, W_bucket]`).
    /// Runs directly on CoreML (Apple Silicon Mac) / DirectML (Windows GPU) / SIMD CPU with
    /// 64px-quantized width buckets so hardware kernels compile once and run 10x–20x faster.
    struct FastLineRecognizer {
        session: Session,
        characters: Vec<String>,
    }

    impl FastLineRecognizer {
        fn new(cache_dir: &Path, intra_threads: usize) -> Result<Self, String> {
            let rec_model = cache_dir.join("PP-OCRv6_rec_small.onnx");
            let dict_file = cache_dir.join("ppocrv6_dict.txt");
            let characters = read_rec_dictionary(&dict_file)?;
            let session = build_hw_ort_session(&rec_model, intra_threads)?;
            Ok(Self {
                session,
                characters,
            })
        }

        fn recognize_batch(
            &mut self,
            crops: &[image::RgbImage],
            target_lang: &str,
            cancel_flag: &AtomicBool,
        ) -> Result<Vec<OcrFrameOutput>, String> {
            if crops.is_empty() {
                return Ok(Vec::new());
            }
            const REC_H: usize = 48;
            const MAX_BATCH: usize = 8;

            // Sort crop indices by aspect ratio so narrow & wide lines don't over-pad each other
            let mut order: Vec<usize> = (0..crops.len()).collect();
            order.sort_by(|&a, &b| {
                let ra = (crops[a].width() as f32) / (crops[a].height().max(1) as f32);
                let rb = (crops[b].width() as f32) / (crops[b].height().max(1) as f32);
                ra.total_cmp(&rb)
            });

            let mut outputs: Vec<OcrFrameOutput> = vec![OcrFrameOutput::default(); crops.len()];

            for chunk in order.chunks(MAX_BATCH) {
                if cancel_flag.load(Ordering::Relaxed) {
                    return Ok(outputs);
                }

                let max_scaled_w = chunk
                    .iter()
                    .map(|&idx| {
                        let c = &crops[idx];
                        if c.width() == 0 || c.height() == 0 {
                            0usize
                        } else {
                            let ratio = (c.width() as f32) / (c.height() as f32);
                            ((REC_H as f32) * ratio).ceil() as usize
                        }
                    })
                    .max()
                    .unwrap_or(0);

                if max_scaled_w == 0 {
                    continue;
                }

                // Quantize width to 64px static buckets (192..1280) so CoreML & DirectML reuse cached kernels
                let bucket_w = max_scaled_w.div_ceil(64).saturating_mul(64).clamp(192, 1280);
                let mut batch_tensor = Array4::<f32>::zeros((chunk.len(), 3, REC_H, bucket_w));

                for (bi, &crop_idx) in chunk.iter().enumerate() {
                    let src = &crops[crop_idx];
                    if src.width() == 0 || src.height() == 0 {
                        continue;
                    }
                    let ratio = (src.width() as f32) / (src.height() as f32);
                    let dst_w = (((REC_H as f32) * ratio).ceil() as usize).clamp(1, bucket_w);
                    write_resized_bgr_norm(src, dst_w, REC_H, &mut batch_tensor, bi);
                }

                let tensor_ref = TensorRef::from_array_view(&batch_tensor)
                    .map_err(|e| format!("构造批量识别输入张量失败：{e}"))?;
                let ort_outs = self
                    .session
                    .run(ort::inputs![tensor_ref])
                    .map_err(|e| format!("批量 ONNX 行识别推理失败：{e}"))?;

                let first_out = ort_outs
                    .values()
                    .next()
                    .ok_or_else(|| "ONNX 识别模型未返回输出张量".to_string())?;
                let view_dyn = first_out
                    .try_extract_array::<f32>()
                    .map_err(|e| format!("提取 ONNX 识别浮点张量失败：{e}"))?;
                let logits_3d = view_dyn
                    .into_dimensionality::<Ix3>()
                    .map_err(|e| format!("ONNX 识别输出维度异常：{e}"))?;

                for (bi, &crop_idx) in chunk.iter().enumerate() {
                    let slice = logits_3d.slice(s![bi, .., ..]);
                    let (raw_text, raw_score, spans) = decode_ctc_slice(slice, &self.characters);
                    if raw_text.trim().is_empty() || raw_score < 0.58 {
                        continue;
                    }
                    let (cleaned, refined_score) =
                        clean_line_with_token_spans(&raw_text, raw_score, Some(&spans));
                    if !is_plausible_text_box(&cleaned, refined_score, 0.85, target_lang) {
                        continue;
                    }
                    let cw = crops[crop_idx].width() as f32;
                    let ch = crops[crop_idx].height() as f32;
                    outputs[crop_idx] = OcrFrameOutput {
                        text: cleaned.clone(),
                        confidence: refined_score.clamp(0.01, 0.999),
                        lines: vec![OcrLineMetric {
                            text: cleaned,
                            x: 0.0,
                            y: 0.0,
                            width: cw,
                            height: ch,
                            word_count: 1,
                        }],
                    };
                }
            }

            Ok(outputs)
        }
    }

    /// Fast bilinear resize + BGR `[-1, 1]` normalization directly into `batch[batch_idx, .., .., ..]`.
    fn write_resized_bgr_norm(
        src: &image::RgbImage,
        dst_w: usize,
        dst_h: usize,
        batch: &mut Array4<f32>,
        batch_idx: usize,
    ) {
        let sw = src.width() as usize;
        let sh = src.height() as usize;
        let raw = src.as_raw();
        let scale_x = (sw as f32) / (dst_w.max(1) as f32);
        let scale_y = (sh as f32) / (dst_h.max(1) as f32);
        const INV_HALF: f32 = 1.0 / 127.5;

        for dy in 0..dst_h {
            let sy = ((dy as f32 + 0.5) * scale_y - 0.5).max(0.0);
            let y0 = (sy.floor() as usize).min(sh - 1);
            let y1 = (y0 + 1).min(sh - 1);
            let wy = if y0 == y1 { 0.0 } else { sy - (y0 as f32) };

            for dx in 0..dst_w {
                let sx = ((dx as f32 + 0.5) * scale_x - 0.5).max(0.0);
                let x0 = (sx.floor() as usize).min(sw - 1);
                let x1 = (x0 + 1).min(sw - 1);
                let wx = if x0 == x1 { 0.0 } else { sx - (x0 as f32) };

                let i00 = (y0 * sw + x0) * 3;
                let i01 = (y0 * sw + x1) * 3;
                let i10 = (y1 * sw + x0) * 3;
                let i11 = (y1 * sw + x1) * 3;

                for c in 0..3 {
                    let top = (raw[i00 + c] as f32) * (1.0 - wx) + (raw[i01 + c] as f32) * wx;
                    let bot = (raw[i10 + c] as f32) * (1.0 - wx) + (raw[i11 + c] as f32) * wx;
                    let val = top * (1.0 - wy) + bot * wy;
                    // Recognition network expects BGR order normalized to [-1, 1]
                    batch[[batch_idx, 2 - c, dy, dx]] = val * INV_HALF - 1.0;
                }
            }
        }
    }

    fn decode_ctc_slice(
        logits: ndarray::ArrayView2<'_, f32>,
        characters: &[String],
    ) -> (String, f32, Vec<TokenSpan>) {
        let mut text = String::new();
        let mut conf_sum = 0.0f32;
        let mut conf_cnt = 0usize;
        let mut last_idx = usize::MAX;
        let mut spans = Vec::new();

        for timestep in logits.outer_iter() {
            let mut best_idx = 0usize;
            let mut best_prob = f32::NEG_INFINITY;
            for (idx, &p) in timestep.iter().enumerate() {
                if p > best_prob {
                    best_prob = p;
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
                spans.push(TokenSpan {
                    range: start..text.len(),
                    score: best_prob,
                });
                conf_sum += best_prob;
                conf_cnt += 1;
            }
            last_idx = best_idx;
        }

        let avg_score = if conf_cnt > 0 {
            conf_sum / (conf_cnt as f32)
        } else {
            0.0
        };
        (text, avg_score, spans)
    }

    /// Determines whether a recognition-only line candidate requires a lightweight ~1.5 ms 2D DBNet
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

    fn build_rapidocr_instance(
        cache: &ModelCache,
        pipeline: PipelineConfig,
        intra_threads: usize,
        det_limit: u32,
    ) -> Result<RapidOcr, String> {
        let make_cfg = |ep: rapidocr_core::config::ExecutionProvider| {
            let inference = InferenceOptions::new()
                .with_intra_threads(intra_threads)
                .with_inter_threads(1)
                .with_parallel_execution(false)
                .with_cpu_mem_arena(false)
                .with_execution_provider(ep);
            let mut cfg = cache
                .config_for(&PPOCRV6_SMALL)
                .with_pipeline(pipeline)
                .with_inference_options(inference);
            cfg.text_score = 0.54;
            cfg.min_side_len = 48;
            cfg.max_side_len = det_limit;
            cfg.min_height = 48;
            if let Some(det) = cfg.det.as_mut() {
                det.limit_type = LimitType::Max;
                det.limit_side_len = det_limit;
                det.thresh = 0.34;
                det.box_thresh = 0.56;
            }
            if let Some(rec) = cfg.rec.as_mut() {
                rec.return_tokens = true;
            }
            cfg
        };

        #[cfg(windows)]
        {
            if let Ok(gpu_ocr) = RapidOcr::from_config(make_cfg(
                rapidocr_core::config::ExecutionProvider::DirectMl,
            )) {
                return Ok(gpu_ocr);
            }
        }

        RapidOcr::from_config(make_cfg(rapidocr_core::config::ExecutionProvider::Cpu))
            .map_err(|e| format!("初始化 ONNX OCR 推理会话失败：{e}"))
    }

    pub struct OcrSession {
        cache_dir: PathBuf,
        intra_threads: usize,
        full_ocr: Option<RapidOcr>,
        det_only_ocr: Option<RapidOcr>,
        fast_line_rec: Option<FastLineRecognizer>,
        target_lang: String,
        rgb_scratch: image::RgbImage,
    }

    impl OcrSession {
        pub fn create<F>(requested_lang: &str, mut on_notice: F) -> Result<Self, String>
        where
            F: FnMut(String),
        {
            let cache_dir = resolve_model_cache_dir();
            let cache = ModelCache::new(&cache_dir);
            let pipeline = PipelineConfig::without_cls();

            let missing = cache.missing_assets_for_pipeline(&PPOCRV6_SMALL, pipeline);
            if !missing.is_empty() {
                on_notice(format!(
                    "首次运行正在自动下载自包含多语种 ONNX OCR 模型（共 {} 个文件，约 30 MB，缓存在本地后永久免下载）…",
                    missing.len()
                ));
            }

            cache
                .ensure_model_set_for_pipeline(&PPOCRV6_SMALL, pipeline, ModelDownloadMode::Missing)
                .map_err(|e| {
                    format!(
                        "准备本地 ONNX OCR 模型失败（目录：{}）：{e}",
                        cache_dir.display()
                    )
                })?;

            let intra_threads = (num_cpus::get() / 2).clamp(2, 6);

            Ok(Self {
                cache_dir,
                intra_threads,
                full_ocr: None,
                det_only_ocr: None,
                fast_line_rec: None,
                target_lang: requested_lang.trim().to_string(),
                rgb_scratch: image::RgbImage::new(1, 1),
            })
        }

        fn ensure_full_ocr(&mut self) -> Result<&mut RapidOcr, String> {
            if self.full_ocr.is_none() {
                let cache = ModelCache::new(&self.cache_dir);
                self.full_ocr = Some(build_rapidocr_instance(
                    &cache,
                    PipelineConfig::without_cls(),
                    self.intra_threads,
                    1280,
                )?);
            }
            Ok(self.full_ocr.as_mut().unwrap())
        }

        fn ensure_det_only(&mut self) -> Result<&mut RapidOcr, String> {
            if self.det_only_ocr.is_none() {
                let cache = ModelCache::new(&self.cache_dir);
                self.det_only_ocr = Some(build_rapidocr_instance(
                    &cache,
                    PipelineConfig::detection_only(),
                    self.intra_threads,
                    960,
                )?);
            }
            Ok(self.det_only_ocr.as_mut().unwrap())
        }

        fn ensure_fast_line_rec(&mut self) -> Result<&mut FastLineRecognizer, String> {
            if self.fast_line_rec.is_none() {
                self.fast_line_rec = Some(FastLineRecognizer::new(
                    &self.cache_dir,
                    self.intra_threads,
                )?);
            }
            Ok(self.fast_line_rec.as_mut().unwrap())
        }

        /// Stage 1 (`predet`): Runs lightweight DBNet text-box detection ONLY (zero recognition cost!)
        /// on sampled keyframes to automatically lock onto subtitle line anchor bands.
        pub fn detect_boxes_only(
            &mut self,
            img: &image::RgbImage,
            cancel_flag: &AtomicBool,
        ) -> Result<Vec<DetectedTextBox>, String> {
            if img.width() == 0 || img.height() == 0 || cancel_flag.load(Ordering::Relaxed) {
                return Ok(Vec::new());
            }
            let det = self.ensure_det_only()?;
            let token = OcrCancellationToken::new();
            let output = match det.run_image_cancellable(img, &token) {
                Ok(out) => out,
                Err(e) if is_cancelled_error(&e) => return Ok(Vec::new()),
                Err(e) => return Err(format!("字幕范围预探测执行失败：{e}")),
            };

            let mut boxes = Vec::with_capacity(output.lines.len());
            for line in output.lines {
                let score = line.detection_score.unwrap_or(0.8);
                if score < 0.54 {
                    continue;
                }
                let mut min_x = f32::INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_x = 0.0f32;
                let mut max_y = 0.0f32;
                for pt in &line.bbox.points {
                    min_x = min_x.min(pt[0]);
                    min_y = min_y.min(pt[1]);
                    max_x = max_x.max(pt[0]);
                    max_y = max_y.max(pt[1]);
                }
                let w = (max_x - min_x).max(0.0);
                let h = (max_y - min_y).max(0.0);
                if w >= 10.0 && h >= 8.0 && w >= h * 0.52 {
                    boxes.push(DetectedTextBox {
                        x: min_x.max(0.0),
                        y: min_y.max(0.0),
                        width: w,
                        height: h,
                        score,
                    });
                }
            }
            Ok(boxes)
        }

        /// Stage 2 (`pipeline`): High-speed batched single-line recognition on CoreML / DirectML / CPU,
        /// guarded by an on-demand 2D DBNet textness verification pass ONLY on short (`<= 3` chars) or
        /// medium-confidence (`< 0.84`) outputs so background meshes/nets never sneak through as text.
        pub fn recognize_line_batch(
            &mut self,
            crops: &[image::RgbImage],
            cancel_flag: &AtomicBool,
        ) -> Result<Vec<OcrFrameOutput>, String> {
            if crops.is_empty() || cancel_flag.load(Ordering::Relaxed) {
                return Ok(vec![OcrFrameOutput::default(); crops.len()]);
            }
            let target_lang = self.target_lang.clone();
            let mut batch_out = {
                let rec = self.ensure_fast_line_rec()?;
                rec.recognize_batch(crops, &target_lang, cancel_flag)?
            };

            for (idx, out) in batch_out.iter_mut().enumerate() {
                if out.text.is_empty() || cancel_flag.load(Ordering::Relaxed) {
                    continue;
                }
                if needs_dbnet_verification_for_rec_only(&out.text, out.confidence) {
                    let padded = pad_crop_with_replicated_border(&crops[idx], 16);
                    let det_boxes = self.detect_boxes_only(&padded, cancel_flag)?;
                    let best_det_score = det_boxes
                        .iter()
                        .map(|b| b.score)
                        .fold(0.0f32, f32::max);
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
            let ocr = self.ensure_full_ocr()?;
            let token = OcrCancellationToken::new();
            let output = match ocr.run_image_cancellable(img, &token) {
                Ok(out) => out,
                Err(e) if is_cancelled_error(&e) => return Ok(OcrFrameOutput::default()),
                Err(e) => return Err(format!("ONNX OCR 识别执行失败：{e}")),
            };

            if output.lines.is_empty() {
                return Ok(OcrFrameOutput::default());
            }

            struct RawBox {
                text: String,
                score: f32,
                has_letters: bool,
                min_x: f32,
                min_y: f32,
                max_x: f32,
                max_y: f32,
            }

            let mut boxes: Vec<RawBox> = Vec::with_capacity(output.lines.len());
            for line in output.lines {
                let det_score = line.detection_score.unwrap_or(1.0);
                if line.score < 0.54 || det_score < 0.55 {
                    continue;
                }
                let spans: Option<Vec<TokenSpan>> = line.text_alignment.as_ref().map(|a| {
                    a.tokens
                        .iter()
                        .map(|t| TokenSpan {
                            range: t.text_range.clone(),
                            score: t.score,
                        })
                        .collect()
                });
                let (cleaned, refined_score) =
                    clean_line_with_token_spans(&line.text, line.score, spans.as_deref());
                if !is_plausible_text_box(&cleaned, refined_score, det_score, &target_lang) {
                    continue;
                }

                let mut min_x = f32::INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_x = 0.0f32;
                let mut max_y = 0.0f32;
                for pt in &line.bbox.points {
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
}

// ================================================================================================
// Native macOS Vision.framework Fallback for Intel Mac (`x86_64-apple-darwin`)
// Ensures `cargo tauri build --target universal-apple-darwin` in `build-macos.sh` builds cleanly!
// ================================================================================================
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
mod imp {
    use std::ffi::{CStr, CString, c_char};
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{
        DetectedTextBox, GrayBuffer, OcrFrameOutput, OcrLineMetric, is_plausible_text_box,
        postprocess,
    };

    #[repr(C)]
    struct SubtleVisionBox {
        text: *mut c_char,
        confidence: f32,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    }

    #[repr(C)]
    struct SubtleVisionResult {
        boxes: *mut SubtleVisionBox,
        count: usize,
    }

    unsafe extern "C" {
        fn subtle_macos_vision_ocr(
            rgb: *const u8,
            width: u32,
            height: u32,
            lang_hint: *const c_char,
            fast_detect_only: i32,
        ) -> SubtleVisionResult;
        fn subtle_macos_vision_free(res: SubtleVisionResult);
    }

    pub struct OcrSession {
        target_lang: String,
        lang_cstr: CString,
        rgb_scratch: image::RgbImage,
    }

    impl OcrSession {
        pub fn create<F>(requested_lang: &str, _on_notice: F) -> Result<Self, String>
        where
            F: FnMut(String),
        {
            let trimmed = requested_lang.trim();
            let lang_cstr =
                CString::new(trimmed).unwrap_or_else(|_| CString::new("auto").unwrap());
            Ok(Self {
                target_lang: trimmed.to_string(),
                lang_cstr,
                rgb_scratch: image::RgbImage::new(1, 1),
            })
        }

        pub fn detect_boxes_only(
            &mut self,
            img: &image::RgbImage,
            cancel_flag: &AtomicBool,
        ) -> Result<Vec<DetectedTextBox>, String> {
            if img.width() == 0 || img.height() == 0 || cancel_flag.load(Ordering::Relaxed) {
                return Ok(Vec::new());
            }
            let res = unsafe {
                subtle_macos_vision_ocr(
                    img.as_raw().as_ptr(),
                    img.width(),
                    img.height(),
                    self.lang_cstr.as_ptr(),
                    1,
                )
            };
            let mut out = Vec::new();
            unsafe {
                if !res.boxes.is_null() && res.count > 0 {
                    let slice = std::slice::from_raw_parts(res.boxes, res.count);
                    for b in slice {
                        if b.width >= 10.0 && b.height >= 8.0 && b.width >= b.height * 0.52 {
                            out.push(DetectedTextBox {
                                x: b.x.max(0.0),
                                y: b.y.max(0.0),
                                width: b.width,
                                height: b.height,
                                score: b.confidence.max(0.6),
                            });
                        }
                    }
                }
                subtle_macos_vision_free(res);
            }
            Ok(out)
        }

        pub fn recognize_line_batch(
            &mut self,
            crops: &[image::RgbImage],
            cancel_flag: &AtomicBool,
        ) -> Result<Vec<OcrFrameOutput>, String> {
            let mut results = Vec::with_capacity(crops.len());
            for crop in crops {
                if cancel_flag.load(Ordering::Relaxed) {
                    results.push(OcrFrameOutput::default());
                } else {
                    results.push(self.recognize_rgb(crop, cancel_flag)?);
                }
            }
            Ok(results)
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
            let res = unsafe {
                subtle_macos_vision_ocr(
                    img.as_raw().as_ptr(),
                    img.width(),
                    img.height(),
                    self.lang_cstr.as_ptr(),
                    0,
                )
            };
            let mut lines = Vec::new();
            let mut conf_sum = 0.0f32;
            let mut weight_sum = 0.0f32;

            unsafe {
                if !res.boxes.is_null() && res.count > 0 {
                    let slice = std::slice::from_raw_parts(res.boxes, res.count);
                    for b in slice {
                        if b.text.is_null() {
                            continue;
                        }
                        let raw_str = CStr::from_ptr(b.text).to_string_lossy();
                        let cleaned = postprocess::clean_ocr_text(&raw_str);
                        let score = b.confidence.clamp(0.0, 1.0);
                        if !is_plausible_text_box(&cleaned, score, 0.85, &self.target_lang) {
                            continue;
                        }
                        let w = (cleaned.chars().count().max(1)) as f32;
                        conf_sum += score * w;
                        weight_sum += w;
                        lines.push(OcrLineMetric {
                            text: cleaned,
                            x: b.x.max(0.0),
                            y: b.y.max(0.0),
                            width: b.width.max(0.0),
                            height: b.height.max(0.0),
                            word_count: 1,
                        });
                    }
                }
                subtle_macos_vision_free(res);
            }

            if lines.is_empty() {
                return Ok(OcrFrameOutput::default());
            }
            lines.sort_by(|a, b| a.y.total_cmp(&b.y));
            let text = lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let confidence = if weight_sum > 0.0 {
                (conf_sum / weight_sum).clamp(0.01, 0.999)
            } else {
                0.0
            };
            Ok(OcrFrameOutput {
                text,
                confidence,
                lines,
            })
        }
    }
}

pub use imp::OcrSession;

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

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    #[test]
    fn session_handles_blank_and_batched_line_crops_when_cache_present() {
        let cache_dir = imp::resolve_model_cache_dir();
        if !cache_dir.join("PP-OCRv6_rec_small.onnx").exists() {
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
