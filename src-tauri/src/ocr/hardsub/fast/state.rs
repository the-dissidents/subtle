use std::collections::HashMap;
use std::time::Instant;

use tauri::ipc::Channel;

use crate::ocr::{
    OcrAnchor, OcrEvent, OcrRect, OcrTaskState,
    engine::OcrSession,
    preprocess::{
        GridBBox, RoiExtractor, RoiSignature, bbox_highpass_energy,
        count_emerged_fill_cells, compare_signatures, estimate_template_match,
    },
};

use super::super::{
    IDLE_CHANGE_MAD_THRESHOLD, IDLE_CHANGE_STROKE_XOR_THRESHOLD, MAX_UNVERIFIED_SPAN_SEC, RoiSlot,
    ScanWindow,
};
use super::super::tracking::{
    TEMPLATE_MATCH_CORRELATION, TEMPLATE_MIN_OPACITY, estimate_line_end_time,
    locate_onset_time, locate_transition_start, retain_idle_tail,
};
use super::roi_ocr::{
    CachedOcrOutput, RecognizedFrame, report_frame_detections, recognize_frame_roi,
};

/// A line whose current contrast exceeds the stored fade template by this fraction replaces the
/// template. Fade-out only decreases contrast, so it never overwrites the full-opacity template.
const TEMPLATE_PEAK_UPDATE_RATIO: f32 = 1.05;
/// Relative contrast change that still counts as a settled subtitle for text retry.
const TEXT_SETTLE_ENERGY_RATIO: f32 = 0.08;
/// Maximum time a text-less candidate is retried before returning to idle.
const TEXT_SETTLE_MAX_WAIT_SEC: f64 = 1.5;
/// When an idle frame has no detected subtitle fill and OCR fails, wait at least this many coarse
/// intervals before trying again unless fill appears. These stroke-only line candidates are mostly
/// background texture and retrying them every tick wastes most idle-state OCR calls.
const IDLE_STROKE_ONLY_RETRY_INTERVALS: f64 = 1.5;
/// Require two consecutive failed attempts before applying the stroke-only retry backoff so
/// short fade-in transitions are always attempted every coarse tick.
const IDLE_STROKE_ONLY_MIN_FAILURES: u32 = 2;
/// Retry immediately if the line's high-pass energy grew noticeably since the failed attempt
/// (e.g. a fade-in still brightening).
const IDLE_STROKE_ENERGY_GROWTH_RATIO: f32 = 1.08;
const IDLE_STROKE_ENERGY_GROWTH_FLOOR: f32 = 0.05;

/// One per-anchor OCR segment before final cue consolidation.
pub(super) struct CandidateSegment {
    pub(super) anchor_idx: usize,
    pub(super) start: f64,
    pub(super) end: f64,
    pub(super) text: Option<RecognizedFrame>,
}

/// One normalized OCR reading and its vote count within an active subtitle segment.
struct ReadingVote {
    text: String,
    count: u32,
    confidence: f32,
    bbox: GridBBox,
    rects: Vec<OcrRect>,
}

pub(super) struct ActiveLineState {
    pub(super) seg_id: usize,
    pub(super) start: f64,
    /// Peak-contrast reference signature used for line matching and fade-end estimation.
    template_sig: RoiSignature,
    bbox: GridBBox,
    template_energy: f32,
    next_verify_time: f64,
    /// `(first_failed_time, contrast_energy)` while an active segment is still waiting for OCR text.
    text_probe: Option<(f64, f32)>,
    readings: HashMap<String, ReadingVote>,
}

/// Per-anchor tracking state: frame ring buffer, idle reference, and active line.
pub(super) struct AnchorTracker {
    pub(super) px_roi: (u32, u32, u32, u32),
    pub(super) ring: Vec<RoiSlot>,
    pub(super) ring_len: usize,
    pub(super) idle_anchor_sig: RoiSignature,
    pub(super) last_idle_time: f64,
    pub(super) prev_seg_end: f64,
    pub(super) has_anchor: bool,
    pub(super) active: Option<ActiveLineState>,
    pub(super) last_idle_fail_time: f64,
    pub(super) last_idle_fail_energy: f32,
    pub(super) idle_fail_streak: u32,
}

/// Shared per-frame services passed into one anchor's state handler.
pub(super) struct TickContext<'a> {
    pub(super) frame_time: f64,
    pub(super) frame: &'a ffmpeg::frame::Video,
    pub(super) frame_size: (u32, u32),
    pub(super) anchors: &'a [OcrAnchor],
    pub(super) anchor_idx: usize,
    pub(super) window: ScanWindow,
    pub(super) coarse_interval: f64,
    pub(super) live_frame_dur: f64,
    pub(super) high_contrast: bool,
    pub(super) confidence_threshold: f32,
    pub(super) ocr_session: &'a mut OcrSession,
    pub(super) roi_extractor: &'a mut RoiExtractor,
    pub(super) ocr_rgb_buf: &'a mut image::RgbImage,
    pub(super) impression_rgb_buf: &'a mut image::RgbImage,
    pub(super) task_state: &'a OcrTaskState,
    pub(super) ocr_cache: &'a mut Option<CachedOcrOutput>,
    pub(super) channel: &'a Channel<OcrEvent>,
    pub(super) last_detection_report: &'a mut Option<Instant>,
    pub(super) recognized_valid_slices: &'a mut usize,
}

impl TickContext<'_> {
    fn recognize(
        &mut self,
        px_roi: (u32, u32, u32, u32),
        curr_sig: &RoiSignature,
    ) -> Result<Option<RecognizedFrame>, String> {
        let result = recognize_frame_roi(
            &mut *self.ocr_session,
            &mut *self.roi_extractor,
            self.frame,
            self.frame_time,
            px_roi,
            self.frame_size,
            self.anchors,
            self.anchor_idx,
            curr_sig,
            self.high_contrast,
            self.confidence_threshold,
            &mut *self.ocr_rgb_buf,
            &mut *self.impression_rgb_buf,
            self.task_state,
            &mut *self.ocr_cache,
        )?;
        report_frame_detections(
            self.channel,
            &mut *self.last_detection_report,
            self.frame_time,
            result.detections,
        );
        if result.recognized.is_some() {
            *self.recognized_valid_slices += 1;
        }
        Ok(result.recognized)
    }
}

fn normalized_text_key(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn display_score(text: &str) -> (usize, usize) {
    let spaces = text.chars().filter(|ch| ch.is_whitespace()).count();
    (spaces, text.chars().count())
}

fn record_reading_string(
    tr: &mut AnchorTracker,
    segments: &mut [CandidateSegment],
    text: &str,
    confidence: f32,
    bbox: GridBBox,
    rects: Vec<OcrRect>,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let key = normalized_text_key(trimmed);
    let Some(act) = tr.active.as_mut() else {
        return;
    };
    let entry = act.readings.entry(key).or_insert_with(|| ReadingVote {
        text: trimmed.to_string(),
        count: 0,
        confidence: 0.0,
        bbox,
        rects: rects.clone(),
    });
    entry.count += 1;
    entry.confidence = entry.confidence.max(confidence);
    if display_score(trimmed) > display_score(&entry.text) {
        entry.text = trimmed.to_string();
        entry.bbox = bbox;
        entry.rects = rects;
    } else if display_score(trimmed) == display_score(&entry.text) {
        entry.bbox = bbox;
        entry.rects = rects;
    }
    let winner = act
        .readings
        .values()
        .max_by(|a, b| {
            (a.count, a.confidence)
                .partial_cmp(&(b.count, b.confidence))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|vote| {
            (
                vote.text.clone(),
                vote.confidence,
                vote.bbox,
                vote.rects.clone(),
            )
        });
    if let Some((winner_text, winner_conf, winner_bbox, winner_rects)) = winner {
        segments[act.seg_id].text = Some(RecognizedFrame {
            text: winner_text,
            confidence: winner_conf,
            bbox: winner_bbox,
            rects: winner_rects,
        });
        act.bbox = winner_bbox;
    }
}

fn record_reading(
    tr: &mut AnchorTracker,
    segments: &mut [CandidateSegment],
    recognized: &RecognizedFrame,
) {
    record_reading_string(
        tr,
        segments,
        &recognized.text,
        recognized.confidence,
        recognized.bbox,
        recognized.rects.clone(),
    );
}

/// Creates a new candidate segment and makes it the active line for this anchor.
fn begin_segment(
    a_idx: usize,
    tr: &mut AnchorTracker,
    segments: &mut Vec<CandidateSegment>,
    curr_sig: RoiSignature,
    line_bbox: GridBBox,
    recognized: Option<RecognizedFrame>,
    onset_time: f64,
    ctx: &mut TickContext<'_>,
) {
    let active_bbox = recognized.as_ref().map_or(line_bbox, |r| r.bbox);
    let template_energy = bbox_highpass_energy(&curr_sig, active_bbox);
    let seg_id = segments.len();
    let recognized_for_vote = recognized.clone();
    segments.push(CandidateSegment {
        anchor_idx: a_idx,
        start: onset_time,
        end: ctx.frame_time.max(onset_time + 0.04),
        text: recognized,
    });
    tr.active = Some(ActiveLineState {
        seg_id,
        start: onset_time,
        template_sig: curr_sig,
        bbox: active_bbox,
        template_energy,
        // Re-read the first active frame once; faint fade-in frames may need a cleaner reading.
        next_verify_time: ctx.frame_time,
        text_probe: recognized_for_vote
            .is_none()
            .then_some((ctx.frame_time, template_energy)),
        readings: HashMap::new(),
    });
    if let Some(rec) = recognized_for_vote {
        record_reading(tr, segments, &rec);
    }
}

/// Handles the first observed frame of an anchor before any idle reference exists.
fn handle_initial_anchor(
    a_idx: usize,
    tr: &mut AnchorTracker,
    segments: &mut Vec<CandidateSegment>,
    curr_sig: RoiSignature,
    line_bbox: Option<GridBBox>,
    ctx: &mut TickContext<'_>,
) -> Result<(), String> {
    tr.has_anchor = true;
    if let Some(line_bbox) = line_bbox {
        let recognized = ctx.recognize(tr.px_roi, &curr_sig)?;
        let active_bbox = recognized.as_ref().map_or(line_bbox, |r| r.bbox);
        let template_energy = bbox_highpass_energy(&curr_sig, active_bbox);
        let dur = (ctx.coarse_interval * 0.5).min(0.20);
        let seg_id = segments.len();
        let recognized_for_vote = recognized.clone();
        segments.push(CandidateSegment {
            anchor_idx: a_idx,
            start: ctx.frame_time,
            end: ctx.frame_time + dur,
            text: recognized,
        });
            tr.active = Some(ActiveLineState {
            seg_id,
            start: ctx.frame_time,
            template_sig: curr_sig,
            bbox: active_bbox,
            template_energy,
            next_verify_time: ctx.frame_time,
            text_probe: recognized_for_vote
                .is_none()
                .then_some((ctx.frame_time, template_energy)),
            readings: HashMap::new(),
        });
        if let Some(rec) = recognized_for_vote {
            record_reading(tr, segments, &rec);
        }
    } else {
        tr.idle_anchor_sig = curr_sig;
        tr.last_idle_time = ctx.frame_time;
    }
    tr.ring_len = 0;
    Ok(())
}

fn should_skip_stroke_only_retry(
    stroke_only: bool,
    fail_streak: u32,
    elapsed_since_fail: f64,
    coarse_interval: f64,
    energy: f32,
    last_fail_energy: f32,
) -> bool {
    stroke_only
        && fail_streak >= IDLE_STROKE_ONLY_MIN_FAILURES
        && elapsed_since_fail < coarse_interval * IDLE_STROKE_ONLY_RETRY_INTERVALS
        && energy <= last_fail_energy * IDLE_STROKE_ENERGY_GROWTH_RATIO
            + IDLE_STROKE_ENERGY_GROWTH_FLOOR
}

/// Idle state: wait for emerging subtitle fill, then locate the compensated onset and start a segment.
fn handle_idle(
    a_idx: usize,
    tr: &mut AnchorTracker,
    segments: &mut Vec<CandidateSegment>,
    curr_sig: RoiSignature,
    line_bbox: Option<GridBBox>,
    ctx: &mut TickContext<'_>,
) -> Result<(), String> {
    let diff = compare_signatures(&tr.idle_anchor_sig, &curr_sig);
    let emerged = count_emerged_fill_cells(&tr.idle_anchor_sig, &curr_sig);
    let onset = line_bbox.is_some()
        && (emerged >= 8 || diff.changed_enough(IDLE_CHANGE_MAD_THRESHOLD, IDLE_CHANGE_STROKE_XOR_THRESHOLD));

    if !onset {
        tr.last_idle_fail_time = f64::NEG_INFINITY;
        tr.last_idle_fail_energy = 0.0;
        tr.idle_fail_streak = 0;
        retain_idle_tail(
            &mut tr.ring,
            &mut tr.ring_len,
            &mut tr.idle_anchor_sig,
            &mut tr.last_idle_time,
            curr_sig,
            ctx.frame_time,
        );
        return Ok(());
    }

    let line_bbox = line_bbox.unwrap();
    let stroke_only = curr_sig.fill_count < 5;
    let energy = bbox_highpass_energy(&curr_sig, line_bbox);
    if should_skip_stroke_only_retry(
        stroke_only,
        tr.idle_fail_streak,
        ctx.frame_time - tr.last_idle_fail_time,
        ctx.coarse_interval,
        energy,
        tr.last_idle_fail_energy,
    ) {
        return Ok(());
    }
    let idle_clone = tr.idle_anchor_sig.clone();
    let min_start = tr.prev_seg_end.max(ctx.window.t_start);
    let recognized = ctx.recognize(tr.px_roi, &curr_sig)?;
    let Some(recognized) = recognized else {
        // Background motion/texture can trigger the cheap line trim before a readable subtitle
        // exists. Keep the idle anchor and bounded ring intact so a real fading cue can still be
        // located from the ring history when OCR succeeds on a later coarse tick.
        tr.last_idle_fail_time = ctx.frame_time;
        tr.last_idle_fail_energy = energy;
        tr.idle_fail_streak = tr.idle_fail_streak.saturating_add(1);
        return Ok(());
    };
    let active_bbox = recognized.bbox;
    let (_, onset_time) = locate_onset_time(
        &mut tr.ring,
        tr.ring_len,
        &idle_clone,
        tr.last_idle_time,
        active_bbox,
        ctx.live_frame_dur,
        min_start,
    );
    tr.last_idle_fail_time = f64::NEG_INFINITY;
    tr.last_idle_fail_energy = 0.0;
    tr.idle_fail_streak = 0;
    begin_segment(
        a_idx,
        tr,
        segments,
        curr_sig,
        line_bbox,
        Some(recognized),
        onset_time,
        ctx,
    );
    tr.ring_len = 0;
    Ok(())
}

/// Active state: match the current frame against the peak-contrast template, vote OCR readings,
/// and close the segment with a frame-interpolated end time from the ring when the line is gone.
fn handle_active(
    a_idx: usize,
    tr: &mut AnchorTracker,
    segments: &mut Vec<CandidateSegment>,
    curr_sig: RoiSignature,
    line_bbox: Option<GridBBox>,
    ctx: &mut TickContext<'_>,
) -> Result<(), String> {
    let (seg_id, start, template_clone, bbox, needs_text, next_verify_time) = {
        let act = tr
            .active
            .as_ref()
            .ok_or_else(|| "active line state missing".to_string())?;
        (
            act.seg_id,
            act.start,
            act.template_sig.clone(),
            act.bbox,
            segments[act.seg_id].text.is_none(),
            act.next_verify_time,
        )
    };
    segments[seg_id].end = ctx.frame_time.max(start + 0.04);

    if needs_text {
        if line_bbox.is_some() {
            let recognized = ctx.recognize(tr.px_roi, &curr_sig)?;
            if let Some(recognized) = recognized {
                record_reading(tr, segments, &recognized);
                let active_bbox = tr.active.as_ref().unwrap().bbox;
                let energy = bbox_highpass_energy(&curr_sig, active_bbox);
                let act = tr.active.as_mut().unwrap();
                act.template_sig = curr_sig;
                act.template_energy = energy;
                act.text_probe = None;
                act.next_verify_time = ctx.frame_time + MAX_UNVERIFIED_SPAN_SEC;
                return Ok(());
            }
        }
        if line_bbox.is_none() {
            return drop_unconfirmed_candidate(tr, curr_sig, ctx);
        }
        let curr_energy = bbox_highpass_energy(&curr_sig, bbox);
        let probe = tr.active.as_ref().unwrap().text_probe;
        let settled = match probe {
            Some((first_time, first_energy)) => {
                let ratio = if first_energy > 1e-4 {
                    curr_energy / first_energy
                } else {
                    1.0
                };
                (ratio - 1.0).abs() <= TEXT_SETTLE_ENERGY_RATIO
                    || ctx.frame_time - first_time >= TEXT_SETTLE_MAX_WAIT_SEC
            }
            None => false,
        };
        if settled {
            return drop_unconfirmed_candidate(tr, curr_sig, ctx);
        }
        let act = tr.active.as_mut().unwrap();
        if let Some((first_time, _)) = act.text_probe {
            act.text_probe = Some((first_time, curr_energy));
        } else {
            act.text_probe = Some((ctx.frame_time, curr_energy));
        }
        return Ok(());
    }

    let fade_check = estimate_template_match(&template_clone, bbox, &curr_sig);
    let line_present = fade_check.is_some_and(|est| {
        est.correlation >= TEMPLATE_MATCH_CORRELATION && est.opacity >= TEMPLATE_MIN_OPACITY
    });
    if line_present {
        let curr_energy = bbox_highpass_energy(&curr_sig, bbox);
        let should_verify = line_bbox.is_some() && ctx.frame_time >= next_verify_time;
        let mut verified = false;
        if should_verify {
            let recognized = ctx.recognize(tr.px_roi, &curr_sig)?;
            if let Some(recognized) = recognized {
                record_reading(tr, segments, &recognized);
                verified = true;
            }
        }
        let act = tr.active.as_mut().unwrap();
        if curr_energy > act.template_energy * TEMPLATE_PEAK_UPDATE_RATIO {
            act.template_sig = curr_sig;
            act.template_energy = curr_energy;
        }
        if verified || (should_verify && line_bbox.is_some()) {
            act.next_verify_time = ctx.frame_time + MAX_UNVERIFIED_SPAN_SEC;
        }
        return Ok(());
    }

    // No visual continuity with the template: the line disappeared or was replaced.
    let act = tr.active.take().unwrap();
    let end_time = estimate_line_end_time(&mut tr.ring, tr.ring_len, &act.template_sig, act.bbox)
        .unwrap_or(ctx.frame_time);
    let end_time = end_time.max(start + 0.04).min(ctx.frame_time.max(start + 0.04));
    segments[act.seg_id].end = end_time;
    tr.prev_seg_end = end_time;

    if let Some(line_bbox) = line_bbox {
        let old_tail = estimate_template_match(&act.template_sig, act.bbox, &curr_sig).is_some_and(
            |est| {
                est.correlation >= TEMPLATE_MATCH_CORRELATION && est.opacity >= TEMPLATE_MIN_OPACITY
            },
        );
        if old_tail {
            tr.idle_anchor_sig = curr_sig;
            tr.last_idle_time = ctx.frame_time;
            tr.ring_len = 0;
            return Ok(());
        }
        if let Some(recognized) = ctx.recognize(tr.px_roi, &curr_sig)? {
            let active_bbox = recognized.bbox;
            let off_idx = tr.ring[..tr.ring_len]
                .iter()
                .position(|slot| slot.time >= end_time)
                .unwrap_or(tr.ring_len.saturating_sub(1));
            let onset_time = locate_transition_start(
                &mut tr.ring,
                tr.ring_len,
                off_idx,
                end_time,
                &curr_sig,
                active_bbox,
                ctx.live_frame_dur,
            );
            begin_segment(
                a_idx,
                tr,
                segments,
                curr_sig,
                line_bbox,
                Some(recognized),
                onset_time,
                ctx,
            );
        } else {
            tr.idle_anchor_sig = curr_sig;
            tr.last_idle_time = ctx.frame_time;
        }
    } else {
        tr.idle_anchor_sig = curr_sig;
        tr.last_idle_time = ctx.frame_time;
    }
    tr.ring_len = 0;
    Ok(())
}

/// Discards a candidate segment that never produced OCR text and returns the tracker to idle.
fn drop_unconfirmed_candidate(
    tr: &mut AnchorTracker,
    curr_sig: RoiSignature,
    ctx: &mut TickContext<'_>,
) -> Result<(), String> {
    tr.active = None;
    tr.idle_anchor_sig = curr_sig;
    tr.last_idle_time = ctx.frame_time;
    tr.last_idle_fail_time = f64::NEG_INFINITY;
    tr.last_idle_fail_energy = 0.0;
    tr.idle_fail_streak = 0;
    tr.ring_len = 0;
    Ok(())
}

pub(super) fn process_anchor_tick(
    a_idx: usize,
    tr: &mut AnchorTracker,
    segments: &mut Vec<CandidateSegment>,
    curr_sig: RoiSignature,
    line_bbox: Option<GridBBox>,
    ctx: &mut TickContext<'_>,
) -> Result<(), String> {
    if !tr.has_anchor {
        return handle_initial_anchor(a_idx, tr, segments, curr_sig, line_bbox, ctx);
    }
    if tr.active.is_none() {
        return handle_idle(a_idx, tr, segments, curr_sig, line_bbox, ctx);
    }
    handle_active(a_idx, tr, segments, curr_sig, line_bbox, ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stroke_only_idle_retry_backs_off_after_repeated_failures() {
        // First failure always gets retried on the next coarse tick.
        assert!(!should_skip_stroke_only_retry(true, 1, 0.36, 0.333, 1.0, 1.0));
        // Repeated stroke-only failures with flat energy skip the immediate retry.
        assert!(should_skip_stroke_only_retry(true, 2, 0.36, 0.333, 1.0, 1.0));
        // A rising fade-in retries immediately.
        assert!(!should_skip_stroke_only_retry(true, 2, 0.36, 0.333, 1.3, 1.0));
        // Once the retry interval has passed, try again.
        assert!(!should_skip_stroke_only_retry(true, 2, 0.72, 0.333, 1.0, 1.0));
        // Outlined subtitle fills (fill_count >= 5) are never gated.
        assert!(!should_skip_stroke_only_retry(false, 5, 0.36, 0.333, 0.5, 1.0));
    }
}
