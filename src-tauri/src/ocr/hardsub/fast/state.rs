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
    },
};

use super::super::{
    IDLE_MAD_THRESH, IDLE_XOR_THRESH, MAX_UNVERIFIED_SPAN_SEC, RoiSlot, ScanWindow,
};
use super::super::tracking::{
    FADE_MIN_OPACITY, FADE_OUT_ENTER_MIN_OPACITY, FADE_OUT_MAX_OPACITY, detect_fade_in_ramp,
    estimate_fade_out_end, estimate_local_onset_progress, locate_compensated_offset,
    locate_compensated_onset, locate_transition_onset, retain_idle_ring_overlap,
};
use super::roi_ocr::{
    CachedOcrOutput, RecognizedFrame, report_frame_detections, recognize_frame_roi,
};

const FADE_IN_ENERGY_STABLE_RATIO: f32 = 0.08;
const FADE_IN_MAX_WAIT_SEC: f64 = 1.5;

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
pub(super) struct ActiveLineState {
    pub(super) seg_id: usize,
    pub(super) start: f64,
    confirmed_sig: RoiSignature,
    bbox: GridBBox,
    fade: ActiveFade,
    last_verified_time: f64,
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
#[allow(clippy::too_many_arguments)]
fn begin_segment(
    a_idx: usize,
    tr: &mut AnchorTracker,
    segments: &mut Vec<CandidateSeg>,
    curr_sig: RoiSignature,
    fallback_bbox: GridBBox,
    recognized: Option<RecognizedFrame>,
    onset_time: f64,
    fade_in: bool,
    energy_bbox: GridBBox,
    ctx: &mut TickContext<'_>,
) {
    let active_bbox = recognized.as_ref().map_or(fallback_bbox, |r| r.bbox);
    let last_energy = if fade_in {
        bbox_highpass_energy(&curr_sig, energy_bbox)
    } else {
        0.0
    };
    let seg_id = segments.len();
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
        fade: if fade_in {
            ActiveFade::In {
                last_energy,
                stable_ticks: 0,
                started_time: ctx.frame_time,
            }
        } else {
            ActiveFade::None
        },
        last_verified_time: ctx.frame_time,
    });
}

/// Verification-time guard: ignore minor OCR jitter (punctuation/spaces or one bad word) but
/// split when the recognized text length or horizontal footprint changed substantially.
fn looks_like_different_subtitle(
    existing_text: &str,
    recognized: &RecognizedFrame,
    prev_bbox: GridBBox,
    new_bbox: GridBBox,
) -> bool {
    let old_key = canonical_text_key(existing_text);
    let new_key = canonical_text_key(&recognized.text);
    if old_key == new_key {
        return false;
    }
    let old_len = old_key.chars().count().max(1) as f32;
    let new_len = new_key.chars().count().max(1) as f32;
    let length_ratio = new_len / old_len;
    if length_ratio >= 1.25 || length_ratio <= 0.8 {
        return true;
    }
    let old_w = (prev_bbox.gx1.saturating_sub(prev_bbox.gx0)).max(1) as f32;
    let new_w = (new_bbox.gx1.saturating_sub(new_bbox.gx0)).max(1) as f32;
    let width_ratio = new_w / old_w;
    width_ratio >= 1.25 || width_ratio <= 0.8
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
        });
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
    let fade_in = detect_fade_in_ramp(&mut tr.ring, tr.ring_len, &idle_clone, fallback_bbox);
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
        fade_in,
        fallback_bbox,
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
        let act = tr.active.as_mut().unwrap();
        if let Some(recognized) = recognized {
            let active_bbox = recognized.bbox;
            segments[act.seg_id].text = Some(recognized);
            segments[act.seg_id].end = ctx.frame_time.max(act.start + 0.04);
            act.bbox = active_bbox;
        }
        act.confirmed_sig = curr_sig;
        act.fade = ActiveFade::None;
        act.last_verified_time = ctx.frame_time;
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
/// Fade-out state: follow decreasing opacity without starting a duplicate cue, then close at zero.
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
    let idle_clone = tr.idle_anchor_sig.clone();
    let fade_alpha = estimate_local_onset_progress(
        &idle_clone,
        &confirmed_clone,
        bbox,
        &curr_sig,
    )
    .unwrap_or(0.0);
    let decreasing = fade_alpha < last_alpha - 0.015;
    let still_fading = fade_alpha >= FADE_MIN_OPACITY
        && decreasing
        && ctx.frame_time - started_time <= 2.5;
    if still_fading {
        let act = tr.active.as_mut().unwrap();
        act.fade = ActiveFade::Out {
            last_alpha: fade_alpha,
            started_time,
        };
        segments[seg_id].end = ctx.frame_time.max(start + 0.04);
        tr.last_active_time = ctx.frame_time;
        return Ok(());
    }

    let end_time = estimate_fade_out_end(
        &mut tr.ring,
        tr.ring_len,
        &idle_clone,
        &confirmed_clone,
        bbox,
    )
    .unwrap_or(ctx.frame_time);
    let end_time = end_time.max(start + 0.04).min(ctx.frame_time.max(start + 0.04));
    segments[seg_id].end = end_time;
    tr.prev_seg_end = end_time;
    tr.active = None;

    if let Some((_tx, _tw, fallback_bbox)) = trimmed {
        let off_idx = tr.ring[..tr.ring_len]
            .iter()
            .position(|slot| slot.time >= end_time)
            .unwrap_or(tr.ring_len.saturating_sub(1));
        let off_sig = tr.ring[off_idx].ensure_signature().clone();
        let sub_count = tr.ring_len.saturating_sub(off_idx);
        let fade_in = sub_count >= 4
            && detect_fade_in_ramp(&mut tr.ring[off_idx..], sub_count, &off_sig, fallback_bbox);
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
            fade_in,
            fallback_bbox,
            ctx,
        );
    } else {
        tr.idle_anchor_sig = curr_sig;
        tr.last_idle_time = ctx.frame_time;
    }
    tr.ring_len = 0;
    Ok(())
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
    let fade_alpha = estimate_local_onset_progress(
        &tr.idle_anchor_sig,
        &confirmed_clone,
        prev_bbox,
        &curr_sig,
    )
    .unwrap_or(1.0);

    if presence.unchanged && needs_text {
        let mut accepted = false;
        if let Some((_tx, _tw, _fallback_bbox)) = trimmed {
            let recognized = ctx.recognize(tr.px_roi, &curr_sig)?;
            if let Some(recognized) = recognized {
                let active_bbox = recognized.bbox;
                let act = tr.active.as_mut().unwrap();
                let seg_start = act.start;
                segments[act.seg_id].text = Some(recognized);
                segments[act.seg_id].end = ctx.frame_time.max(seg_start + 0.04);
                act.confirmed_sig = curr_sig;
                act.bbox = active_bbox;
                act.fade = ActiveFade::None;
                act.last_verified_time = ctx.frame_time;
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
                let same_key = canonical_text_key(&existing_text)
                    == canonical_text_key(&recognized.text);
                if same_key {
                    if recognized.text.chars().count() > existing_text.chars().count() {
                        let bbox = recognized.bbox;
                        segments[seg_id].text = Some(recognized);
                        tr.active.as_mut().unwrap().bbox = bbox;
                    }
                    let act = tr.active.as_mut().unwrap();
                    act.confirmed_sig = curr_sig;
                    act.last_verified_time = ctx.frame_time;
                    segments[seg_id].end = ctx.frame_time.max(start + 0.04);
                    tr.last_active_time = ctx.frame_time;
                    tr.ring_len = 0;
                    handled = true;
                } else if looks_like_different_subtitle(
                    &existing_text,
                    &recognized,
                    prev_bbox,
                    recognized.bbox,
                ) {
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
                    let active_bbox = recognized.bbox;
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
                        active_bbox,
                        Some(recognized),
                        onset_time,
                        false,
                        active_bbox,
                        ctx,
                    );
                    tr.ring_len = 0;
                    handled = true;
                } else {
                    // Same visual line with OCR jitter; keep the stable reading and retry later.
                    let act = tr.active.as_mut().unwrap();
                    act.last_verified_time = ctx.frame_time;
                    segments[seg_id].end = ctx.frame_time.max(start + 0.04);
                    tr.last_active_time = ctx.frame_time;
                    handled = true;
                }
        }
        if !handled {
            let act = tr.active.as_mut().unwrap();
            act.last_verified_time = ctx.frame_time;
            segments[seg_id].end = ctx.frame_time.max(start + 0.04);
            tr.last_active_time = ctx.frame_time;
        }
        return Ok(());
    }

    let fade_out_match = !needs_text
        && trimmed.is_some()
        && (FADE_OUT_ENTER_MIN_OPACITY..=FADE_OUT_MAX_OPACITY).contains(&fade_alpha);
    if fade_out_match {
        let act = tr.active.as_mut().unwrap();
        segments[act.seg_id].end = ctx.frame_time.max(act.start + 0.04);
        act.fade = ActiveFade::Out {
            last_alpha: fade_alpha,
            started_time: ctx.frame_time,
        };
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
        let off_sig = if off_idx < tr.ring_len {
            tr.ring[off_idx].ensure_signature().clone()
        } else {
            curr_sig.clone()
        };
        let sub_count = tr.ring_len.saturating_sub(off_idx);
        let fade_in = sub_count >= 4
            && detect_fade_in_ramp(&mut tr.ring[off_idx..], sub_count, &off_sig, fallback_bbox);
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
            fade_in,
            fallback_bbox,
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

