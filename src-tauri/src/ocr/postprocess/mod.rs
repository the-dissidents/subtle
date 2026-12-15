use crate::ocr::engine::OcrLineMetric;

mod merge;
mod srt;
mod text;
#[cfg(test)]
mod tests;

pub use merge::{are_same_subtitle_cue, candidate_quality_score, merge_and_filter_cues};
pub use srt::{finalize_cues_to_srt, format_srt};
pub use text::{
    clean_ocr_text, is_cjk_or_fullwidth, is_core_script_char, is_geometric_mesh_lookalike,
    is_meaningful_subtitle, is_true_letter_or_cjk,
};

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
