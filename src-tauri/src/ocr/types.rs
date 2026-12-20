use serde::{Deserialize, Serialize};

/// Normalized `[0.0, 1.0]` rectangular Region of Interest relative to the video frame.
#[derive(Copy, Clone, Debug, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OcrRoi {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Automatically discovered single-line subtitle anchor band (normalized `[0.0, 1.0]` coordinates).
#[derive(Copy, Clone, Debug, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OcrAnchor {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub hit_count: usize,
}

fn default_true() -> bool {
    true
}

fn default_confidence_threshold() -> f32 {
    0.9
}

#[derive(Clone, Debug, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OcrLanguageInfo {
    pub tag: String,
    pub display_name: String,
    pub installed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase", tag = "mode")]
#[ts(export)]
pub enum OcrSourceConfig {
    #[serde(rename_all = "camelCase")]
    HardSub {
        video_stream_index: i32,
        roi: OcrRoi,
        sample_fps: f64,
        high_contrast: bool,
        #[serde(default = "default_true")]
        auto_detect_roi: bool,
        #[serde(default)]
        anchors: Vec<OcrAnchor>,
    },
    #[serde(rename_all = "camelCase")]
    VobSub { subtitle_stream_index: usize },
}

#[derive(Clone, Debug, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OcrTaskConfig {
    pub task_id: u32,
    pub path: String,
    pub language: String,
    pub similarity_threshold: f64,
    #[serde(default = "default_confidence_threshold")]
    pub confidence_threshold: f32,
    #[serde(default)]
    pub start_time: Option<f64>,
    #[serde(default)]
    pub end_time: Option<f64>,
    pub source: OcrSourceConfig,
}

/// Validates and normalizes optional `[start_time, end_time]` bounds against `total_duration`.
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
pub fn resolve_time_range(
    total_duration: f64,
    start_time: Option<f64>,
    end_time: Option<f64>,
) -> Result<(f64, Option<f64>), String> {
    let raw_start = start_time
        .filter(|t| t.is_finite() && *t > 0.0)
        .unwrap_or(0.0);
    let t_start = if total_duration > 0.2 {
        raw_start.min((total_duration - 0.1).max(0.0))
    } else {
        raw_start
    };

    let t_end_opt = match end_time.filter(|t| t.is_finite() && *t > 0.0) {
        Some(raw_end) => {
            let clamped_end = if total_duration > 0.0 {
                raw_end.min(total_duration)
            } else {
                raw_end
            };
            if clamped_end <= t_start + 0.1 {
                return Err("识别结束时间必须大于起始时间（至少相差 0.1 秒）".to_string());
            }
            if total_duration > 0.0 && (total_duration - clamped_end) <= 0.05 {
                None
            } else {
                Some(clamped_end)
            }
        }
        None => None,
    };

    Ok((t_start, t_end_opt))
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OcrColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// Lightweight visual style metadata sampled from the original frame for a recognized line.
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OcrImpression {
    pub color: OcrColor,
    pub outline_color: Option<OcrColor>,
    /// Estimated text fill height normalized to the full frame height.
    pub height: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OcrRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub text: String,
    pub confidence: f32,
    pub impression: Option<OcrImpression>,
}

/// One raw tracked OCR subtitle cue returned by hard-sub or bitmap-subtitle pipelines.
/// `rects` holds the per-line recognized boxes with text and confidence.
#[derive(Clone, Debug, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OcrCue {
    pub start: f64,
    pub end: f64,
    pub track: usize,
    pub rects: Vec<OcrRect>,
}

#[derive(Clone, Debug, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase", tag = "event", content = "data")]
#[ts(export)]
#[cfg_attr(all(target_os = "macos", target_arch = "x86_64"), allow(dead_code))]
pub enum OcrEvent {
    #[serde(rename_all = "camelCase")]
    Progress {
        progress: f64,
        current_time: f64,
        recognized_count: usize,
        speed_up: f64,
    },
    #[serde(rename_all = "camelCase")]
    DetectedBoxes { time: f64, boxes: Vec<OcrRect> },
    #[serde(rename_all = "camelCase")]
    AnchorsDetected { anchors: Vec<OcrAnchor> },
    #[serde(rename_all = "camelCase")]
    Notice { message: String },
    #[serde(rename_all = "camelCase")]
    Completed { cues: Vec<OcrCue> },
    #[serde(rename_all = "camelCase")]
    Cancelled { cues: Vec<OcrCue> },
    #[serde(rename_all = "camelCase")]
    Error { message: String },
}
