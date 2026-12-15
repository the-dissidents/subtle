use std::ops::Range;

use crate::ocr::{OcrLanguageInfo, postprocess};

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
pub(super) struct TokenSpan {
    pub(super) range: Range<usize>,
    pub(super) score: f32,
}

/// Strips low-confidence CTC hallucination tokens (stray `?`, digits, border strokes) from box
/// edges and interior smudges while keeping genuine high-confidence punctuation and numbers intact.
pub(super) fn clean_line_with_token_spans(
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

/// Determines whether a recognition-only line candidate requires a lightweight 2D DBNet
/// confirmation pass to reject non-subtitle background textures (nets, fences, stripes, bars).
pub(super) fn needs_dbnet_verification_for_rec_only(text: &str, rec_score: f32) -> bool {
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
