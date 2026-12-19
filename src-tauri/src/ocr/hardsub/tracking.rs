use ffmpeg::{codec, decoder};
use log::info;

use crate::media::{accel, demux};
use crate::ocr::preprocess::{
    GridBBox, RoiSignature, check_active_subtitle_presence, count_emerged_glyph_cells,
    diff_signatures,
};

use super::{IDLE_MAD_THRESH, IDLE_OVERLAP_SLOTS, IDLE_XOR_THRESH, RoiSlot};

/// Binary-searches `slots[..count]` while an active subtitle is tracked to pinpoint the exact
/// millisecond frame where the confirmed subtitle inside `bbox` vanished or mutated.
pub(super) fn binary_search_active_change_slot(
    slots: &mut [RoiSlot],
    count: usize,
    confirmed_sig: &RoiSignature,
    bbox: GridBBox,
) -> usize {
    if count <= 1 {
        return 0;
    }

    let end_sig = slots[count - 1].ensure_signature().clone();
    let end_presence = check_active_subtitle_presence(confirmed_sig, bbox, &end_sig);
    let cut_score = if end_presence.unchanged {
        0.58
    } else {
        (0.5 * (0.82 + end_presence.presence_score)).clamp(0.42, 0.58)
    };

    let mut lo = 0usize;
    let mut hi = count - 1;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mid_sig = slots[mid].ensure_signature();
        let mid_pres = check_active_subtitle_presence(confirmed_sig, bbox, mid_sig);
        let changed = !mid_pres.unchanged || mid_pres.presence_score < cut_score;
        if changed {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

/// Continuous `[0.0, 1.0]` estimator of how much of the confirmed subtitle inside `bbox` (`full_sig`)
/// has already materialized in `candidate` relative to `idle_anchor`:
/// - Combines a 2D patch-correlated least-squares luminance projection (linearly sensitive down to
///   ~15% fade-in opacity, long before binary glyph thresholds fire at ~65% opacity!) with
///   `idle_anchor`-independent outlined-glyph presence (for simultaneous scene-cut subtitle entries).
pub(super) fn estimate_local_onset_progress(
    idle_anchor: &RoiSignature,
    full_sig: &RoiSignature,
    bbox: GridBBox,
    candidate: &RoiSignature,
) -> Option<f32> {
    let gw = full_sig.grid_w as usize;
    let gh = full_sig.grid_h as usize;
    if gw == 0
        || full_sig.grid_w != candidate.grid_w
        || full_sig.grid_h != candidate.grid_h
        || full_sig.luma.len() != candidate.luma.len()
    {
        return None;
    }

    // 1. Scene-cut-resilient binary glyph/stroke presence normalized against `idle_anchor`
    let s_peak = check_active_subtitle_presence(full_sig, bbox, full_sig).presence_score;
    let s_idle = if idle_anchor.grid_w == full_sig.grid_w && idle_anchor.grid_h == full_sig.grid_h {
        check_active_subtitle_presence(full_sig, bbox, idle_anchor).presence_score
    } else {
        0.0
    };
    let binary_alpha = if s_peak > s_idle + 0.16 {
        let s_cand = check_active_subtitle_presence(full_sig, bbox, candidate).presence_score;
        ((s_cand - s_idle) / (s_peak - s_idle)).clamp(0.0, 1.0)
    } else {
        0.0
    };

    // 2. Continuous 2D luminance subspace projection `alpha = <L_cand - L_idle, L_full - L_idle> / ||L_full - L_idle||^2`
    //    gated by 2D patch cosine correlation so uncorrelated background motion never triggers!
    let mut luma_alpha = 0.0f32;
    if idle_anchor.grid_w == full_sig.grid_w
        && idle_anchor.grid_h == full_sig.grid_h
        && idle_anchor.luma.len() == full_sig.luma.len()
    {
        let x0 = (bbox.gx0 as usize).min(gw);
        let y0 = (bbox.gy0 as usize).min(gh);
        let x1 = (bbox.gx1 as usize).clamp(x0, gw);
        let y1 = (bbox.gy1 as usize).clamp(y0, gh);

        let mut dot: i64 = 0;
        let mut full_sq: i64 = 0;
        let mut cand_bbox_sq: i64 = 0;
        let mut active_cells = 0usize;

        for y in y0..y1 {
            let row = y * gw;
            for x in x0..x1 {
                let idx = row + x;
                let li = i64::from(idle_anchor.luma[idx]);
                let lc = i64::from(candidate.luma[idx]);
                let dc = lc - li;
                cand_bbox_sq += dc * dc;

                if full_sig.glyph_mask[idx] != 0 || full_sig.stroke_mask[idx] != 0 {
                    let lf = i64::from(full_sig.luma[idx]);
                    let df = lf - li;
                    if df.abs() >= 18 {
                        dot += dc * df;
                        full_sq += df * df;
                        active_cells += 1;
                    }
                }
            }
        }

        if active_cells >= 6 && full_sq > 0 && dot > 0 && cand_bbox_sq > 0 {
            let denom_corr = ((full_sq as f64) * (cand_bbox_sq as f64)).sqrt();
            let cosine_corr = (dot as f64) / denom_corr.max(1.0);
            if cosine_corr >= 0.45 {
                luma_alpha = ((dot as f64) / (full_sq as f64)).clamp(0.0, 1.0) as f32;
            }
        }
    }

    if s_peak <= s_idle + 0.16 && luma_alpha == 0.0 {
        // Confirm whether `full_sig` itself actually had enough contrast over `idle_anchor`
        let self_check_ok = idle_anchor.grid_w == full_sig.grid_w
            && idle_anchor.luma.len() == full_sig.luma.len()
            && count_emerged_glyph_cells(idle_anchor, full_sig) >= 4;
        if !self_check_ok {
            return None;
        }
    }

    Some(luma_alpha.max(binary_alpha))
}

/// Binary-searches `slots[..count]` during idle (no active subtitle) scanning to pinpoint the
/// earliest frame where the newly detected subtitle (`target_bbox` in `slots[count - 1]`) began
/// appearing relative to `idle_anchor`, immune to unrelated background motion outside `target_bbox`.
pub(super) fn binary_search_idle_onset_slot(
    slots: &mut [RoiSlot],
    count: usize,
    idle_anchor: &RoiSignature,
    target_bbox: Option<GridBBox>,
) -> usize {
    if count <= 1 {
        return 0;
    }

    let curr_sig = slots[count - 1].ensure_signature().clone();

    if let Some(bbox) = target_bbox
        && let Some(peak_prog) =
            estimate_local_onset_progress(idle_anchor, &curr_sig, bbox, &curr_sig)
        && peak_prog >= 0.50
    {
        // Trigger as soon as continuous local glyph opacity reaches 18% of full contrast
        let onset_cut = (0.18 * peak_prog).clamp(0.14, 0.35);
        let mut lo = 0usize;
        let mut hi = count - 1;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mid_sig = slots[mid].ensure_signature();
            let mid_prog =
                estimate_local_onset_progress(idle_anchor, &curr_sig, bbox, mid_sig).unwrap_or(0.0);
            if mid_prog >= onset_cut {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        return lo;
    }

    let total_emerged = count_emerged_glyph_cells(idle_anchor, &curr_sig);
    let glyph_thresh = (total_emerged / 3).clamp(4, 10);

    let mut lo = 0usize;
    let mut hi = count - 1;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mid_sig = slots[mid].ensure_signature();
        let emerged = count_emerged_glyph_cells(idle_anchor, mid_sig);
        let dist_idle = diff_signatures(idle_anchor, mid_sig);
        let dist_curr = diff_signatures(&curr_sig, mid_sig);

        let onset_started = emerged >= glyph_thresh
            || (dist_idle.is_significant_change(IDLE_MAD_THRESH, IDLE_XOR_THRESH)
                && dist_curr.stroke_xor <= dist_idle.stroke_xor + 0.008);

        if onset_started {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

pub(super) const FADE_MIN_OPACITY: f32 = 0.02;
pub(super) const FADE_OUT_ENTER_MIN_OPACITY: f32 = 0.12;
pub(super) const FADE_OUT_MAX_OPACITY: f32 = 0.85;

/// Detects a multi-frame opacity ramp at onset rather than a hard cut. Slots must still contain the
/// pre-onset idle anchor and the rising fade frames.
pub(super) fn detect_fade_in_ramp(
    slots: &mut [RoiSlot],
    count: usize,
    idle_anchor: &RoiSignature,
    target_bbox: GridBBox,
) -> bool {
    if count < 4 {
        return false;
    }
    let curr_sig = slots[count - 1].ensure_signature().clone();
    let mut started = false;
    let mut first_progress = 0.0f32;
    let mut peak_progress = 0.0f32;
    let mut prev_progress = 0.0f32;
    let mut rising_steps = 0u32;
    for slot in slots.iter_mut().take(count) {
        let progress = {
            let sig = slot.ensure_signature();
            estimate_local_onset_progress(idle_anchor, &curr_sig, target_bbox, sig).unwrap_or(0.0)
        };
        if !started {
            if progress >= 0.10 {
                started = true;
                first_progress = progress;
                peak_progress = progress;
                prev_progress = progress;
            }
            continue;
        }
        if progress > prev_progress + 0.025 {
            rising_steps += 1;
        }
        prev_progress = prev_progress.max(progress);
        peak_progress = peak_progress.max(progress);
    }
    started && rising_steps >= 2 && peak_progress >= 0.75 && peak_progress - first_progress >= 0.10
}

/// Locates the compensated end of a fade-out by finding the last ring frame that still matches the
/// full-opacity template and interpolating the opacity ramp to zero before the first non-matching
/// frame.
pub(super) fn estimate_fade_out_end(
    slots: &mut [RoiSlot],
    count: usize,
    idle_anchor: &RoiSignature,
    template: &RoiSignature,
    bbox: GridBBox,
) -> Option<f64> {
    if count < 2 {
        return None;
    }
    let mut samples: Vec<(f64, f32)> = Vec::with_capacity(count);
    for slot in slots.iter_mut().take(count) {
        let time = slot.time;
        let opacity = estimate_local_onset_progress(
            idle_anchor,
            template,
            bbox,
            slot.ensure_signature(),
        )
        .unwrap_or(0.0)
        .max(0.0);
        samples.push((time, opacity));
    }
    let max_alpha = samples.iter().map(|(_, a)| *a).fold(0.0f32, f32::max);
    let floor_alpha = samples.iter().map(|(_, a)| *a).fold(f32::INFINITY, f32::min);
    if !floor_alpha.is_finite() || max_alpha - floor_alpha < 0.03 {
        return None;
    }
    // Estimate the zero (background-floor) crossing at ~8% of the fade range.
    let threshold = floor_alpha + 0.08 * (max_alpha - floor_alpha);
    let last_above = samples
        .iter()
        .rposition(|(_, opacity)| *opacity >= threshold)?;
    let (t_last, a_last) = samples[last_above];
    let (t_next, a_next) = *samples.get(last_above + 1)?;
    let dt = (t_next - t_last).max(0.0);
    if dt <= f64::EPSILON {
        return Some(t_last);
    }
    if a_last > a_next {
        let frac = f64::from(((a_last - threshold) / (a_last - a_next)).clamp(0.0, 1.0));
        Some((t_last + frac * dt).clamp(t_last, t_next))
    } else {
        Some(0.5 * (t_last + t_next))
    }
}

/// Locates a new subtitle's onset when an active subtitle disappears or changes.
///
/// If the new subtitle is already present at `off_idx` (the first frame where the old subtitle is
/// no longer intact), the transition is a direct replacement and `off_time` is already the correct
/// onset boundary. Otherwise `off_idx` is a genuine idle/blank frame and is used as the idle anchor
/// for onset search over `slots[off_idx..]`.
pub(super) fn locate_transition_onset(
    slots: &mut [RoiSlot],
    count: usize,
    off_idx: usize,
    off_time: f64,
    new_confirmed_sig: &RoiSignature,
    new_bbox: GridBBox,
    frame_dur: f64,
) -> f64 {
    if off_idx >= count || off_idx + 1 >= count {
        return off_time;
    }
    let off_sig = slots[off_idx].ensure_signature().clone();
    let new_presence =
        check_active_subtitle_presence(new_confirmed_sig, new_bbox, &off_sig);
    if new_presence.unchanged || new_presence.presence_score >= 0.50 {
        return off_time;
    }

    let off_time_at_slot = slots[off_idx].time;
    let (_, new_start) = locate_compensated_onset(
        &mut slots[off_idx..],
        count - off_idx,
        &off_sig,
        off_time_at_slot,
        Some(new_bbox),
        frame_dur,
        off_time,
    );
    new_start
}

/// Estimates and subtracts causal onset detection delay `(t_raw - t_true)` without extra OCR calls:
/// 1. Sub-interval sampling & frame-burn quantization compensation inside `(t_last_absent, t_first_present]`
///    (aligns to the unbiased half-frame midpoint `(t0 + t1)/2`, matching Aegisub frame-timing convention
///    and ensuring `entry.start <= frame.time` in `subtle`'s `SubtitleRenderer`).
/// 2. Multi-frame fade-in ramp slope back-extrapolation when consecutive ring slots exhibit a rising
///    continuous opacity ramp, recovering the sub-threshold `0%`-opacity fade start.
pub(super) fn locate_compensated_onset(
    slots: &mut [RoiSlot],
    count: usize,
    idle_anchor: &RoiSignature,
    last_idle_time: f64,
    target_bbox: Option<GridBBox>,
    frame_dur: f64,
    min_allowed_time: f64,
) -> (usize, f64) {
    if count == 0 {
        return (0, min_allowed_time.max(0.0));
    }

    let split_idx = binary_search_idle_onset_slot(slots, count, idle_anchor, target_bbox);
    let raw_t1 = slots[split_idx].time;
    let eff_fd = frame_dur.clamp(0.008, 0.085);

    let has_valid_t0 = split_idx > 0 || (last_idle_time.is_finite() && last_idle_time < raw_t1);
    let t0 = if split_idx > 0 {
        slots[split_idx - 1].time
    } else if has_valid_t0 {
        last_idle_time
    } else {
        (raw_t1 - eff_fd).max(min_allowed_time)
    };
    let gap = (raw_t1 - t0).max(0.0);

    // Measure continuous local opacity `r1` at `split_idx` and detect rising fade-in ramps over
    // multiple ring slots (including slow fades whose per-frame delta is small).
    let (r1, fade_extra) = if let Some(bbox) = target_bbox {
        let curr_sig = slots[count - 1].ensure_signature().clone();
        let norm_r1 = {
            let sig1 = slots[split_idx].ensure_signature();
            estimate_local_onset_progress(idle_anchor, &curr_sig, bbox, sig1).unwrap_or(1.0)
        };

        let ramp_back = if norm_r1 < 0.76 {
            let mut ramp_end_time = raw_t1;
            let mut ramp_end_prog = norm_r1;
            for slot in &mut slots[split_idx + 1..count] {
                let slot_time = slot.time;
                let progress = {
                    let sig = slot.ensure_signature();
                    estimate_local_onset_progress(idle_anchor, &curr_sig, bbox, sig).unwrap_or(0.0)
                };
                if progress > ramp_end_prog + 0.02 {
                    ramp_end_time = slot_time;
                    ramp_end_prog = progress;
                    if progress >= 0.92 {
                        break;
                    }
                }
            }
            if ramp_end_time > raw_t1 {
                let dt = ramp_end_time - raw_t1;
                let dp = f64::from(ramp_end_prog - norm_r1);
                if dt > 0.004 && dp >= 0.05 {
                    let slope = dp / dt;
                    if slope > 0.05 {
                        f64::from(norm_r1) / slope
                    } else {
                        0.0
                    }
                } else {
                    0.0
                }
            } else {
                0.0
            }
        } else {
            0.0
        };
        (f64::from(norm_r1), ramp_back)
    } else {
        (1.0, 0.0)
    };

    let compensated = if fade_extra > 0.004 {
        // Multi-frame fade-in: back-extrapolate past sub-threshold faint first frame(s)
        let max_shift = (split_idx as f64 + 2.0) * eff_fd + (gap - eff_fd).max(0.0);
        let shift = (fade_extra + 0.35 * eff_fd).min(max_shift);
        (raw_t1 - shift).max(min_allowed_time)
    } else {
        // Hard-cut onset: compensate half-frame burn-in quantization + any skipped-frame ring gap,
        // clamped strictly after `t0` so the subtitle never leaks onto the preceding empty frame!
        let skipped_gap = (gap - eff_fd).max(0.0);
        let shift = 0.5 * eff_fd.min(gap.max(eff_fd)) + (0.35 + 0.30 * r1) * skipped_gap;
        let floor_t = if has_valid_t0 {
            (t0 + 0.002).max(min_allowed_time)
        } else {
            min_allowed_time
        };
        (raw_t1 - shift).max(floor_t)
    };

    (split_idx, compensated.min(raw_t1).max(0.0))
}

/// Locates the exact active-subtitle disappearance slot and removes right-endpoint sampling bias
/// so `entry.end` sits cleanly in `(t_last_present, t_first_absent]`.
pub(super) fn locate_compensated_offset(
    slots: &mut [RoiSlot],
    count: usize,
    confirmed_sig: &RoiSignature,
    last_active_time: f64,
    bbox: GridBBox,
    frame_dur: f64,
    min_allowed_time: f64,
) -> (usize, f64) {
    if count == 0 {
        return (0, min_allowed_time.max(0.0));
    }

    let split_idx = binary_search_active_change_slot(slots, count, confirmed_sig, bbox);
    let raw_t1 = slots[split_idx].time;
    let eff_fd = frame_dur.clamp(0.008, 0.085);

    let has_valid_t0 = split_idx > 0 || (last_active_time.is_finite() && last_active_time < raw_t1);
    if !has_valid_t0 {
        return (split_idx, raw_t1.max(min_allowed_time));
    }

    let t0 = if split_idx > 0 {
        slots[split_idx - 1].time
    } else {
        last_active_time
    };
    let gap = (raw_t1 - t0).clamp(0.0, 4.0 * eff_fd);
    let compensated = (raw_t1 - 0.5 * gap).max(t0 + 0.002).max(min_allowed_time);
    (split_idx, compensated.min(raw_t1))
}

/// Retains a small zero-copy sliding tail (`IDLE_OVERLAP_SLOTS - 1` frames) across idle coarse steps
/// while anchoring `idle_anchor_sig` ~130ms behind the boundary so incipient fade-ins aren't swallowed.
pub(super) fn retain_idle_ring_overlap(
    ring: &mut [RoiSlot],
    ring_len: &mut usize,
    idle_anchor_sig: &mut RoiSignature,
    last_idle_time: &mut f64,
    curr_sig: RoiSignature,
    frame_time: f64,
) {
    let n = *ring_len;
    if n > IDLE_OVERLAP_SLOTS {
        let anchor_idx = n - IDLE_OVERLAP_SLOTS;
        *idle_anchor_sig = ring[anchor_idx].ensure_signature().clone();
        *last_idle_time = ring[anchor_idx].time;
        let keep = IDLE_OVERLAP_SLOTS - 1;
        let start = anchor_idx + 1;
        for i in 0..keep {
            ring.swap(i, start + i);
        }
        *ring_len = keep;
    } else {
        *idle_anchor_sig = curr_sig;
        *last_idle_time = frame_time;
        *ring_len = 0;
    }
}

pub(super) fn stream_nominal_frame_duration(stream: &ffmpeg::Stream<'_>) -> f64 {
    for r in [stream.avg_frame_rate(), stream.rate()] {
        let num = f64::from(r.numerator());
        let den = f64::from(r.denominator());
        if num > 1.0 && den > 0.0 {
            let dur = den / num;
            if (0.005..=0.125).contains(&dur) {
                return dur;
            }
        }
    }
    1.0 / 24.0
}

pub(super) fn open_capped_video_decoder(
    demuxer: &demux::Demuxer,
    video_stream_index: i32,
) -> Result<
    (
        demux::StreamInfo,
        codec::decoder::Video,
        Option<accel::HardwareDecoder>,
        f64,
    ),
    String,
> {
    let index_opt = (video_stream_index >= 0).then_some(video_stream_index as usize);
    let (stream_info, stream) = match index_opt {
        Some(i) => demuxer.get_stream_from_index(i),
        None => demuxer.get_stream_from_kind(demux::StreamKind::Video),
    }
    .map_err(|e| format!("未找到可用的视频轨道：{e}"))?;
    let nominal_frame_dur = stream_nominal_frame_duration(&stream);

    let codec = decoder::find(stream.parameters().id())
        .ok_or_else(|| format!("不支持的视频编码格式：{:?}", stream.parameters().id()))?;

    let mut decoder_ctx = codec::Context::new_with_codec(codec).decoder();
    let accel_name = if cfg!(windows) {
        "d3d11va"
    } else if cfg!(target_os = "macos") {
        "videotoolbox"
    } else {
        ""
    };

    let hw_accel = if !accel_name.is_empty()
        && accel::HardwareDecoder::available_types()
            .iter()
            .any(|x| x == accel_name)
    {
        accel::HardwareDecoder::create(accel_name, &mut decoder_ctx).ok()
    } else {
        None
    };

    let capped_threads = if hw_accel.is_some() {
        num_cpus::get().clamp(1, 3)
    } else {
        (num_cpus::get() * 3 / 4).clamp(2, 8)
    };
    decoder_ctx.set_threading(codec::threading::Config {
        kind: codec::threading::Type::Frame,
        count: capped_threads,
    });

    decoder_ctx
        .set_parameters(stream.parameters())
        .map_err(|e| format!("配置视频解码参数失败：{e}"))?;
    let video_dec = decoder_ctx
        .video()
        .map_err(|e| format!("打开视频解码器失败：{e}"))?;

    info!(
        "hardsub: opened video decoder stream={} size={}x{} threads={} hwaccel={} fps={:.3}",
        stream_info.index(),
        video_dec.width(),
        video_dec.height(),
        capped_threads,
        hw_accel.is_some(),
        1.0 / nominal_frame_dur.max(0.001)
    );

    Ok((stream_info, video_dec, hw_accel, nominal_frame_dur))
}
