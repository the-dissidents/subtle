use std::fmt::Write as _;

use super::{FinalSrtCue, RawOcrCue};
use super::merge::merge_and_filter_cues;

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
