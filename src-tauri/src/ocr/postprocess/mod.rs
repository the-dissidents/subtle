//! Minimal OCR post-processing: trim text, drop empty or low-confidence cues,
//! merge adjacent identical cues, and format SRT.

use std::fmt::Write as _;

/// Minimum OCR confidence required to keep a cue.
pub const MIN_CUE_CONFIDENCE: f32 = 0.52;

#[derive(Clone, Debug)]
pub struct RawOcrCue {
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub confidence: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FinalSrtCue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// Trim text, drop empty/low-confidence cues, and merge adjacent cues only when
/// their trimmed text is identical and the gap is at most 0.5 s.
pub fn merge_and_filter_cues_minimal(cues: Vec<RawOcrCue>) -> Vec<FinalSrtCue> {
    let mut out: Vec<FinalSrtCue> = Vec::new();
    for raw in cues {
        let text = raw.text.trim().to_string();
        if text.is_empty()
            || !raw.start.is_finite()
            || !raw.end.is_finite()
            || !raw.confidence.is_finite()
            || raw.confidence < MIN_CUE_CONFIDENCE
        {
            continue;
        }
        let mut start = raw.start.max(0.0);
        let end = raw.end.max(start);
        if end <= start {
            continue;
        }
        if let Some(prev) = out.last_mut()
            && prev.text == text
            && start <= prev.end + 0.5
        {
            prev.end = prev.end.max(end);
            continue;
        }
        if let Some(prev) = out.last()
            && start < prev.end
        {
            start = prev.end;
        }
        if end > start {
            out.push(FinalSrtCue { start, end, text });
        }
    }
    out
}

fn format_srt_timestamp(seconds: f64) -> String {
    let total_ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let total_sec = total_ms / 1000;
    let s = total_sec % 60;
    let total_min = total_sec / 60;
    let m = total_min % 60;
    let h = total_min / 60;
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

pub fn format_srt(cues: &[FinalSrtCue]) -> String {
    let mut out = String::with_capacity(cues.len() * 64);
    for (idx, cue) in cues.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n\n");
        }
        let _ = write!(
            out,
            "{}\n{} --> {}\n{}",
            idx + 1,
            format_srt_timestamp(cue.start),
            format_srt_timestamp(cue.end),
            cue.text
        );
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

pub fn finalize_cues_to_srt_minimal(cues: Vec<RawOcrCue>) -> (String, usize) {
    let final_cues = merge_and_filter_cues_minimal(cues);
    let count = final_cues.len();
    (format_srt(&final_cues), count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_merge_joins_identical_adjacent_cues_and_drops_empty() {
        let cues = vec![
            RawOcrCue {
                start: 1.0,
                end: 1.2,
                text: " hello ".to_string(),
                confidence: 0.9,
            },
            RawOcrCue {
                start: 1.2,
                end: 2.0,
                text: "hello".to_string(),
                confidence: 0.8,
            },
            RawOcrCue {
                start: 2.1,
                end: 2.5,
                text: "   ".to_string(),
                confidence: 0.9,
            },
            RawOcrCue {
                start: 3.0,
                end: 4.0,
                text: "world".to_string(),
                confidence: 0.9,
            },
        ];
        let out = merge_and_filter_cues_minimal(cues);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].text, "hello");
        assert!((out[0].start - 1.0).abs() < 1e-9);
        assert!((out[0].end - 2.0).abs() < 1e-9);
        assert_eq!(out[1].text, "world");
    }

    #[test]
    fn minimal_merge_drops_low_or_invalid_confidence_cues() {
        let cues = vec![
            RawOcrCue {
                start: 1.0,
                end: 2.0,
                text: "low".to_string(),
                confidence: MIN_CUE_CONFIDENCE - 0.01,
            },
            RawOcrCue {
                start: 2.0,
                end: 3.0,
                text: "nan".to_string(),
                confidence: f32::NAN,
            },
            RawOcrCue {
                start: 3.0,
                end: 4.0,
                text: "kept".to_string(),
                confidence: MIN_CUE_CONFIDENCE,
            },
        ];
        let out = merge_and_filter_cues_minimal(cues);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, "kept");
    }
}
