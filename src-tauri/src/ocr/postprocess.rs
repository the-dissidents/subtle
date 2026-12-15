use std::{collections::HashSet, fmt::Write as _};

use super::engine::OcrLineMetric;

#[derive(Clone, Debug)]
pub struct RawOcrCue {
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub confidence: f32,
    pub lines: Vec<OcrLineMetric>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FinalSrtCue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[inline]
pub fn is_cjk_or_fullwidth(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2E80..=0x2FFF
        | 0x3000..=0x303F
        | 0x3040..=0x309F
        | 0x30A0..=0x30FF
        | 0x3100..=0x312F
        | 0x31F0..=0x31FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xAC00..=0xD7AF
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF01..=0xFF60
        | 0x20000..=0x2FA1F
    )
}

#[inline]
fn is_cjk_punct(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x303F
        | 0xFE30..=0xFE4F
        | 0xFF01..=0xFF0F
        | 0xFF1A..=0xFF20
        | 0xFF3B..=0xFF40
        | 0xFF5B..=0xFF65
    )
}

#[inline]
pub fn is_true_letter_or_cjk(ch: char) -> bool {
    ch.is_alphabetic() || (is_cjk_or_fullwidth(ch) && !is_cjk_punct(ch) && !ch.is_whitespace())
}

#[inline]
pub fn is_core_script_char(ch: char) -> bool {
    ch.is_alphanumeric() || (is_cjk_or_fullwidth(ch) && !is_cjk_punct(ch) && !ch.is_whitespace())
}

/// Characters that visually consist of a single horizontal, vertical, or diagonal bar/dash stroke
/// (frequently hallucinated by CTC recognizers on basketball net cords, court lines, or borders).
#[inline]
pub fn is_pure_dash_or_bar_char(ch: char) -> bool {
    matches!(
        ch,
        '-' | '－'
            | '—'
            | '―'
            | '–'
            | '−'
            | '‒'
            | '_'
            | '＿'
            | '='
            | '＝'
            | '~'
            | '～'
            | '￣'
            | '¯'
            | '─'
            | '━'
            | '│'
            | '┃'
            | '一'
            | 'ー'
            | 'ㅡ'
            | '丨'
            | '|'
            | '｜'
            | '¦'
            | '/'
            | '／'
            | '\\'
            | '＼'
            | '丿'
            | '乀'
            | '乁'
    )
}

/// Simple multi-stroke geometric characters commonly hallucinated from crossed mesh cords,
/// parallel bars, or chain-link fences (e.g. basketball nets -> "一", "二", "三", "十", "川", "乂").
#[inline]
pub fn is_geometric_mesh_lookalike(ch: char) -> bool {
    is_pure_dash_or_bar_char(ch)
        || matches!(
            ch,
            '二' | '三'
                | '亖'
                | '十'
                | '廾'
                | '艹'
                | '川'
                | '彡'
                | '彳'
                | '乂'
                | 'メ'
                | '+'
                | '＋'
                | '×'
                | '#'
                | '＃'
                | '*'
                | '＊'
        )
}

/// Characters frequently repeated in periodic fence/net/grille texture hallucinations
/// (deliberately excludes normal conversational reduplications like "哈哈", "妈妈", "谢谢").
#[inline]
fn is_repetitive_fence_char(ch: char) -> bool {
    matches!(
        ch,
        'I' | 'l'
            | '1'
            | 'i'
            | '!'
            | 'V'
            | 'v'
            | 'W'
            | 'w'
            | 'X'
            | 'x'
            | 'T'
            | 'Y'
            | '人'
            | '入'
            | '八'
            | '口'
            | '日'
            | '目'
            | '田'
            | '工'
            | '干'
            | '王'
            | '丰'
    )
}

/// Returns `true` when an entire line contains only horizontal/vertical bar strokes and punctuation
/// without any real lexical characters (e.g. `"一"`, `"一一"`, `"ー"`, `"---"`, `"——"`, `"-一-"`).
#[inline]
pub fn is_pure_bar_or_dash_line(line: &str) -> bool {
    let mut has_any = false;
    for ch in line.chars() {
        if ch.is_whitespace() {
            continue;
        }
        has_any = true;
        let is_bar_or_minor_punct = is_pure_dash_or_bar_char(ch)
            || matches!(
                ch,
                '.' | '·'
                    | '•'
                    | ','
                    | '，'
                    | '。'
                    | '、'
                    | ':'
                    | '：'
                    | ';'
                    | '；'
                    | '\''
                    | '"'
                    | '`'
            );
        if !is_bar_or_minor_punct {
            return false;
        }
    }
    has_any
}

/// Cleans raw OCR output:
/// - Strips control/zero-width characters
/// - Removes artificial spaces between adjacent CJK characters while keeping Latin word spacing
/// - Collapses duplicate spaces and trims stray edge artifacts
pub fn clean_ocr_text(raw: &str) -> String {
    let mut cleaned_lines = Vec::new();

    for raw_line in raw.lines() {
        let chars: Vec<char> = raw_line
            .chars()
            .filter(|&c| {
                !c.is_control()
                    && !matches!(
                        c,
                        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{FFFD}'
                    )
            })
            .collect();

        let mut buf = String::with_capacity(raw_line.len());
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if c.is_whitespace() {
                let prev_non_space = buf.chars().next_back();
                let mut j = i + 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                let next_non_space = chars.get(j).copied();

                if let (Some(p), Some(n)) = (prev_non_space, next_non_space) {
                    let drop_space = (is_cjk_or_fullwidth(p) && is_cjk_or_fullwidth(n))
                        || matches!(
                            p,
                            '，' | '。'
                                | '！'
                                | '？'
                                | '、'
                                | '：'
                                | '；'
                                | '“'
                                | '‘'
                                | '「'
                                | '『'
                                | '（'
                                | '《'
                                | '【'
                        )
                        || matches!(
                            n,
                            '，' | '。'
                                | '！'
                                | '？'
                                | '、'
                                | '：'
                                | '；'
                                | '”'
                                | '’'
                                | '」'
                                | '』'
                                | '）'
                                | '》'
                                | '】'
                        );
                    if !drop_space {
                        buf.push(' ');
                    }
                }
                i = j;
            } else {
                buf.push(c);
                i += 1;
            }
        }

        let trimmed = buf
            .trim()
            .trim_matches(|c: char| matches!(c, '|' | '_' | '¦'));
        let trimmed = trimmed.trim();
        if !trimmed.is_empty() && !is_pure_bar_or_dash_line(trimmed) {
            cleaned_lines.push(trimmed.to_string());
        }
    }

    cleaned_lines.join("\n")
}

/// Evaluates whether an OCR text result represents meaningful subtitle text rather than
/// compression noise, stray border lines, isolated digits, or question-mark gibberish.
pub fn is_meaningful_subtitle(text: &str, confidence: f32, min_conf: f32) -> bool {
    if confidence < min_conf {
        return false;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }

    let mut total_non_space = 0usize;
    let mut letters_or_cjk = 0usize;
    let mut digits = 0usize;
    let mut question_or_noise = 0usize;
    let mut ascii_symbols = 0usize;

    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            continue;
        }
        total_non_space += 1;
        if is_true_letter_or_cjk(ch) {
            letters_or_cjk += 1;
        } else if ch.is_ascii_digit() || ch.is_numeric() {
            digits += 1;
        } else {
            if ch.is_ascii_punctuation() {
                ascii_symbols += 1;
            }
            if matches!(
                ch,
                '?' | '？' | '|' | '¦' | '/' | '\\' | '~' | '^' | '`' | '*' | '_' | '#' | '%'
            ) {
                question_or_noise += 1;
            }
        }
    }

    let readable = letters_or_cjk + digits;
    if readable == 0 || total_non_space == 0 {
        return false;
    }

    // Pure digits / digits + punctuation (no real letters or CJK characters):
    // reject low/medium-confidence numeric/question-mark hallucinations ("1", "7?", "?2", "11")
    if letters_or_cjk == 0 {
        if question_or_noise > 0 {
            return confidence >= 0.92 && digits >= 2;
        }
        if digits <= 2 {
            return confidence >= 0.90;
        }
        return confidence >= 0.82;
    }

    if total_non_space == 1 {
        let only = trimmed.chars().find(|c| !c.is_whitespace()).unwrap();
        if only.is_ascii() && confidence < 0.85 {
            return false;
        }
    }

    // Short 2-3 char strings polluted with question marks or noise symbols ("a?", "?x", "1a?")
    if total_non_space <= 3 && question_or_noise >= 1 && confidence < 0.84 {
        return false;
    }

    if question_or_noise * 2 >= total_non_space && confidence < 0.88 {
        return false;
    }

    if total_non_space >= 3 && ascii_symbols * 2 > total_non_space && letters_or_cjk <= 1 {
        return false;
    }

    // Reject geometric mesh / net / horizontal-bar texture hallucinations
    // (e.g. basketball net cords decoded as "一", "一一", "ー", "二", "三", "十", "川", "乂", "III", "人人人")
    let core: Vec<char> = trimmed
        .chars()
        .filter(|&c| is_core_script_char(c))
        .collect();
    if core.is_empty() {
        return false;
    }

    if core.iter().all(|&c| is_pure_dash_or_bar_char(c)) {
        return false;
    }

    if core.iter().all(|&c| is_geometric_mesh_lookalike(c)) {
        let mut distinct: Vec<char> = Vec::with_capacity(core.len());
        for &c in &core {
            if !distinct.contains(&c) {
                distinct.push(c);
            }
        }
        // Reject 1-2 distinct geometric mesh characters ("二", "三", "十", "川", "十十", "一十", "乂");
        // still permits explicit 3+ numeral sequences like "一、二、三" at high confidence.
        if distinct.len() <= 2 || confidence < 0.90 {
            return false;
        }
    }

    if core.iter().all(|&c| is_repetitive_fence_char(c)) {
        if core.len() == 1 {
            // Single isolated "I", "l", "V", "X", "人", "八", "口", "工" without surrounding words
            if confidence < 0.93 {
                return false;
            }
        } else {
            // Periodic fence/net runs like "III", "llll", "VVV", "XXX", "人人人", "八八", "口口"
            let mut max_freq = 0usize;
            for &target in &core {
                let target_low = target.to_ascii_lowercase();
                let freq = core
                    .iter()
                    .filter(|&&c| c.to_ascii_lowercase() == target_low)
                    .count();
                max_freq = max_freq.max(freq);
            }
            if max_freq * 4 >= core.len() * 3 {
                return false;
            }
        }
    }

    true
}

/// Extracts punctuation-free, whitespace-free, case-folded core script characters for
/// robust same-subtitle deduplication (so comma/period/quote flicker never splits a cue).
pub fn canonical_chars(text: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        if !is_core_script_char(ch) {
            continue;
        }
        for lower in ch.to_lowercase() {
            out.push(lower);
        }
    }
    out
}

/// Checks whether `short_seq` is an ordered subsequence covering at least `min_ratio` of `short_seq`
/// inside `long_seq` (handles fade-in/fade-out or momentary partial character occlusion).
fn subsequence_coverage(short_seq: &[char], long_seq: &[char]) -> f64 {
    if short_seq.is_empty() || long_seq.is_empty() {
        return 0.0;
    }
    let mut matched = 0usize;
    let mut l_idx = 0usize;
    for &sc in short_seq {
        if let Some(pos) = long_seq[l_idx..].iter().position(|&lc| lc == sc) {
            matched += 1;
            l_idx += pos + 1;
        }
    }
    (matched as f64) / (short_seq.len() as f64)
}

/// Multi-criteria decision on whether two consecutive subtitle segments (`a` followed by `b`
/// after `gap` seconds) are actually the SAME subtitle cue that should be unified into one:
/// 1. Exact canonical match (ignoring punctuation/space jitter) across gaps up to `1.25s`.
/// 2. Short subtitle (`3..=5` chars) with at most 1-char OCR jitter across gaps up to `0.70s`.
/// 3. Normalized Levenshtein similarity on canonical chars, with relaxed tolerance on back-to-back
///    zero-gap slices (`gap <= 0.18s`) caused by moving backgrounds.
/// 4. Fade-in / fade-out / partial-occlusion absorption when a brief fragment (`<= 0.65s`) is a
///    high-coverage subsequence (`>= 85%`) of the adjacent main cue.
pub fn are_same_subtitle_cue(
    text_a: &str,
    dur_a: f64,
    text_b: &str,
    dur_b: f64,
    gap: f64,
    similarity_threshold: f64,
) -> bool {
    if gap > 0.50 || gap < -0.5 {
        return false;
    }
    if text_a == text_b && gap <= 0.42 {
        return true;
    }

    let ca = canonical_chars(text_a);
    let cb = canonical_chars(text_b);
    if ca.is_empty() || cb.is_empty() {
        return false;
    }

    // 1. Exact canonical match (identical words/characters, only punctuation or spacing differed):
    // safe to unify across a brief 1-step occlusion/flash up to `0.42s`, without gluing distinct
    // repeated short lines ("是吗" ... 1s pause ... "是吗") into an artificially long subtitle!
    if ca == cb && gap <= 0.42 {
        return true;
    }

    // Across a genuine visible blank silence (`gap > 0.22s`), do NOT fuzzy-merge non-identical lines.
    if gap > 0.22 {
        return false;
    }

    let len_a = ca.len();
    let len_b = cb.len();
    let max_len = len_a.max(len_b);
    let min_len = len_a.min(len_b);

    // 2. Contiguous short subtitle (`gap <= 0.28s`) 1-char OCR jitter tolerance
    if (3..=5).contains(&max_len) && min_len >= 2 {
        let dist =
            rapidfuzz::distance::levenshtein::distance(ca.iter().copied(), cb.iter().copied());
        if dist <= 1 {
            return true;
        }
    }

    // 3. Contiguous slice normalized Levenshtein similarity on punctuation-stripped canonical chars
    let sim = rapidfuzz::distance::levenshtein::normalized_similarity(
        ca.iter().copied(),
        cb.iter().copied(),
    );
    let user_thresh = similarity_threshold.clamp(0.70, 0.98);
    let effective_thresh = if gap <= 0.12 {
        (user_thresh - 0.11).clamp(0.70, 0.86)
    } else {
        (user_thresh - 0.05).clamp(0.74, 0.90)
    };

    if sim >= effective_thresh {
        return true;
    }

    // 4. Contiguous fade-in / fade-out / transient partial-occlusion absorption
    if min_len >= 2 && max_len > min_len {
        let (short_seq, short_dur, long_seq, long_dur) = if len_a < len_b {
            (&ca[..], dur_a, &cb[..], dur_b)
        } else {
            (&cb[..], dur_b, &ca[..], dur_a)
        };
        if short_dur <= 0.65 && (long_dur >= short_dur * 1.3 || long_dur >= 0.75) {
            let cov = subsequence_coverage(short_seq, long_seq);
            if cov >= 0.85 && (short_seq.len() * 2 >= long_seq.len() || short_dur <= 0.38) {
                return true;
            }
        }
    }

    false
}

#[inline]
pub fn candidate_quality_score(text: &str, confidence: f32, duration: f64) -> f64 {
    let core_cnt = text.chars().filter(|&c| is_core_script_char(c)).count();
    let noisy_cnt = text
        .chars()
        .filter(|&c| matches!(c, '|' | '~' | '^' | '`' | '\\' | '_'))
        .count();
    let cleanliness = 1.0 - (noisy_cnt as f64 * 0.10).min(0.45);
    // Strongly favor stable longer-duration readings and complete non-truncated text
    let dur_bonus = 1.0 + (duration.clamp(0.0, 4.0) * 0.22);
    let completeness_bonus = 1.0 + ((core_cnt.min(36) as f64) * 0.025);
    f64::from(confidence.max(0.05)) * cleanliness * dur_bonus * completeness_bonus
}

fn strip_persistent_watermarks(cues: &mut [RawOcrCue]) {
    if cues.len() < 8 {
        return;
    }

    let mut freq: std::collections::HashMap<(i32, i32, String), usize> =
        std::collections::HashMap::new();
    for cue in cues.iter() {
        for line in &cue.lines {
            let cleaned = clean_ocr_text(&line.text);
            let char_len = cleaned.chars().count();
            if (1..=16).contains(&char_len) {
                let xb = (line.x / 24.0).round() as i32;
                let yb = (line.y / 20.0).round() as i32;
                let norm: String = canonical_chars(&cleaned).into_iter().collect();
                if !norm.is_empty() {
                    *freq.entry((xb, yb, norm)).or_insert(0) += 1;
                }
            }
        }
    }

    let min_hits = (((cues.len() as f64) * 0.35).ceil() as usize).max(6);
    let watermark_keys: HashSet<(i32, i32, String)> = freq
        .into_iter()
        .filter(|(_, count)| *count >= min_hits)
        .map(|(key, _)| key)
        .collect();

    if watermark_keys.is_empty() {
        return;
    }

    for cue in cues.iter_mut() {
        if cue.lines.is_empty() {
            continue;
        }
        cue.lines.retain(|line| {
            if line.height > 0.0 && line.height < 7.0 {
                return false;
            }
            let cleaned = clean_ocr_text(&line.text);
            let xb = (line.x / 24.0).round() as i32;
            let yb = (line.y / 20.0).round() as i32;
            let norm: String = canonical_chars(&cleaned).into_iter().collect();
            !watermark_keys.contains(&(xb, yb, norm))
        });
        cue.text = cue
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
    }
}

#[derive(Clone)]
struct WorkingCue {
    start: f64,
    end: f64,
    best_text: String,
    best_conf: f32,
    best_score: f64,
}

fn consolidate_working_cues(
    items: Vec<WorkingCue>,
    similarity_threshold: f64,
    max_gap_sec: f64,
) -> Vec<WorkingCue> {
    let mut merged: Vec<WorkingCue> = Vec::with_capacity(items.len());
    for item in items {
        if let Some(prev) = merged.last_mut() {
            let gap = item.start - prev.end;
            let prev_dur = prev.end - prev.start;
            let curr_dur = item.end - item.start;
            // Allow exact canonical matches to bridge brief 1-step occlusions up to `max_gap_sec.max(0.42)`
            let allowed_gap = max_gap_sec.max(0.42);
            if gap <= allowed_gap
                && are_same_subtitle_cue(
                    &prev.best_text,
                    prev_dur,
                    &item.best_text,
                    curr_dur,
                    gap,
                    similarity_threshold,
                )
            {
                prev.end = prev.end.max(item.end);
                if item.best_score > prev.best_score {
                    prev.best_text = item.best_text;
                    prev.best_conf = item.best_conf;
                    prev.best_score = item.best_score;
                }
                continue;
            }
        }
        merged.push(item);
    }
    merged
}

/// Cleans, strips watermarks, runs two-pass anti-split consolidation (first merging adjacent
/// slices, then removing isolated 1-frame noise glitches, then re-consolidating cues bridged
/// across removed glitches), and enforces valid monotonic timestamps.
pub fn merge_and_filter_cues(
    mut cues: Vec<RawOcrCue>,
    similarity_threshold: f64,
    min_duration_sec: f64,
    max_gap_sec: f64,
    strip_watermarks: bool,
) -> Vec<FinalSrtCue> {
    if cues.is_empty() {
        return Vec::new();
    }

    let sim_thresh = similarity_threshold.clamp(0.70, 0.98);
    if strip_watermarks {
        strip_persistent_watermarks(&mut cues);
    }

    let mut initial: Vec<WorkingCue> = Vec::with_capacity(cues.len());
    for raw in cues {
        let start = raw.start.max(0.0);
        let end = raw.end.max(start);
        if !start.is_finite() || !end.is_finite() || end <= start {
            continue;
        }
        let cleaned = clean_ocr_text(&raw.text);
        if !is_meaningful_subtitle(&cleaned, raw.confidence, 0.52) {
            continue;
        }
        let dur = end - start;
        let score = candidate_quality_score(&cleaned, raw.confidence, dur);
        initial.push(WorkingCue {
            start,
            end,
            best_text: cleaned,
            best_conf: raw.confidence,
            best_score: score,
        });
    }

    // Pass 1: Merge adjacent jittery / fade-in / background-split slices
    let pass1 = consolidate_working_cues(initial, sim_thresh, max_gap_sec);

    // Filter out isolated single-frame flashes shorter than `min_duration_sec`, as well as
    // ultra-brief (< 0.32s) low-confidence (< 0.72) noise blips that never stabilized.
    let filtered: Vec<WorkingCue> = pass1
        .into_iter()
        .filter(|c| {
            let dur = c.end - c.start;
            dur >= min_duration_sec && !(dur < 0.32 && c.best_conf < 0.72)
        })
        .collect();

    // Pass 2: Re-consolidate cues that were previously separated by a discarded single-frame noise glitch
    let pass2 = consolidate_working_cues(filtered, sim_thresh, max_gap_sec);

    let mut out: Vec<FinalSrtCue> = Vec::with_capacity(pass2.len());
    for item in pass2 {
        let mut start = item.start;
        if let Some(prev) = out.last_mut()
            && start < prev.end
        {
            let mid = 0.5 * (prev.end + start);
            if mid > prev.start + 0.04 && item.end > mid + 0.04 {
                prev.end = mid;
                start = mid;
            } else {
                start = prev.end;
            }
        }
        if item.end > start + 0.03 {
            out.push(FinalSrtCue {
                start,
                end: item.end,
                text: item.best_text,
            });
        }
    }

    out
}

/// Formats seconds into standard SRT timestamp `HH:MM:SS,mmm` with exact millisecond rounding.
pub fn format_srt_timestamp(seconds: f64) -> String {
    let total_ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let total_sec = total_ms / 1000;
    let s = total_sec % 60;
    let total_min = total_sec / 60;
    let m = total_min % 60;
    let h = total_min / 60;
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

/// Serializes cleaned cues into a standard UTF-8 SRT document.
pub fn format_srt(cues: &[FinalSrtCue]) -> String {
    let mut out = String::with_capacity(cues.len() * 64);
    for (idx, cue) in cues.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n\n");
        }
        let t0 = format_srt_timestamp(cue.start);
        let t1 = format_srt_timestamp(cue.end);
        let _ = write!(out, "{}\n{} --> {}\n{}", idx + 1, t0, t1, cue.text);
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Full post-processing pipeline: cleans, deduplicates, filters noise, and builds UTF-8 SRT.
pub fn finalize_cues_to_srt(
    cues: Vec<RawOcrCue>,
    similarity_threshold: f64,
    min_duration_sec: f64,
    max_gap_sec: f64,
    strip_watermarks: bool,
) -> (String, usize) {
    let final_cues = merge_and_filter_cues(
        cues,
        similarity_threshold,
        min_duration_sec,
        max_gap_sec,
        strip_watermarks,
    );
    let count = final_cues.len();
    let srt = format_srt(&final_cues);
    (srt, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_cjk_inter_character_spaces_while_preserving_english_words() {
        let raw = "你 好 ， 世 界 ！\nHello   world  123";
        assert_eq!(clean_ocr_text(raw), "你好，世界！\nHello world 123");

        let mixed = "这 是 OpenAI 和 Google 的 OCR 测 试";
        assert_eq!(clean_ocr_text(mixed), "这是 OpenAI 和 Google 的 OCR 测试");
    }

    #[test]
    fn unifies_split_slices_fade_in_fragments_and_bridges_noise_glitches() {
        let cues = vec![
            // 0.25s partial fade-in fragment
            RawOcrCue {
                start: 1.000,
                end: 1.250,
                text: "今晚月色".to_string(),
                confidence: 0.76,
                lines: vec![],
            },
            // Main slice 1
            RawOcrCue {
                start: 1.250,
                end: 2.100,
                text: "今晚月色真美,".to_string(),
                confidence: 0.88,
                lines: vec![],
            },
            // Single-frame 50ms background glitch interrupting the same subtitle!
            RawOcrCue {
                start: 2.110,
                end: 2.160,
                text: "|_.".to_string(),
                confidence: 0.42,
                lines: vec![],
            },
            // Main slice 2 with 1-char jitter / punctuation difference after the glitch
            RawOcrCue {
                start: 2.200,
                end: 3.600,
                text: "今晚月色真美。".to_string(),
                confidence: 0.96,
                lines: vec![],
            },
            // Short 4-char subtitle split into two slices with 1-char OCR jitter ("了" vs "子")
            RawOcrCue {
                start: 4.200,
                end: 5.400,
                text: "我知道了".to_string(),
                confidence: 0.94,
                lines: vec![],
            },
            RawOcrCue {
                start: 5.400,
                end: 6.100,
                text: "我知道子".to_string(),
                confidence: 0.70,
                lines: vec![],
            },
        ];

        let (srt, count) = finalize_cues_to_srt(cues, 0.85, 0.14, 0.45, false);
        assert_eq!(count, 2, "expected 2 unified cues, got SRT:\n{srt}");
        assert!(srt.contains("1\n00:00:01,000 --> 00:00:03,600\n今晚月色真美。"));
        assert!(srt.contains("2\n00:00:04,200 --> 00:00:06,100\n我知道了"));
    }

    #[test]
    fn strips_stationary_corner_watermark_across_cues() {
        let mut cues = Vec::new();
        for i in 0..10 {
            cues.push(RawOcrCue {
                start: f64::from(i) * 2.0,
                end: f64::from(i) * 2.0 + 1.5,
                text: format!("CCTV-1\n第 {} 句完全不同的台词内容", i + 1),
                confidence: 0.9,
                lines: vec![
                    OcrLineMetric {
                        text: "CCTV-1".to_string(),
                        x: 720.0,
                        y: 12.0,
                        width: 80.0,
                        height: 18.0,
                        word_count: 1,
                    },
                    OcrLineMetric {
                        text: format!("第 {} 句完全不同的台词内容", i + 1),
                        x: 240.0,
                        y: 64.0,
                        width: 320.0,
                        height: 28.0,
                        word_count: 5,
                    },
                ],
            });
        }

        let merged = merge_and_filter_cues(cues, 0.88, 0.12, 0.25, true);
        assert_eq!(merged.len(), 10);
        assert!(merged.iter().all(|c| !c.text.contains("CCTV-1")));
        assert_eq!(merged[0].text, "第 1 句完全不同的台词内容");
    }

    #[test]
    fn filters_isolated_numbers_and_question_mark_noise_without_merging_across_long_pauses() {
        assert!(!is_meaningful_subtitle("1?", 0.75, 0.52));
        assert!(!is_meaningful_subtitle("?7", 0.80, 0.52));
        assert!(!is_meaningful_subtitle("2", 0.78, 0.52));
        assert!(!is_meaningful_subtitle("???", 0.95, 0.52));
        assert!(is_meaningful_subtitle("什么？", 0.85, 0.52));

        // Mesh / basketball-net horizontal dash & cord lookalike rejection
        assert_eq!(clean_ocr_text("一"), "");
        assert_eq!(clean_ocr_text("一一"), "");
        assert_eq!(clean_ocr_text("ー"), "");
        assert_eq!(clean_ocr_text("---"), "");
        assert_eq!(clean_ocr_text("——\n抓紧回防！"), "抓紧回防！");
        assert!(!is_meaningful_subtitle("一", 0.96, 0.52));
        assert!(!is_meaningful_subtitle("一一", 0.95, 0.52));
        assert!(!is_meaningful_subtitle("ー", 0.95, 0.52));
        assert!(!is_meaningful_subtitle("十", 0.94, 0.52));
        assert!(!is_meaningful_subtitle("十十", 0.93, 0.52));
        assert!(!is_meaningful_subtitle("川", 0.92, 0.52));
        assert!(!is_meaningful_subtitle("二", 0.91, 0.52));
        assert!(!is_meaningful_subtitle("llll", 0.92, 0.52));
        assert!(!is_meaningful_subtitle("人人人", 0.90, 0.52));
        // Real dialogue containing "一", "ー", or reduplicated words must remain valid!
        assert!(is_meaningful_subtitle("——你要去哪？", 0.88, 0.52));
        assert!(is_meaningful_subtitle("等一下", 0.86, 0.52));
        assert!(is_meaningful_subtitle("ラーメン", 0.88, 0.52));
        assert!(is_meaningful_subtitle("哈哈哈", 0.85, 0.52));
        assert!(is_meaningful_subtitle("一、二、三", 0.92, 0.52));

        // Repeated short utterance separated by a real 0.9s silence must remain 2 distinct cues
        let cues = vec![
            RawOcrCue {
                start: 1.00,
                end: 1.80,
                text: "是吗".to_string(),
                confidence: 0.94,
                lines: vec![],
            },
            RawOcrCue {
                start: 2.70,
                end: 3.50,
                text: "是吗".to_string(),
                confidence: 0.95,
                lines: vec![],
            },
        ];
        let merged = merge_and_filter_cues(cues, 0.85, 0.16, 0.35, false);
        assert_eq!(merged.len(), 2);
        assert!((merged[0].end - 1.80).abs() < 1e-6);
        assert!((merged[1].start - 2.70).abs() < 1e-6);
    }
}
