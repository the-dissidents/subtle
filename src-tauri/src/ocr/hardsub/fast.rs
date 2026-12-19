use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use ffmpeg::error::EAGAIN;
use log::{info, warn};
use tauri::ipc::Channel;

use crate::media::{accel, demux, units};
use crate::ocr::{
    OcrAnchor, OcrDetectedBox, OcrEvent, OcrRoi,
    engine::{OcrFrameOutput, OcrLineBox, OcrSession},
    postprocess::{self, FinalSrtCue, RawOcrCue},
    preprocess::{
        GrayBuffer, GridBBox, RoiExtractor, RoiSignature, check_active_subtitle_presence,
        compute_pixel_roi, count_emerged_glyph_cells, diff_signatures, lines_to_grid_bbox,
        trim_anchor_line_horizontal_span,
    },
};

use super::{
    IDLE_MAD_THRESH, IDLE_XOR_THRESH, MAX_UNVERIFIED_SPAN_SEC, MIN_RING_SLOT_INTERVAL_SEC,
    RING_CAP, RoiSlot, ScanWindow, combine_multi_anchor_cues,
};
use super::tracking::{
    locate_compensated_offset, locate_compensated_onset, locate_transition_onset,
    open_capped_video_decoder, retain_idle_ring_overlap,
};

struct RecognizedFrame {
    text: String,
    confidence: f32,
    bbox: GridBBox,
}

struct FrameOcrResult {
    recognized: Option<RecognizedFrame>,
    detections: Vec<OcrDetectedBox>,
}

struct CachedOcrOutput {
    frame_time_bits: u64,
    ocr_px_roi: (u32, u32, u32, u32),
    ocr_size: (u32, u32),
    out: OcrFrameOutput,
}

const DETECTION_REPORT_INTERVAL: Duration = Duration::from_millis(500);

fn report_frame_detections(
    channel: &Channel<OcrEvent>,
    last_report: &mut Option<Instant>,
    frame_time: f64,
    boxes: Vec<OcrDetectedBox>,
) {
    let now = Instant::now();
    if last_report.is_some_and(|last| now.duration_since(last) < DETECTION_REPORT_INTERVAL) {
        return;
    }
    *last_report = Some(now);
    let _ = channel.send(OcrEvent::DetectedBoxes {
        time: frame_time,
        boxes,
    });
}

/// Maps recognized block boxes from padded/scaled OCR image coordinates into normalized
/// full-frame coordinates for live GUI visualization.
fn detected_boxes_from_output(
    out: &OcrFrameOutput,
    ocr_size: (u32, u32),
    frame_size: (u32, u32),
    px_roi: (u32, u32, u32, u32),
) -> Vec<OcrDetectedBox> {
    if frame_size.0 == 0 || frame_size.1 == 0 {
        return Vec::new();
    }
    const PAD: f32 = 16.0;
    let content_w = (ocr_size.0.saturating_sub(32)).max(1) as f32;
    let content_h = (ocr_size.1.saturating_sub(32)).max(1) as f32;
    let (rx, ry, rw, rh) = px_roi;
    let fw = f64::from(frame_size.0);
    let fh = f64::from(frame_size.1);

    out.blocks
        .iter()
        .filter_map(|block| {
            let bbox = block.bbox;
            if bbox.width <= 0.0 || bbox.height <= 0.0 {
                return None;
            }
            let rel_x = ((bbox.x - PAD) / content_w).clamp(0.0, 1.0);
            let rel_y = ((bbox.y - PAD) / content_h).clamp(0.0, 1.0);
            let rel_w = (bbox.width / content_w).clamp(0.0, 1.0 - rel_x);
            let rel_h = (bbox.height / content_h).clamp(0.0, 1.0 - rel_y);
            let x = ((f64::from(rx) + f64::from(rel_x) * f64::from(rw)) / fw).clamp(0.0, 1.0);
            let y = ((f64::from(ry) + f64::from(rel_y) * f64::from(rh)) / fh).clamp(0.0, 1.0);
            let width = (f64::from(rel_w) * f64::from(rw) / fw).clamp(0.0, 1.0 - x);
            let height = (f64::from(rel_h) * f64::from(rh) / fh).clamp(0.0, 1.0 - y);
            Some(OcrDetectedBox {
                x,
                y,
                width,
                height,
                text: block.text.clone(),
                confidence: block.confidence,
            })
        })
        .collect()
}

/// Very wide, thin anchor strips (e.g. a single subtitle line cropped tightly) confuse DBNet:
/// it has almost no vertical context and tends to hallucinate boxes over background texture. Expand
/// the visual OCR crop vertically to a reasonable aspect ratio while keeping the tracking ROI tight.
fn expand_ocr_px_roi(px_roi: (u32, u32, u32, u32), frame_h: u32) -> (u32, u32, u32, u32) {
    const DETECTOR_MAX_WIDTH: f32 = 1280.0;
    // Target detector content height after the width-limited detector resize. About 176 px gives
    // DBNet enough vertical feature-map context for small subtitles.
    const MIN_DETECTED_CONTENT_H: f32 = 176.0;
    const MIN_OCR_ROI_HEIGHT: u32 = 96;
    let (x, y, w, h) = px_roi;
    if frame_h == 0 || w == 0 || h == 0 {
        return px_roi;
    }
    let image_w = (w as f32 + 32.0).max(1.0);
    let scale = (DETECTOR_MAX_WIDTH / image_w).min(1.0);
    let min_h = ((MIN_DETECTED_CONTENT_H / scale).ceil() as u32)
        .saturating_sub(32)
        .max(MIN_OCR_ROI_HEIGHT)
        .min(frame_h);
    if h >= min_h {
        return px_roi;
    }
    let extra = min_h - h;
    let new_y = y
        .saturating_sub(extra / 2)
        .min(frame_h.saturating_sub(min_h));
    (x, new_y, w, min_h)
}

/// Maps a recognized box from the padded OCR crop image back to full-frame pixels.
fn ocr_box_to_frame_pixels(
    bbox: OcrLineBox,
    ocr_size: (u32, u32),
    ocr_px_roi: (u32, u32, u32, u32),
) -> (f32, f32, f32, f32) {
    const PAD: f32 = 16.0;
    let content_w = (ocr_size.0.saturating_sub(32)).max(1) as f32;
    let content_h = (ocr_size.1.saturating_sub(32)).max(1) as f32;
    let (rx, ry, rw, rh) = ocr_px_roi;
    let x = rx as f32 + ((bbox.x - PAD) / content_w) * rw as f32;
    let y = ry as f32 + ((bbox.y - PAD) / content_h) * rh as f32;
    let w = (bbox.width / content_w) * rw as f32;
    let h = (bbox.height / content_h) * rh as f32;
    (x, y, w, h)
}

/// Minimal OCR step for one frame of interest: run the full DBNet detector and
/// recognizer on a context-expanded view of the anchor ROI, assign only the blocks whose
/// vertical center lies inside this anchor's tight band, then keep the result only if its
/// confidence reaches the hard-subtitle threshold. Also maps the recognized line boxes into
/// a tight `GridBBox` for local subtitle-presence tracking and into normalized
/// full-frame boxes for GUI visualization.
#[allow(clippy::too_many_arguments)]
fn recognize_frame_roi(
    ocr_session: &mut OcrSession,
    roi_extractor: &mut RoiExtractor,
    frame: &ffmpeg::frame::Video,
    frame_time: f64,
    px_roi: (u32, u32, u32, u32),
    frame_size: (u32, u32),
    curr_sig: &RoiSignature,
    high_contrast: bool,
    confidence_threshold: f32,
    rgb_buf: &mut image::RgbImage,
    cancel_flag: &AtomicBool,
    ocr_cache: &mut Option<CachedOcrOutput>,
) -> Result<FrameOcrResult, String> {
    const OCR_BLOCK_CONFIDENCE_FLOOR: f32 = 0.5;
    // Background-texture hallucinations tend to span most of the crop height; real single-line
    // boxes occupy a modest fraction of the detector crop.
    const MAX_BLOCK_HEIGHT_FRACTION: f32 = 0.55;
    let ocr_px_roi = expand_ocr_px_roi(px_roi, frame_size.1);
    let time_bits = frame_time.to_bits();
    let (out, ocr_size) = if let Some(cached) = ocr_cache.as_ref()
        && cached.frame_time_bits == time_bits
        && cached.ocr_px_roi == ocr_px_roi
    {
        (cached.out.clone(), cached.ocr_size)
    } else {
        roi_extractor.extract_rgb_for_ocr(frame, ocr_px_roi, high_contrast, rgb_buf)?;
        let out = ocr_session.recognize_rgb(rgb_buf, cancel_flag)?;
        let ocr_size = (rgb_buf.width(), rgb_buf.height());
        *ocr_cache = Some(CachedOcrOutput {
            frame_time_bits: time_bits,
            ocr_px_roi,
            ocr_size,
            out: out.clone(),
        });
        (out, ocr_size)
    };
    let max_block_h = ocr_px_roi.3 as f32 * MAX_BLOCK_HEIGHT_FRACTION;
    let mut filtered_out = out;
    filtered_out.blocks.retain(|block| {
        if !block.confidence.is_finite() || block.confidence < OCR_BLOCK_CONFIDENCE_FLOOR {
            return false;
        }
        let (_, _, _, frame_h) = ocr_box_to_frame_pixels(block.bbox, ocr_size, ocr_px_roi);
        frame_h <= max_block_h
    });
    let detections =
        detected_boxes_from_output(&filtered_out, ocr_size, frame_size, ocr_px_roi);

    let (ax, ay, aw, ah) = px_roi;
    let anchor_y0 = ay as f32;
    let anchor_y1 = (ay + ah) as f32;
    let anchor_w = aw.max(1);
    let anchor_h = ah.max(1);
    let synthetic_ocr_size = (anchor_w.saturating_add(32), anchor_h.saturating_add(32));

    let mut text_parts: Vec<&str> = Vec::new();
    let mut weighted_conf_sum = 0.0f32;
    let mut total_weight = 0.0f32;
    let mut lines = Vec::new();

    for block in &filtered_out.blocks {
        let (frame_x, frame_y, frame_w, frame_h) =
            ocr_box_to_frame_pixels(block.bbox, ocr_size, ocr_px_roi);
        let center_y = frame_y + frame_h * 0.5;
        if center_y < anchor_y0 || center_y > anchor_y1 {
            continue;
        }
        let trimmed = block.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let weight = trimmed.chars().count().max(1) as f32;
        weighted_conf_sum += block.confidence * weight;
        total_weight += weight;
        text_parts.push(trimmed);
        lines.push(OcrLineBox {
            x: frame_x - ax as f32 + 16.0,
            y: frame_y - ay as f32 + 16.0,
            width: frame_w.max(1.0),
            height: frame_h.max(1.0),
        });
    }

    if text_parts.is_empty() {
        return Ok(FrameOcrResult {
            recognized: None,
            detections,
        });
    }
    let confidence = if total_weight > 0.0 {
        (weighted_conf_sum / total_weight).clamp(0.01, 0.999)
    } else {
        0.0
    };
    if !confidence.is_finite() || confidence < confidence_threshold {
        return Ok(FrameOcrResult {
            recognized: None,
            detections,
        });
    }
    let text = text_parts.join("\n");
    let bbox = lines_to_grid_bbox(&lines, synthetic_ocr_size, curr_sig.grid_w, curr_sig.grid_h);
    Ok(FrameOcrResult {
        recognized: Some(RecognizedFrame {
            text,
            confidence,
            bbox,
        }),
        detections,
    })
}

/// Minimal anchor-locked pipeline:
/// Keeps the existing frame-interest tracking and timing logic (coarse sampling, signature
/// change detection, ring-buffer onset/offset search), but replaces the specialized line-crop
/// pipeline with one simple operation: on each new/continuing segment trigger, run full
/// DBNet detection + CTC recognition on the anchor ROI crop of that frame.
#[allow(clippy::too_many_lines)]
#[allow(clippy::too_many_arguments)]
pub(super) fn run_anchor_fast_pipeline(
    path: &Path,
    video_stream_index: i32,
    anchors: &[OcrAnchor],
    window: ScanWindow,
    sample_fps: f64,
    high_contrast: bool,
    similarity_threshold: f64,
    confidence_threshold: f32,
    ocr_session: &mut OcrSession,
    cancel_flag: &Arc<AtomicBool>,
    channel: &Channel<OcrEvent>,
) -> Result<Option<(String, usize)>, String> {
    let mut demuxer = demux::Demuxer::open(path).map_err(|e| format!("无法打开媒体文件：{e}"))?;
    let (stream_info, mut video_dec, hw_accel, nominal_frame_dur) =
        open_capped_video_decoder(&demuxer, video_stream_index)?;

    let frame_w = video_dec.width();
    let frame_h = video_dec.height();
    if frame_w == 0 || frame_h == 0 {
        return Err("视频帧尺寸无效 (0x0)".to_string());
    }

    let total_duration = demuxer.duration().0.max(0.0);
    let total_bytes = (demuxer.byte_size() as f64).max(1.0);
    let timebase = stream_info.timebase();
    let target_stream_idx = stream_info.index();
    let coarse_interval = 1.0 / sample_fps.clamp(1.0, 8.0);
    let ring_slot_interval = MIN_RING_SLOT_INTERVAL_SEC.min(coarse_interval * 0.5);
    info!(
        "hardsub: fast pipeline start stream={} frame={}x{} anchors={} sample_fps={:.2} coarse_interval={:.3}s ring_interval={:.3}s high_contrast={} similarity={:.2} confidence={:.2} range={:.2}..{}",
        target_stream_idx,
        frame_w,
        frame_h,
        anchors.len(),
        sample_fps,
        coarse_interval,
        ring_slot_interval,
        high_contrast,
        similarity_threshold,
        confidence_threshold,
        window.t_start,
        window.t_end.map_or_else(|| "end".to_string(), |end| format!("{end:.2}"))
    );

    // Jump straight to the user-selected start point (skipping OP / earlier content entirely)
    let hit_end = std::cell::Cell::new(false);
    if window.t_start > 0.5 {
        let _ = demuxer.seek_stream(units::Seconds(window.t_start), &stream_info);
        video_dec.flush();
    }

    struct CandidateSeg {
        anchor_idx: usize,
        start: f64,
        end: f64,
        text: Option<RecognizedFrame>,
    }

    struct ActiveLineState {
        seg_id: usize,
        start: f64,
        confirmed_sig: RoiSignature,
        bbox: GridBBox,
        slice_started_time: f64,
    }

    struct AnchorTracker {
        px_roi: (u32, u32, u32, u32),
        ring: Vec<RoiSlot>,
        ring_len: usize,
        idle_anchor_sig: RoiSignature,
        last_idle_time: f64,
        last_active_time: f64,
        prev_seg_end: f64,
        has_anchor: bool,
        active: Option<ActiveLineState>,
    }

    let mut trackers: Vec<AnchorTracker> = anchors
        .iter()
        .map(|a| {
            let roi = OcrRoi {
                x: a.x,
                y: a.y,
                width: a.width,
                height: a.height,
            };
            let px = compute_pixel_roi(frame_w, frame_h, &roi);
            let bytes = (px.2 as usize) * (px.3 as usize);
            AnchorTracker {
                px_roi: px,
                ring: (0..RING_CAP)
                    .map(|_| RoiSlot {
                        time: 0.0,
                        gray: GrayBuffer::with_capacity(bytes),
                        sig: RoiSignature::default(),
                        has_sig: false,
                    })
                    .collect(),
                ring_len: 0,
                idle_anchor_sig: RoiSignature::default(),
                last_idle_time: f64::NEG_INFINITY,
                last_active_time: f64::NEG_INFINITY,
                prev_seg_end: window.t_start,
                has_anchor: false,
                active: None,
            }
        })
        .collect();

    let mut roi_extractor = RoiExtractor::new();
    let mut segments: Vec<CandidateSeg> = Vec::new();
    let mut recognized_valid_slices = 0usize;
    let mut ocr_rgb_buf = image::RgbImage::new(1, 1);

    let mut last_buffered_time = f64::NEG_INFINITY;
    let mut last_coarse_time = f64::NEG_INFINITY;
    let mut last_seen_frame_time = 0.0f64;
    let mut has_seen_frame = false;
    let mut live_frame_dur = nominal_frame_dur;

    let mut decoded_frame = ffmpeg::frame::Video::empty();
    let mut sw_frame = ffmpeg::frame::Video::empty();
    let pipeline_start = Instant::now();
    let mut last_report = Instant::now();
    let mut last_detection_report: Option<Instant> = None;
    let mut ocr_cache: Option<CachedOcrOutput> = None;

    let mut step_frame = |decoded_raw: &ffmpeg::frame::Video,
                          pkt_pos: isize|
     -> Result<bool, String> {
        if cancel_flag.load(Ordering::Relaxed) {
            return Ok(false);
        }

        // Read PTS BEFORE transferring hardware GPU surface to CPU RAM!
        let raw_ts = decoded_raw.pts().unwrap_or(decoded_raw.packet().dts);
        let frame_time = units::Timestamp(raw_ts).to_seconds(timebase).0;
        if !frame_time.is_finite() || frame_time < -0.5 {
            return Ok(true);
        }
        let frame_time = frame_time.max(0.0);
        if frame_time + 0.02 < window.t_start {
            return Ok(true);
        }
        if window.is_past_end(frame_time) {
            hit_end.set(true);
            return Ok(true);
        }
        if frame_time + 0.000_5 < last_seen_frame_time && last_buffered_time.is_finite() {
            return Ok(true);
        }
        if has_seen_frame {
            let dt = frame_time - last_seen_frame_time;
            if (0.008..=0.090).contains(&dt) {
                live_frame_dur = 0.85 * live_frame_dur + 0.15 * dt;
            }
        }
        has_seen_frame = true;
        last_seen_frame_time = frame_time;

        let is_coarse_due = (frame_time - last_coarse_time) >= coarse_interval;
        if !is_coarse_due && (frame_time - last_buffered_time) < ring_slot_interval {
            return Ok(true);
        }

        let frame: &ffmpeg::frame::Video =
            if hw_accel.is_some() && accel::HardwareDecoder::is_hw_frame(decoded_raw) {
                if let Err(e) = accel::HardwareDecoder::transfer_frame(decoded_raw, &mut sw_frame) {
                    warn!("hardsub::run_anchor_fast_pipeline: hw frame transfer failed: {e}");
                    return Ok(true);
                }
                &sw_frame
            } else {
                decoded_raw
            };
        last_buffered_time = frame_time;

        for tr in &mut trackers {
            if tr.ring_len == RING_CAP {
                let mut keep = 0usize;
                for src_i in (1..RING_CAP).step_by(2) {
                    tr.ring.swap(keep, src_i);
                    keep += 1;
                }
                tr.ring_len = keep;
            }
            let slot = &mut tr.ring[tr.ring_len];
            roi_extractor.extract(frame, tr.px_roi, &mut slot.gray)?;
            slot.time = frame_time;
            slot.has_sig = false;
            tr.ring_len += 1;
        }

        if !is_coarse_due {
            return Ok(true);
        }
        last_coarse_time = frame_time;

        for (a_idx, tr) in trackers.iter_mut().enumerate() {
            let curr_idx = tr.ring_len - 1;
            let curr_sig = tr.ring[curr_idx].ensure_signature().clone();
            let (_, _, rw, rh) = tr.px_roi;
            let trimmed = trim_anchor_line_horizontal_span(&curr_sig, rw, rh);

            if !tr.has_anchor {
                tr.has_anchor = true;
                if let Some((_tx, _tw, fallback_bbox)) = trimmed {
                    let ocr_result = recognize_frame_roi(
                        ocr_session,
                        &mut roi_extractor,
                        frame,
                        frame_time,
                        tr.px_roi,
                        (frame_w, frame_h),
                        &curr_sig,
                        high_contrast,
                        confidence_threshold,
                        &mut ocr_rgb_buf,
                        cancel_flag.as_ref(),
                        &mut ocr_cache,
                    )?;
                    report_frame_detections(channel, &mut last_detection_report, frame_time, ocr_result.detections);
                    let recognized = ocr_result.recognized;
                    if recognized.is_some() {
                        recognized_valid_slices += 1;
                    }
                    let active_bbox = recognized.as_ref().map_or(fallback_bbox, |r| r.bbox);
                    let dur = (coarse_interval * 0.5).min(0.20);
                    let seg_id = segments.len();
                    segments.push(CandidateSeg {
                        anchor_idx: a_idx,
                        start: frame_time,
                        end: frame_time + dur,
                        text: recognized,
                    });
                    tr.last_active_time = frame_time;
                    tr.active = Some(ActiveLineState {
                        seg_id,
                        start: frame_time,
                        confirmed_sig: curr_sig,
                        bbox: active_bbox,
                        slice_started_time: frame_time,
                    });
                } else {
                    tr.idle_anchor_sig = curr_sig;
                    tr.last_idle_time = frame_time;
                }
                tr.ring_len = 0;
                continue;
            }

            if tr.active.is_some() {
                let (presence, slice_span_exceeded, confirmed_clone, prev_bbox, needs_text) = {
                    let act = tr.active.as_ref().unwrap();
                    let pres =
                        check_active_subtitle_presence(&act.confirmed_sig, act.bbox, &curr_sig);
                    let exceeded = (frame_time - act.slice_started_time) >= MAX_UNVERIFIED_SPAN_SEC;
                    let needs_text = segments[act.seg_id].text.is_none();
                    (pres, exceeded, act.confirmed_sig.clone(), act.bbox, needs_text)
                };

                if presence.unchanged && needs_text {
                    // The subtitle is still present, but the first onset OCR was rejected (e.g.
                    // below the confidence threshold). Retry on every coarse tick and attach the
                    // accepted text to the same segment so the original onset time is preserved.
                    let mut accepted = false;
                    if let Some((_tx, _tw, _fallback_bbox)) = trimmed {
                        let ocr_result = recognize_frame_roi(
                            ocr_session,
                            &mut roi_extractor,
                            frame,
                            frame_time,
                            tr.px_roi,
                            (frame_w, frame_h),
                            &curr_sig,
                            high_contrast,
                            confidence_threshold,
                            &mut ocr_rgb_buf,
                            cancel_flag.as_ref(),
                            &mut ocr_cache,
                        )?;
                        report_frame_detections(channel, &mut last_detection_report, frame_time, ocr_result.detections);
                        let recognized = ocr_result.recognized;
                        if recognized.is_some() {
                            recognized_valid_slices += 1;
                        }
                        if let Some(recognized) = recognized {
                            let active_bbox = recognized.bbox;
                            let act = tr.active.as_mut().unwrap();
                            let seg_start = act.start;
                            segments[act.seg_id].text = Some(recognized);
                            segments[act.seg_id].end = frame_time.max(seg_start + 0.04);
                            act.confirmed_sig = curr_sig;
                            act.bbox = active_bbox;
                            act.slice_started_time = frame_time;
                            tr.last_active_time = frame_time;
                            accepted = true;
                        }
                    }
                    if !accepted {
                        let act = tr.active.as_mut().unwrap();
                        segments[act.seg_id].end = frame_time.max(act.start + 0.04);
                        tr.last_active_time = frame_time;
                    }
                    tr.ring_len = 0;
                } else if presence.unchanged && !slice_span_exceeded {
                    let act = tr.active.as_ref().unwrap();
                    segments[act.seg_id].end = frame_time;
                    tr.last_active_time = frame_time;
                    tr.ring_len = 0;
                } else if presence.unchanged && slice_span_exceeded {
                    // Seamless periodic verification slice (`gap = 0.0s`): prevents any possible long tail
                    // while unifying automatically in `postprocess` if text is still identical!
                    let prev_act = tr.active.take().unwrap();
                    let slice_end = frame_time.max(prev_act.start + 0.04);
                    segments[prev_act.seg_id].end = slice_end;
                    tr.prev_seg_end = slice_end;

                    if let Some((_tx, _tw, fallback_bbox)) = trimmed {
                        let ocr_result = recognize_frame_roi(
                            ocr_session,
                            &mut roi_extractor,
                            frame,
                            frame_time,
                            tr.px_roi,
                            (frame_w, frame_h),
                            &curr_sig,
                            high_contrast,
                            confidence_threshold,
                            &mut ocr_rgb_buf,
                            cancel_flag.as_ref(),
                            &mut ocr_cache,
                        )?;
                        report_frame_detections(channel, &mut last_detection_report, frame_time, ocr_result.detections);
                        let recognized = ocr_result.recognized;
                        if recognized.is_some() {
                            recognized_valid_slices += 1;
                        }
                        let active_bbox = recognized.as_ref().map_or(fallback_bbox, |r| r.bbox);
                        let seg_id = segments.len();
                        segments.push(CandidateSeg {
                            anchor_idx: a_idx,
                            start: frame_time,
                            end: frame_time + 0.04,
                            text: recognized,
                        });
                        tr.last_active_time = frame_time;
                        tr.active = Some(ActiveLineState {
                            seg_id,
                            start: frame_time,
                            confirmed_sig: curr_sig,
                            bbox: active_bbox,
                            slice_started_time: frame_time,
                        });
                    } else {
                        tr.idle_anchor_sig = curr_sig;
                        tr.last_idle_time = frame_time;
                    }
                    tr.ring_len = 0;
                } else {
                    // Subtitle disappeared or changed -> locate compensated offset, and if a new
                    // subtitle appeared later in the same window, independently locate its onset!
                    let prev_act = tr.active.take().unwrap();
                    let (off_idx, off_time) = locate_compensated_offset(
                        &mut tr.ring,
                        tr.ring_len,
                        &confirmed_clone,
                        tr.last_active_time,
                        prev_bbox,
                        live_frame_dur,
                        prev_act.start + 0.04,
                    );
                    segments[prev_act.seg_id].end = off_time;
                    tr.prev_seg_end = off_time;

                    if let Some((_tx, _tw, fallback_bbox)) = trimmed {
                        let ocr_result = recognize_frame_roi(
                            ocr_session,
                            &mut roi_extractor,
                            frame,
                            frame_time,
                            tr.px_roi,
                            (frame_w, frame_h),
                            &curr_sig,
                            high_contrast,
                            confidence_threshold,
                            &mut ocr_rgb_buf,
                            cancel_flag.as_ref(),
                            &mut ocr_cache,
                        )?;
                        report_frame_detections(channel, &mut last_detection_report, frame_time, ocr_result.detections);
                        let recognized = ocr_result.recognized;
                        if recognized.is_some() {
                            recognized_valid_slices += 1;
                        }
                        let active_bbox =
                            recognized.as_ref().map_or(fallback_bbox, |r| r.bbox);
                        let onset_time = locate_transition_onset(
                            &mut tr.ring,
                            tr.ring_len,
                            off_idx,
                            off_time,
                            &curr_sig,
                            active_bbox,
                            live_frame_dur,
                        );

                        let seg_id = segments.len();
                        segments.push(CandidateSeg {
                            anchor_idx: a_idx,
                            start: onset_time,
                            end: frame_time.max(onset_time + 0.04),
                            text: recognized,
                        });
                        tr.last_active_time = frame_time;
                        tr.active = Some(ActiveLineState {
                            seg_id,
                            start: onset_time,
                            confirmed_sig: curr_sig,
                            bbox: active_bbox,
                            slice_started_time: frame_time,
                        });
                    } else {
                        tr.idle_anchor_sig = curr_sig;
                        tr.last_idle_time = frame_time;
                    }
                    tr.ring_len = 0;
                }
            } else {
                // Idle mode: check if new subtitle glyphs emerged inside this anchor strip
                let diff = diff_signatures(&tr.idle_anchor_sig, &curr_sig);
                let emerged = count_emerged_glyph_cells(&tr.idle_anchor_sig, &curr_sig);
                let onset = trimmed.is_some()
                    && (emerged >= 8
                        || diff.is_significant_change(IDLE_MAD_THRESH, IDLE_XOR_THRESH));

                if !onset {
                    retain_idle_ring_overlap(
                        &mut tr.ring,
                        &mut tr.ring_len,
                        &mut tr.idle_anchor_sig,
                        &mut tr.last_idle_time,
                        curr_sig,
                        frame_time,
                    );
                } else {
                    let (_tx, _tw, fallback_bbox) = trimmed.unwrap();
                    let ocr_result = recognize_frame_roi(
                        ocr_session,
                        &mut roi_extractor,
                        frame,
                        frame_time,
                        tr.px_roi,
                        (frame_w, frame_h),
                        &curr_sig,
                        high_contrast,
                        confidence_threshold,
                        &mut ocr_rgb_buf,
                        cancel_flag.as_ref(),
                        &mut ocr_cache,
                    )?;
                    report_frame_detections(channel, &mut last_detection_report, frame_time, ocr_result.detections);
                    let recognized = ocr_result.recognized;
                    if recognized.is_some() {
                        recognized_valid_slices += 1;
                    }
                    let active_bbox = recognized.as_ref().map_or(fallback_bbox, |r| r.bbox);
                    let min_start = tr.prev_seg_end.max(window.t_start);
                    let (_, onset_time) = locate_compensated_onset(
                        &mut tr.ring,
                        tr.ring_len,
                        &tr.idle_anchor_sig,
                        tr.last_idle_time,
                        Some(active_bbox),
                        live_frame_dur,
                        min_start,
                    );
                    let seg_id = segments.len();
                    segments.push(CandidateSeg {
                        anchor_idx: a_idx,
                        start: onset_time,
                        end: frame_time.max(onset_time + 0.04),
                        text: recognized,
                    });
                    tr.last_active_time = frame_time;
                    tr.active = Some(ActiveLineState {
                        seg_id,
                        start: onset_time,
                        confirmed_sig: curr_sig,
                        bbox: active_bbox,
                        slice_started_time: frame_time,
                    });
                    tr.ring_len = 0;
                }
            }
        }

        if last_report.elapsed() >= Duration::from_millis(100) {
            let prog = if total_duration > 0.0 || window.t_end.is_some() {
                window.progress(frame_time, total_duration)
            } else if pkt_pos > 0 {
                ((pkt_pos as f64) / total_bytes).clamp(0.0, 0.99)
            } else {
                0.0
            };
            let wall = pipeline_start.elapsed().as_secs_f64().max(0.001);
            let processed = (frame_time - window.t_start).max(0.0);
            let _ = channel.send(OcrEvent::Progress {
                progress: prog,
                current_time: frame_time,
                recognized_count: recognized_valid_slices,
                speed_up: processed / wall,
            });
            last_report = Instant::now();
        }

        Ok(true)
    };

    let mut cancelled = false;
    'scan: while let Some((pkt_stream_idx, packet)) = demuxer.next_packet() {
        if cancel_flag.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        if hit_end.get() {
            break;
        }
        if pkt_stream_idx != target_stream_idx {
            continue;
        }
        let pkt_pos = packet.position();
        match video_dec.send_packet(&packet) {
            Ok(()) | Err(ffmpeg::Error::Other { errno: EAGAIN }) => {}
            Err(_) => continue,
        }
        while video_dec.receive_frame(&mut decoded_frame).is_ok() {
            if !step_frame(&decoded_frame, pkt_pos)? {
                cancelled = true;
                break 'scan;
            }
            if hit_end.get() {
                break;
            }
        }
    }

    if !cancelled {
        let _ = video_dec.send_eof();
        while !hit_end.get() && video_dec.receive_frame(&mut decoded_frame).is_ok() {
            if !step_frame(&decoded_frame, -1)? {
                break;
            }
        }
    }

    let end_cap = window.t_end.unwrap_or(f64::INFINITY);
    for tr in &mut trackers {
        if let Some(trailing) = tr.active.take() {
            segments[trailing.seg_id].end =
                last_seen_frame_time.min(end_cap).max(trailing.start + 0.08);
        }
    }

    let total_segments = segments.len();
    let mut per_anchor_raw: Vec<Vec<RawOcrCue>> = vec![Vec::new(); anchors.len()];
    for seg in segments {
        if let Some(recognized) = seg.text {
            per_anchor_raw[seg.anchor_idx].push(RawOcrCue {
                start: seg.start,
                end: seg.end,
                text: recognized.text,
                confidence: recognized.confidence,
            });
        }
    }

    let per_anchor_final: Vec<Vec<FinalSrtCue>> = per_anchor_raw
        .into_iter()
        .map(|cues| postprocess::merge_and_filter_cues_minimal(cues, confidence_threshold))
        .collect();

    let per_anchor_counts: Vec<usize> = per_anchor_final.iter().map(Vec::len).collect();
    let final_cues = combine_multi_anchor_cues(per_anchor_final);
    let count = final_cues.len();
    info!(
        "hardsub: fast pipeline summary segments={} valid_slices={} per_anchor_cues={:?} final_cues={} elapsed={:.2}s",
        total_segments,
        recognized_valid_slices,
        per_anchor_counts,
        count,
        pipeline_start.elapsed().as_secs_f64()
    );
    let srt = postprocess::format_srt(&final_cues);
    Ok(Some((srt, count)))
}
