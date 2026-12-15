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
    OcrAnchor, OcrEvent, OcrRoi,
    engine::OcrSession,
    postprocess::FinalSrtCue,
    preprocess::{GrayBuffer, RoiSignature, compute_signature},
    resolve_time_range,
};

mod anchors;
mod fast;
mod manual;
mod tracking;
#[cfg(test)]
mod tests;

pub(super) use anchors::probe_subtitle_anchors;
use fast::run_anchor_fast_pipeline;
use manual::run_manual_roi_pipeline;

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

/// Minimum fraction of downsampled ROI cells exhibiting high-contrast text-stroke gradients
/// to consider an idle frame potentially containing burned-in subtitle text.
const MIN_STROKE_DENSITY: f32 = 0.008;
/// Minimum OCR confidence required to start or continue a hard-subtitle segment.
const MIN_HARDSUB_CONF: f32 = 0.55;
/// MAD threshold (`0..255`) for idle-state onset detection.
const IDLE_MAD_THRESH: f32 = 8.0;
/// Stroke-mask XOR threshold (`0..1`) for idle-state onset detection.
const IDLE_XOR_THRESH: f32 = 0.014;
/// Maximum seconds an active subtitle segment may skip OCR before running a verification slice.
const MAX_UNVERIFIED_SPAN_SEC: f64 = 1.25;
/// Minimum spacing between frames buffered into the transition ring (`~31 fps` = frame-exact on
/// 23.976 / 24 / 25 / 29.97 / 30 fps videos, and 33ms spacing skipping 50% of VRAM transfers on 60fps).
/// Checked on `AVFrame::pts()` BEFORE GPU->CPU `HardwareDecoder::transfer_frame` with zero extra OCR!
const MIN_RING_SLOT_INTERVAL_SEC: f64 = 0.032;
/// Fixed ring-buffer capacity holding intermediate ROI frames across a coarse sample step (plus overlap).
const RING_CAP: usize = 48;
/// Sliding tail slots (~130ms) retained across idle coarse ticks so faint fade-ins beginning just
/// before a coarse check are never clipped or absorbed into `idle_anchor_sig`.
const IDLE_OVERLAP_SLOTS: usize = 4;
/// Maximum number of tightly-trimmed single-line crops processed per batched ONNX recognition call.
const REC_BATCH_SIZE: usize = 8;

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


/// Combines consolidated cues from 1 or 2 vertical `OcrAnchor` tracks (e.g. bilingual top + bottom lines).
fn combine_multi_anchor_cues(mut per_anchor: Vec<Vec<FinalSrtCue>>) -> Vec<FinalSrtCue> {
    if per_anchor.is_empty() {
        return Vec::new();
    }
    if per_anchor.len() == 1 {
        return per_anchor.pop().unwrap();
    }

    let top_track = std::mem::take(&mut per_anchor[0]);
    let bot_track = std::mem::take(&mut per_anchor[1]);
    let mut used_bot = vec![false; bot_track.len()];
    let mut combined: Vec<FinalSrtCue> = Vec::with_capacity(top_track.len() + bot_track.len());

    for top in top_track {
        let top_dur = (top.end - top.start).max(0.04);
        let mut matched_bi: Option<usize> = None;
        for (bi, bot) in bot_track.iter().enumerate() {
            if used_bot[bi] {
                continue;
            }
            let overlap = (top.end.min(bot.end) - top.start.max(bot.start)).max(0.0);
            let bot_dur = (bot.end - bot.start).max(0.04);
            let min_dur = top_dur.min(bot_dur);
            if overlap >= min_dur * 0.55
                && (top.start - bot.start).abs() <= 0.65
                && (top.end - bot.end).abs() <= 0.65
            {
                matched_bi = Some(bi);
                break;
            }
        }

        if let Some(bi) = matched_bi {
            used_bot[bi] = true;
            let bot = &bot_track[bi];
            let text = if top.text == bot.text {
                top.text
            } else {
                format!("{}\n{}", top.text, bot.text)
            };
            combined.push(FinalSrtCue {
                start: top.start.min(bot.start),
                end: top.end.max(bot.end),
                text,
            });
        } else {
            combined.push(top);
        }
    }

    for (bi, bot) in bot_track.into_iter().enumerate() {
        if !used_bot[bi] {
            combined.push(bot);
        }
    }

    combined.sort_by(|a, b| a.start.total_cmp(&b.start));

    // Resolve any minor timestamp overlaps after merging tracks
    let mut clean: Vec<FinalSrtCue> = Vec::with_capacity(combined.len());
    for item in combined {
        let mut start = item.start;
        if let Some(prev) = clean.last_mut()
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
            clean.push(FinalSrtCue {
                start,
                end: item.end,
                text: item.text,
            });
        }
    }
    clean
}

/// Top-level entry point for burned-in subtitle extraction:
/// - When `auto_detect_roi` is enabled (default), automatically probes ~26 keyframes across the
///   video to lock onto 1–2 tight single-line `OcrAnchor` bands (zero manual ROI selection required)
///   and runs the DBNet-free batched line recognition pipeline!
/// - Falls back cleanly to manual ROI scanning if `auto_detect_roi` is disabled or 0 anchors were probed.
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
    start_time: Option<f64>,
    end_time: Option<f64>,
    cancel_flag: &Arc<AtomicBool>,
    channel: &Channel<OcrEvent>,
) -> Result<Option<(String, usize)>, String> {
    let total_duration = demux::Demuxer::open(path)
        .map(|d| d.duration().0.max(0.0))
        .map_err(|e| format!("无法打开媒体文件：{e}"))?;
    let (t_start, t_end) = resolve_time_range(total_duration, start_time, end_time)?;
    let window = ScanWindow { t_start, t_end };
    let task_start = Instant::now();
    info!(
        "hardsub: starting OCR path={} video_stream={} range={:.2}..{} auto_anchor={} preset_anchors={} sample_fps={:.2} high_contrast={} lang={} similarity={:.2}",
        path.display(),
        video_stream_index,
        t_start,
        t_end.map_or_else(|| "end".to_string(), |end| format!("{end:.2}")),
        auto_detect_roi,
        preset_anchors.len(),
        sample_fps,
        high_contrast,
        language,
        similarity_threshold
    );

    let mut ocr_session = OcrSession::create(language, |msg| {
        let _ = channel.send(OcrEvent::Notice { message: msg });
    })?;

    if auto_detect_roi {
        let anchors = if preset_anchors.is_empty() {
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
            )?
        } else {
            preset_anchors.to_vec()
        };

        if cancel_flag.load(Ordering::Relaxed) {
            return Ok(None);
        }

        if !anchors.is_empty() {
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
                    "已自动锁定 {} 条字幕行锚点范围，正在执行免检测高速批量识别…",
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
                &mut ocr_session,
                cancel_flag,
                channel,
            )?;
            info!(
                "hardsub: fast pipeline finished cues={:?} elapsed={:.2}s",
                result.as_ref().map(|(_, count)| *count),
                task_start.elapsed().as_secs_f64()
            );
            return Ok(result);
        }

        info!("hardsub: no fixed subtitle anchors found; falling back to manual ROI pipeline");
        let _ = channel.send(OcrEvent::Notice {
            message: "预抽帧未检出固定字幕行，自动回退至底部选区扫描模式…".to_string(),
        });
    }

    let result = run_manual_roi_pipeline(
        path,
        video_stream_index,
        roi,
        window,
        sample_fps,
        high_contrast,
        similarity_threshold,
        &mut ocr_session,
        cancel_flag,
        channel,
    )?;
    info!(
        "hardsub: manual ROI pipeline finished cues={:?} elapsed={:.2}s",
        result.as_ref().map(|(_, count)| *count),
        task_start.elapsed().as_secs_f64()
    );
    Ok(result)
}

