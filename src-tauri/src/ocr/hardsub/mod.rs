use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;

use log::info;
use tauri::ipc::Channel;

use crate::media::demux;
use crate::ocr::{
    OcrAnchor, OcrCue, OcrEvent, OcrRoi,
    engine::OcrSession,
    preprocess::{GrayBuffer, RoiSignature, compute_signature},
    resolve_time_range,
};

mod anchors;
mod fast;
mod tracking;
#[cfg(test)]
mod tests;

pub(super) use anchors::probe_subtitle_anchors;
use fast::run_anchor_fast_pipeline;

/// Normalized `[t_start, t_end]` scan window shared by both hard-subtitle pipelines.
#[derive(Copy, Clone, Debug)]
struct ScanWindow {
    t_start: f64,
    t_end: Option<f64>,
}

impl ScanWindow {
    fn span(&self, total_duration: f64) -> f64 {
        (self.t_end.unwrap_or(total_duration) - self.t_start).max(0.1)
    }

    fn progress(&self, frame_time: f64, total_duration: f64) -> f64 {
        ((frame_time - self.t_start).max(0.0) / self.span(total_duration)).clamp(0.0, 0.99)
    }

    fn is_past_end(&self, frame_time: f64) -> bool {
        self.t_end.is_some_and(|e| frame_time > e)
    }
}

/// Maximum seconds an active subtitle segment may go without OCR verification.
const MAX_UNVERIFIED_SPAN_SEC: f64 = 1.25;
/// MAD threshold (`0..255`) for idle-state onset detection.
const IDLE_CHANGE_MAD_THRESHOLD: f32 = 8.0;
/// Stroke-mask XOR threshold (`0..1`) for idle-state onset detection.
const IDLE_CHANGE_STROKE_XOR_THRESHOLD: f32 = 0.014;
/// Minimum spacing between frames buffered into the transition ring (`~31 fps` = frame-exact on
/// 23.976 / 24 / 25 / 29.97 / 30 fps videos, and 33ms spacing skipping 50% of VRAM transfers on 60fps).
/// Checked on `AVFrame::pts()` BEFORE GPU->CPU `HardwareDecoder::transfer_frame` with zero extra OCR!
const MIN_RING_SLOT_INTERVAL_SEC: f64 = 0.032;
/// Fixed ring-buffer capacity holding intermediate ROI frames across a coarse sample step (plus overlap).
const RING_CAP: usize = 48;
/// Sliding tail slots (~330ms) retained across idle coarse ticks so faint fade-ins beginning just
/// before a coarse check are never clipped or absorbed into `idle_anchor_sig`.
const IDLE_OVERLAP_SLOTS: usize = 8;

#[derive(Default)]
struct RoiSlot {
    time: f64,
    gray: GrayBuffer,
    sig: RoiSignature,
    has_sig: bool,
}

impl RoiSlot {
    fn ensure_signature(&mut self) -> &RoiSignature {
        if !self.has_sig {
            compute_signature(&self.gray, &mut self.sig);
            self.has_sig = true;
        }
        &self.sig
    }
}


/// Minimal hard-subtitle OCR entry point:
/// - Optionally uses the existing keyframe anchor probe to find 1–2 subtitle bands.
/// - If anchor probing is disabled or finds nothing, uses the selected ROI as one anchor.
/// - Runs the shared anchor/frame-interest tracker, which calls full DBNet + recognition
///   on the anchor ROI for each frame of interest.
#[allow(clippy::too_many_arguments)]
pub fn run_hardsub_ocr(
    path: &Path,
    video_stream_index: i32,
    roi: &OcrRoi,
    auto_detect_roi: bool,
    preset_anchors: &[OcrAnchor],
    sample_fps: f64,
    high_contrast: bool,
    language: &str,
    similarity_threshold: f64,
    confidence_threshold: f32,
    start_time: Option<f64>,
    end_time: Option<f64>,
    cancel_flag: &Arc<AtomicBool>,
    channel: &Channel<OcrEvent>,
) -> Result<Option<Vec<OcrCue>>, String> {
    let total_duration = demux::Demuxer::open(path)
        .map(|d| d.duration().0.max(0.0))
        .map_err(|e| format!("无法打开媒体文件：{e}"))?;
    let (t_start, t_end) = resolve_time_range(total_duration, start_time, end_time)?;
    let window = ScanWindow { t_start, t_end };
    let task_start = Instant::now();
    info!(
        "hardsub: starting OCR path={} video_stream={} range={:.2}..{} auto_anchor={} preset_anchors={} sample_fps={:.2} high_contrast={} lang={} similarity={:.2} confidence={:.2}",
        path.display(),
        video_stream_index,
        t_start,
        t_end.map_or_else(|| "end".to_string(), |end| format!("{end:.2}")),
        auto_detect_roi,
        preset_anchors.len(),
        sample_fps,
        high_contrast,
        language,
        similarity_threshold,
        confidence_threshold
    );

    let mut ocr_session = OcrSession::create(language, |msg| {
        let _ = channel.send(OcrEvent::Notice { message: msg });
    })?;

    let mut anchors = if auto_detect_roi {
        if preset_anchors.is_empty() {
            let _ = channel.send(OcrEvent::Notice {
                message: "正在抽帧自动探测字幕行范围…".to_string(),
            });
            probe_subtitle_anchors(
                path,
                video_stream_index,
                start_time,
                end_time,
                &mut ocr_session,
                cancel_flag,
                Some(channel),
            )?
        } else {
            preset_anchors.to_vec()
        }
    } else {
        Vec::new()
    };

    if cancel_flag.load(Ordering::Relaxed) {
        return Ok(None);
    }

    if anchors.is_empty() {
        info!("hardsub: using the selected ROI as the single anchor");
        anchors.push(OcrAnchor {
            x: roi.x,
            y: roi.y,
            width: roi.width,
            height: roi.height,
            hit_count: 0,
        });
    }

    info!(
        "hardsub: anchors locked count={} details={:?}",
        anchors.len(),
        anchors
            .iter()
            .map(|a| (a.x, a.y, a.width, a.height, a.hit_count))
            .collect::<Vec<_>>()
    );
    let _ = channel.send(OcrEvent::AnchorsDetected {
        anchors: anchors.clone(),
    });
    let _ = channel.send(OcrEvent::Notice {
        message: format!(
            "已锁定 {} 条字幕行范围，正在逐帧运行检测与识别…",
            anchors.len()
        ),
    });
    let result = run_anchor_fast_pipeline(
        path,
        video_stream_index,
        &anchors,
        window,
        sample_fps,
        high_contrast,
        similarity_threshold,
        confidence_threshold,
        &mut ocr_session,
        cancel_flag,
        channel,
    )?;
    info!(
        "hardsub: pipeline finished cues={:?} elapsed={:.2}s",
        result.as_ref().map(Vec::len),
        task_start.elapsed().as_secs_f64()
    );
    Ok(result)
}


