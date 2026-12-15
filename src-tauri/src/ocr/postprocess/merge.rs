use std::collections::HashSet;

use log::debug;

use super::{FinalSrtCue, RawOcrCue};
use super::text::{clean_ocr_text, is_core_script_char, is_meaningful_subtitle};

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

    let input_cues = cues.len();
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

    let initial_len = initial.len();
    // Pass 1: Merge adjacent jittery / fade-in / background-split slices
    let pass1 = consolidate_working_cues(initial, sim_thresh, max_gap_sec);
    let pass1_len = pass1.len();

    // Filter out isolated single-frame flashes shorter than `min_duration_sec`, as well as
    // ultra-brief (< 0.32s) low-confidence (< 0.72) noise blips that never stabilized.
    let filtered: Vec<WorkingCue> = pass1
        .into_iter()
        .filter(|c| {
            let dur = c.end - c.start;
            dur >= min_duration_sec && !(dur < 0.32 && c.best_conf < 0.72)
        })
        .collect();
    let filtered_len = filtered.len();

    // Pass 2: Re-consolidate cues that were previously separated by a discarded single-frame noise glitch
    let pass2 = consolidate_working_cues(filtered, sim_thresh, max_gap_sec);

    let pass2_len = pass2.len();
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

    debug!(
        "postprocess: input={} initial={} pass1={} filtered={} pass2={} final={}",
        input_cues,
        initial_len,
        pass1_len,
        filtered_len,
        pass2_len,
        out.len()
    );
    out
}
