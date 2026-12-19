use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use tauri::ipc::Channel;

use crate::ocr::{
    OcrEvent,
    engine::OcrSession,
    postprocess::canonical_text_key,
    preprocess::{
        GridBBox, RoiExtractor, RoiSignature, bbox_highpass_energy,
        check_active_subtitle_presence, count_emerged_glyph_cells, diff_signatures,
        estimate_template_fade,
    },
};

use super::super::{
    IDLE_MAD_THRESH, IDLE_XOR_THRESH, MAX_UNVERIFIED_SPAN_SEC, RoiSlot, ScanWindow,
};
use super::super::tracking::{
    FADE_LINE_CORRELATION, FADE_MATCH_CORRELATION, FADE_MAX_DURATION_SEC, FADE_MIN_OPACITY,
    FADE_OUT_MAX_OPACITY, estimate_fade_out_end,
    locate_compensated_offset, locate_compensated_onset, locate_transition_onset,
    retain_idle_ring_overlap,
};
use super::roi_ocr::{
    CachedOcrOutput, RecognizedFrame, report_frame_detections, recognize_frame_roi,
};

/// Relative energy change that still counts as a stable fade-in plateau.
const FADE_IN_ENERGY_STABLE_RATIO: f32 = 0.08;
/// Safety cap for a subtitle that keeps changing contrast after fade-in trigger.
const FADE_IN_MAX_WAIT_SEC: f64 = 1.5;
/// Opacity increase that cancels a mistakenly detected fade-out.
const FADE_RECOVERY_OPACITY_DELTA: f32 = 0.05;
/// A new line immediately after a fade-out must have at least this fraction of the old peak contrast.
const NEW_LINE_MIN_CONTRAST_RATIO: f32 = 0.35;
/// Minimum decreasing opacity steps in the ring history to classify a presence drop as fade-out.
const FADE_TREND_MIN_DECREASES: u32 = 3;
/// Opacity change treated as noise when checking for a monotonic fade-out ramp.
const FADE_TREND_STEP_EPSILON: f32 = 0.01;
/// Minimum opacity drop from the recent peak to classify a presence drop as fade-out.
const FADE_TREND_MIN_DROP: f32 = 0.15;

/// Fade phase of an active anchor line. Opacity ramps are tracked explicitly so a slow
/// fade-in/fade-out stays one subtitle while hard cuts still start a new segment.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ActiveFade {
    None,
    In {
        last_energy: f32,
        stable_ticks: u8,
        started_time: f64,
    },
    Out {
        last_alpha: f32,
        started_time: f64,
    },
}

/// One per-anchor OCR segment before final cue consolidation.
pub(super) struct CandidateSeg {
    pub(super) anchor_idx: usize,
    pub(super) start: f64,
    pub(super) end: f64,
    pub(super) text: Option<RecognizedFrame>,
}

/// Active subtitle line being tracked inside one anchor strip.
struct ReadingVote {
    text: String,
    count: u32,
    confidence: f32,
    bbox: GridBBox,
}

pub(super) struct ActiveLineState {
    pub(super) seg_id: usize,
    pub(super) start: f64,
    confirmed_sig: RoiSignature,
    bbox: GridBBox,
    fade: ActiveFade,
    last_verified_time: f64,
    confirmed_time: f64,
    readings: HashMap<String, ReadingVote>,
}

/// Per-anchor tracking state: frame ring buffer, idle reference, and active line.
pub(super) struct AnchorTracker {
    pub(super) px_roi: (u32, u32, u32, u32),
    pub(super) ring: Vec<RoiSlot>,
    pub(super) ring_len: usize,
    pub(super) idle_anchor_sig: RoiSignature,
    pub(super) last_idle_time: f64,
    pub(super) last_active_time: f64,
    pub(super) prev_seg_end: f64,
    pub(super) has_anchor: bool,
    pub(super) active: Option<ActiveLineState>,
}

/// Shared per-frame services passed into one anchor's state handler.
pub(super) struct TickContext<'a> {
    pub(super) frame_time: f64,
    pub(super) frame: &'a ffmpeg::frame::Video,
    pub(super) frame_size: (u32, u32),
    pub(super) window: ScanWindow,
    pub(super) coarse_interval: f64,
    pub(super) live_frame_dur: f64,
    pub(super) high_contrast: bool,
    pub(super) confidence_threshold: f32,
    pub(super) ocr_session: &'a mut OcrSession,
    pub(super) roi_extractor: &'a mut RoiExtractor,
    pub(super) ocr_rgb_buf: &'a mut image::RgbImage,
    pub(super) cancel_flag: &'a AtomicBool,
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
            curr_sig,
            self.high_contrast,
            self.confidence_threshold,
            &mut *self.ocr_rgb_buf,
            self.cancel_flag,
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

/// Creates a new candidate segment and makes it the active line for this anchor.
fn display_score(text: &str) -> (usize, usize) {
    let spaces = text.chars().filter(|ch| ch.is_whitespace()).count();
    (spaces, text.chars().count())
}

fn record_reading_string(
    tr: &mut AnchorTracker,
    segments: &mut [CandidateSeg],
    text: &str,
    confidence: f32,
    bbox: GridBBox,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let key = canonical_text_key(trimmed);
    let Some(act) = tr.active.as_mut() else {
        return;
    };
    let entry = act.readings.entry(key).or_insert_with(|| ReadingVote {
        text: trimmed.to_string(),
        count: 0,
        confidence: 0.0,
        bbox,
    });
    entry.count += 1;
    entry.confidence = entry.confidence.max(confidence);
    if display_score(trimmed) > display_score(&entry.text) {
        entry.text = trimmed.to_string();
        entry.bbox = bbox;
    } else if display_score(trimmed) == display_score(&entry.text) {
        entry.bbox = bbox;
    }
    let winner = act
        .readings
        .values()
        .max_by(|a, b| {
            (a.count, a.confidence)
                .partial_cmp(&(b.count, b.confidence))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|vote| (vote.text.clone(), vote.confidence, vote.bbox));
    if let Some((winner_text, winner_conf, winner_bbox)) = winner {
        segments[act.seg_id].text = Some(RecognizedFrame {
            text: winner_text,
            confidence: winner_conf,
            bbox: winner_bbox,
        });
        act.bbox = winner_bbox;
    }
}

fn record_reading(
    tr: &mut AnchorTracker,
    segments: &mut [CandidateSeg],
    recognized: &RecognizedFrame,
) {
    record_reading_string(
        tr,
        segments,
        &recognized.text,
        recognized.confidence,
        recognized.bbox,
    );
}

fn begin_segment(
    a_idx: usize,
    tr: &mut AnchorTracker,
    segments: &mut Vec<CandidateSeg>,
    curr_sig: RoiSignature,
    fallback_bbox: GridBBox,
    recognized: Option<RecognizedFrame>,
    onset_time: f64,
    ctx: &mut TickContext<'_>,
) {
    let active_bbox = recognized.as_ref().map_or(fallback_bbox, |r| r.bbox);
    let last_energy = bbox_highpass_energy(&curr_sig, fallback_bbox);
    let seg_id = segments.len();
    let recognized_for_vote = recognized.clone();
    segments.push(CandidateSeg {
        anchor_idx: a_idx,
        start: onset_time,
        end: ctx.frame_time.max(onset_time + 0.04),
        text: recognized,
    });
    tr.last_active_time = ctx.frame_time;
    tr.active = Some(ActiveLineState {
        seg_id,
        start: onset_time,
        confirmed_sig: curr_sig,
        bbox: active_bbox,
        fade: ActiveFade::In {
            last_energy,
            stable_ticks: 0,
            started_time: ctx.frame_time,
        },
        last_verified_time: ctx.frame_time,
        confirmed_time: ctx.frame_time,
        readings: HashMap::new(),
    });
    if let Some(rec) = recognized_for_vote {
        record_reading(tr, segments, &rec);
    }
}

#[allow(clippy::too_many_lines)]
/// Handles the first observed frame of an anchor before any idle reference exists.
fn handle_initial_anchor(
    a_idx: usize,
    tr: &mut AnchorTracker,
    segments: &mut Vec<CandidateSeg>,
    curr_sig: RoiSignature,
    trimmed: Option<(u32, u32, GridBBox)>,
    ctx: &mut TickContext<'_>,
) -> Result<(), String> {
    tr.has_anchor = true;
    if let Some((_tx, _tw, fallback_bbox)) = trimmed {
        let recognized = ctx.recognize(tr.px_roi, &curr_sig)?;
        let active_bbox = recognized.as_ref().map_or(fallback_bbox, |r| r.bbox);
        let dur = (ctx.coarse_interval * 0.5).min(0.20);
        let seg_id = segments.len();
        let recognized_for_vote = recognized.clone();
        segments.push(CandidateSeg {
            anchor_idx: a_idx,
            start: ctx.frame_time,
            end: ctx.frame_time + dur,
            text: recognized,
        });
        tr.last_active_time = ctx.frame_time;
        tr.active = Some(ActiveLineState {
            seg_id,
            start: ctx.frame_time,
            confirmed_sig: curr_sig,
            bbox: active_bbox,
            fade: ActiveFade::None,
            last_verified_time: ctx.frame_time,
            confirmed_time: ctx.frame_time,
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
#[allow(clippy::too_many_lines)]
/// Idle state: wait for emerging glyphs, then start a segment (marking fade-ins for plateau OCR).
fn handle_idle_line(
    a_idx: usize,
    tr: &mut AnchorTracker,
    segments: &mut Vec<CandidateSeg>,
    curr_sig: RoiSignature,
    trimmed: Option<(u32, u32, GridBBox)>,
    ctx: &mut TickContext<'_>,
) -> Result<(), String> {
    let diff = diff_signatures(&tr.idle_anchor_sig, &curr_sig);
    let emerged = count_emerged_glyph_cells(&tr.idle_anchor_sig, &curr_sig);
    let onset = trimmed.is_some()
        && (emerged >= 8 || diff.is_significant_change(IDLE_MAD_THRESH, IDLE_XOR_THRESH));

    if !onset {
        retain_idle_ring_overlap(
            &mut tr.ring,
            &mut tr.ring_len,
            &mut tr.idle_anchor_sig,
            &mut tr.last_idle_time,
            curr_sig,
            ctx.frame_time,
        );
        return Ok(());
    }

    let (_tx, _tw, fallback_bbox) = trimmed.unwrap();
    let idle_clone = tr.idle_anchor_sig.clone();
    let min_start = tr.prev_seg_end.max(ctx.window.t_start);
    let recognized = ctx.recognize(tr.px_roi, &curr_sig)?;
    let active_bbox = recognized.as_ref().map_or(fallback_bbox, |r| r.bbox);
    let (_, onset_time) = locate_compensated_onset(
        &mut tr.ring,
        tr.ring_len,
        &idle_clone,
        tr.last_idle_time,
        Some(active_bbox),
        ctx.live_frame_dur,
        min_start,
    );
    begin_segment(
        a_idx,
        tr,
        segments,
        curr_sig,
        fallback_bbox,
        recognized,
        onset_time,
        ctx,
    );
    tr.ring_len = 0;
    Ok(())
}

#[allow(clippy::too_many_lines)]
/// Fade-in state: wait for the opacity ramp to plateau, then replace the provisional OCR reading.
fn handle_fading_in(
    _a_idx: usize,
    tr: &mut AnchorTracker,
    segments: &mut [CandidateSeg],
    curr_sig: RoiSignature,
    trimmed: Option<(u32, u32, GridBBox)>,
    ctx: &mut TickContext<'_>,
) -> Result<(), String> {
    let ActiveFade::In {
        last_energy,
        stable_ticks,
        started_time,
    } = tr.active.as_ref().unwrap().fade
    else {
        return Ok(());
    };
    let Some((_tx, _tw, fallback_bbox)) = trimmed else {
        if let Some(act) = tr.active.take() {
            let end = ctx.frame_time.max(act.start + 0.04);
            segments[act.seg_id].end = end;
            tr.prev_seg_end = end;
        }
        tr.idle_anchor_sig = curr_sig;
        tr.last_idle_time = ctx.frame_time;
        tr.ring_len = 0;
        return Ok(());
    };
    let energy = bbox_highpass_energy(&curr_sig, fallback_bbox);
    let ratio = if last_energy > 1e-4 {
        energy / last_energy
    } else {
        1.0
    };
    let stable = (ratio - 1.0).abs() <= FADE_IN_ENERGY_STABLE_RATIO;
    let new_stable = if stable {
        stable_ticks.saturating_add(1)
    } else {
        0
    };
    let waited = ctx.frame_time - started_time;
    let plateau = new_stable >= 1 || waited >= FADE_IN_MAX_WAIT_SEC;

    if let Some(act) = tr.active.as_ref() {
        segments[act.seg_id].end = ctx.frame_time.max(act.start + 0.04);
    }
    tr.last_active_time = ctx.frame_time;

    if plateau {
        let recognized = ctx.recognize(tr.px_roi, &curr_sig)?;
        if let Some(recognized) = recognized {
            record_reading(tr, segments, &recognized);
            let act = tr.active.as_mut().unwrap();
            let seg_start = act.start;
            segments[act.seg_id].end = ctx.frame_time.max(seg_start + 0.04);
            act.confirmed_sig = curr_sig;
            act.fade = ActiveFade::None;
            act.last_verified_time = ctx.frame_time;
            act.confirmed_time = ctx.frame_time;
        } else {
            let has_text = tr
                .active
                .as_ref()
                .is_some_and(|act| segments[act.seg_id].text.is_some());
            if !has_text {
                // Background texture triggered a fake fade-in; return to idle without emitting a cue.
                tr.active = None;
                tr.idle_anchor_sig = curr_sig;
                tr.last_idle_time = ctx.frame_time;
                tr.ring_len = 0;
                return Ok(());
            }
            let act = tr.active.as_mut().unwrap();
            act.confirmed_sig = curr_sig;
            act.fade = ActiveFade::None;
            act.last_verified_time = ctx.frame_time;
            act.confirmed_time = ctx.frame_time;
        }
    } else {
        let act = tr.active.as_mut().unwrap();
        act.bbox = fallback_bbox;
        act.fade = ActiveFade::In {
            last_energy: energy,
            stable_ticks: new_stable,
            started_time,
        };
    }
    tr.ring_len = 0;
    Ok(())
}

#[allow(clippy::too_many_lines)]
/// Fade-out state: follow decreasing opacity without starting a duplicate cue, then close at zero
/// and hand the frame ring back to idle with the last old-line frame as the background reference.
fn handle_fading_out(
    a_idx: usize,
    tr: &mut AnchorTracker,
    segments: &mut Vec<CandidateSeg>,
    curr_sig: RoiSignature,
    trimmed: Option<(u32, u32, GridBBox)>,
    ctx: &mut TickContext<'_>,
) -> Result<(), String> {
    let ActiveFade::Out {
        last_alpha,
        started_time,
    } = tr.active.as_ref().unwrap().fade
    else {
        return Ok(());
    };
    let (seg_id, start, confirmed_clone, bbox) = {
        let act = tr.active.as_ref().unwrap();
        (act.seg_id, act.start, act.confirmed_sig.clone(), act.bbox)
    };
    let fade_est = estimate_template_fade(&confirmed_clone, bbox, &curr_sig);
    let (opacity, correlation) = fade_est
        .map_or((0.0, 0.0), |est| (est.opacity.max(0.0), est.correlation));

    let line_visible =
        correlation >= FADE_MATCH_CORRELATION && opacity >= FADE_MIN_OPACITY;
    // Background motion can briefly lower the estimate; if the line recovers or is still visible
    // when the fade-out time budget expires, cancel the fade-out instead of splitting the cue.
    if line_visible
        && ((correlation >= FADE_LINE_CORRELATION
            && opacity > last_alpha + FADE_RECOVERY_OPACITY_DELTA)
            || ctx.frame_time - started_time > FADE_MAX_DURATION_SEC)
    {
        let act = tr.active.as_mut().unwrap();
        act.fade = ActiveFade::None;
        segments[seg_id].end = ctx.frame_time.max(start + 0.04);
        tr.last_active_time = ctx.frame_time;
        return Ok(());
    }

    if line_visible {
        let act = tr.active.as_mut().unwrap();
        act.fade = ActiveFade::Out {
            last_alpha: opacity,
            started_time,
        };
        segments[seg_id].end = ctx.frame_time.max(start + 0.04);
        tr.last_active_time = ctx.frame_time;
        return Ok(());
    }

    let end_time =
        estimate_fade_out_end(&mut tr.ring, tr.ring_len, &confirmed_clone, bbox)
            .unwrap_or(ctx.frame_time);
    let end_time = end_time.max(start + 0.04).min(ctx.frame_time.max(start + 0.04));
    segments[seg_id].end = end_time;
    tr.prev_seg_end = end_time;
    tr.active = None;

    if let Some((_tx, _tw, fallback_bbox)) = trimmed {
        let old_peak_energy = bbox_highpass_energy(&confirmed_clone, bbox).max(1e-4);
        let curr_energy = bbox_highpass_energy(&curr_sig, fallback_bbox);
        if curr_energy / old_peak_energy < NEW_LINE_MIN_CONTRAST_RATIO {
            // Still the faint tail of the old line; wait for idle onset to recognize a new line.
            tr.idle_anchor_sig = curr_sig;
            tr.last_idle_time = ctx.frame_time;
            tr.ring_len = 0;
            return Ok(());
        }
        let off_idx = tr.ring[..tr.ring_len]
            .iter()
            .position(|slot| slot.time >= end_time)
            .unwrap_or(tr.ring_len.saturating_sub(1));
        let recognized = ctx.recognize(tr.px_roi, &curr_sig)?;
        let active_bbox = recognized.as_ref().map_or(fallback_bbox, |r| r.bbox);
        let onset_time = locate_transition_onset(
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
            fallback_bbox,
            recognized,
            onset_time,
            ctx,
        );
    } else {
        tr.idle_anchor_sig = curr_sig;
        tr.last_idle_time = ctx.frame_time;
    }
    tr.ring_len = 0;
    Ok(())
}

/// Returns true when ring opacity history since the current template was confirmed forms a
/// monotonic decline large enough to be an ongoing fade-out rather than background-motion noise.
fn recent_opacity_fading(
    slots: &mut [RoiSlot],
    template: &RoiSignature,
    bbox: GridBBox,
    current_opacity: f32,
    confirmed_time: f64,
) -> bool {
    let mut prev: Option<f32> = None;
    let mut peak = 0.0f32;
    let mut decreases = 0u32;
    let mut samples = 0u32;
    for slot in slots {
        if slot.time + 0.001 < confirmed_time {
            continue;
        }
        let Some(est) = estimate_template_fade(template, bbox, slot.ensure_signature()) else {
            continue;
        };
        if est.correlation < FADE_MATCH_CORRELATION {
            continue;
        }
        let opacity = est.opacity.clamp(0.0, 2.0);
        samples += 1;
        peak = peak.max(opacity);
        if let Some(previous) = prev {
            if opacity > previous + FADE_TREND_STEP_EPSILON {
                return false;
            }
            if opacity < previous - FADE_TREND_STEP_EPSILON {
                decreases += 1;
            }
        }
        prev = Some(opacity);
    }
    samples > FADE_TREND_MIN_DECREASES
        && decreases >= FADE_TREND_MIN_DECREASES
        && peak - current_opacity >= FADE_TREND_MIN_DROP
}

#[allow(clippy::too_many_lines)]
/// Steady active line: verify unchanged subtitles periodically, detect fade-out, or transition.
fn handle_steady_active_line(
    a_idx: usize,
    tr: &mut AnchorTracker,
    segments: &mut Vec<CandidateSeg>,
    curr_sig: RoiSignature,
    trimmed: Option<(u32, u32, GridBBox)>,
    ctx: &mut TickContext<'_>,
) -> Result<(), String> {
    let (presence, confirmed_clone, prev_bbox, needs_text) = {
        let act = tr.active.as_ref().unwrap();
        let pres = check_active_subtitle_presence(&act.confirmed_sig, act.bbox, &curr_sig);
        let needs_text = segments[act.seg_id].text.is_none();
        (pres, act.confirmed_sig.clone(), act.bbox, needs_text)
    };
    let fade_est = estimate_template_fade(&confirmed_clone, prev_bbox, &curr_sig);
    let (tpl_opacity, tpl_correlation) = fade_est
        .map_or((0.0, 0.0), |est| (est.opacity.max(0.0), est.correlation));
    if presence.unchanged && needs_text {
        let mut accepted = false;
        if let Some((_tx, _tw, _fallback_bbox)) = trimmed {
            let recognized = ctx.recognize(tr.px_roi, &curr_sig)?;
            if let Some(recognized) = recognized {
                record_reading(tr, segments, &recognized);
                let act = tr.active.as_mut().unwrap();
                let seg_start = act.start;
                segments[act.seg_id].end = ctx.frame_time.max(seg_start + 0.04);
                act.confirmed_sig = curr_sig;
                act.fade = ActiveFade::None;
                act.last_verified_time = ctx.frame_time;
                act.confirmed_time = ctx.frame_time;
                tr.last_active_time = ctx.frame_time;
                accepted = true;
            }
        }
        if !accepted {
            let act = tr.active.as_mut().unwrap();
            segments[act.seg_id].end = ctx.frame_time.max(act.start + 0.04);
            tr.last_active_time = ctx.frame_time;
        }
        tr.ring_len = 0;
        return Ok(());
    }

    if needs_text && !presence.unchanged {
        // Unconfirmed candidate (usually background texture) did not stabilize; drop back to idle.
        let act = tr.active.take().unwrap();
        segments[act.seg_id].end = ctx.frame_time.max(act.start + 0.04);
        tr.prev_seg_end = segments[act.seg_id].end;
        tr.idle_anchor_sig = curr_sig;
        tr.last_idle_time = ctx.frame_time;
        tr.ring_len = 0;
        return Ok(());
    }

    // Proactive fade-out detection: as soon as the line's template opacity drops below
    // full plateau, keep tracking it as one fading cue instead of waiting for binary presence
    // to break (which may skip straight to a very faint frame).
    if trimmed.is_some()
        && tpl_correlation >= FADE_LINE_CORRELATION
        && tpl_opacity <= FADE_OUT_MAX_OPACITY
    {
        let act = tr.active.as_mut().unwrap();
        segments[act.seg_id].end = ctx.frame_time.max(act.start + 0.04);
        act.fade = ActiveFade::Out {
            last_alpha: tpl_opacity,
            started_time: ctx.frame_time,
        };
        tr.last_active_time = ctx.frame_time;
        return Ok(());
    }

    if presence.unchanged {
        let (seg_id, start, last_verified_time) = {
            let act = tr.active.as_ref().unwrap();
            (act.seg_id, act.start, act.last_verified_time)
        };
        let verify_due = ctx.frame_time - last_verified_time >= MAX_UNVERIFIED_SPAN_SEC;
        if !verify_due {
            segments[seg_id].end = ctx.frame_time.max(start + 0.04);
            tr.last_active_time = ctx.frame_time;
            return Ok(());
        }

        let mut handled = false;
        if let Some((_tx, _tw, _fallback_bbox)) = trimmed
            && let Some(recognized) = ctx.recognize(tr.px_roi, &curr_sig)?
        {
            let existing_text = segments[seg_id]
                .text
                .as_ref()
                .map(|r| r.text.clone())
                .unwrap_or_default();
            let same_key =
                canonical_text_key(&existing_text) == canonical_text_key(&recognized.text);
            record_reading(tr, segments, &recognized);
            let act = tr.active.as_mut().unwrap();
            act.last_verified_time = ctx.frame_time;
            if same_key {
                act.confirmed_sig = curr_sig;
                act.confirmed_time = ctx.frame_time;
                tr.ring_len = 0;
            }
            segments[seg_id].end = ctx.frame_time.max(start + 0.04);
            tr.last_active_time = ctx.frame_time;
            handled = true;
        }
        if !handled {
            let act = tr.active.as_mut().unwrap();
            act.last_verified_time = ctx.frame_time;
            segments[seg_id].end = ctx.frame_time.max(start + 0.04);
            tr.last_active_time = ctx.frame_time;
        }
        return Ok(());
    }

    if trimmed.is_some()
        && tpl_correlation >= FADE_MATCH_CORRELATION
        && tpl_opacity >= FADE_MIN_OPACITY
    {
        let confirmed_time = tr.active.as_ref().unwrap().confirmed_time;
        if tpl_opacity <= FADE_OUT_MAX_OPACITY
            && recent_opacity_fading(
                &mut tr.ring[..tr.ring_len],
                &confirmed_clone,
                prev_bbox,
                tpl_opacity,
                confirmed_time,
            )
        {
            let act = tr.active.as_mut().unwrap();
            segments[act.seg_id].end = ctx.frame_time.max(act.start + 0.04);
            act.fade = ActiveFade::Out {
                last_alpha: tpl_opacity,
                started_time: ctx.frame_time,
            };
            tr.last_active_time = ctx.frame_time;
            return Ok(());
        }
        // The binary presence check flickered on moving background but the template still matches:
        // keep the line and refresh its reference signature for subsequent checks.
        let act = tr.active.as_mut().unwrap();
        act.confirmed_sig = curr_sig;
        act.confirmed_time = ctx.frame_time;
        segments[act.seg_id].end = ctx.frame_time.max(act.start + 0.04);
        tr.last_active_time = ctx.frame_time;
        return Ok(());
    }

    // Subtitle disappeared or changed -> locate compensated offset, and if a new subtitle
    // appeared later in the same window, independently locate its onset.
    let prev_act = tr.active.take().unwrap();
    let (off_idx, off_time) = locate_compensated_offset(
        &mut tr.ring,
        tr.ring_len,
        &confirmed_clone,
        tr.last_active_time,
        prev_bbox,
        ctx.live_frame_dur,
        prev_act.start + 0.04,
    );
    segments[prev_act.seg_id].end = off_time;
    tr.prev_seg_end = off_time;

    if let Some((_tx, _tw, fallback_bbox)) = trimmed {
        let recognized = ctx.recognize(tr.px_roi, &curr_sig)?;
        let active_bbox = recognized.as_ref().map_or(fallback_bbox, |r| r.bbox);
        let onset_time = locate_transition_onset(
            &mut tr.ring,
            tr.ring_len,
            off_idx,
            off_time,
            &curr_sig,
            active_bbox,
            ctx.live_frame_dur,
        );
        begin_segment(
            a_idx,
            tr,
            segments,
            curr_sig,
            fallback_bbox,
            recognized,
            onset_time,
            ctx,
        );
    } else {
        tr.idle_anchor_sig = curr_sig;
        tr.last_idle_time = ctx.frame_time;
    }
    tr.ring_len = 0;
    Ok(())
}

pub(super) fn process_anchor_tick(
    a_idx: usize,
    tr: &mut AnchorTracker,
    segments: &mut Vec<CandidateSeg>,
    curr_sig: RoiSignature,
    trimmed: Option<(u32, u32, GridBBox)>,
    ctx: &mut TickContext<'_>,
) -> Result<(), String> {
    if !tr.has_anchor {
        return handle_initial_anchor(a_idx, tr, segments, curr_sig, trimmed, ctx);
    }
    let Some(phase) = tr.active.as_ref().map(|act| act.fade) else {
        return handle_idle_line(a_idx, tr, segments, curr_sig, trimmed, ctx);
    };
    match phase {
        ActiveFade::In { .. } => {
            handle_fading_in(a_idx, tr, segments, curr_sig, trimmed, ctx)
        }
        ActiveFade::Out { .. } => {
            handle_fading_out(a_idx, tr, segments, curr_sig, trimmed, ctx)
        }
        ActiveFade::None => {
            handle_steady_active_line(a_idx, tr, segments, curr_sig, trimmed, ctx)
        }
    }
}

