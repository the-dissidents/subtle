use super::anchors::*;
use super::tracking::*;
use super::*;
use crate::ocr::preprocess::{GrayBuffer, GridBBox, compute_signature};
use crate::ocr::resolve_time_range;

fn make_textured_slot(time: f64, with_short_sub: bool) -> RoiSlot {
    let mut gray = GrayBuffer::default();
    gray.resize_fill(320, 96, 55);
    for y in 10..86 {
        for x in (8..72).chain(248..312) {
            gray.data[y * 320 + x] = if (x / 4 + y / 4) % 2 == 0 { 225 } else { 22 };
        }
    }
    if with_short_sub {
        for y in 36..62 {
            for x in 132..188 {
                let gx = (x - 132) % 18;
                if (2..15).contains(&gx) {
                    let outline = y <= 37 || y >= 60 || gx <= 3 || gx >= 13;
                    gray.data[y * 320 + x] = if outline { 12 } else { 245 };
                }
            }
        }
    }
    RoiSlot {
        time,
        gray,
        sig: RoiSignature::default(),
        has_sig: false,
    }
}

#[test]
fn onset_and_end_pinpoint_frames_on_textured_background() {
    let mut onset_slots: Vec<RoiSlot> = (0..10)
        .map(|i| make_textured_slot(1.0 + f64::from(i) * 0.040, i >= 6))
        .collect();

    let mut idle_anchor = RoiSignature::default();
    compute_signature(&make_textured_slot(0.960, false).gray, &mut idle_anchor);

    let mut confirmed_sig = RoiSignature::default();
    compute_signature(&make_textured_slot(1.960, true).gray, &mut confirmed_sig);
    let bbox = GridBBox {
        gx0: 65,
        gy0: 17,
        gx1: 95,
        gy1: 32,
    };

    let onset_idx =
        find_onset_slot(&mut onset_slots, 10, &idle_anchor, bbox);
    assert_eq!(onset_idx, 6);
    assert!((onset_slots[onset_idx].time - 1.240).abs() < 1e-6);

    let mut offset_slots: Vec<RoiSlot> = (0..10)
        .map(|i| make_textured_slot(2.0 + f64::from(i) * 0.040, i < 4))
        .collect();
    let end_time =
        estimate_line_end_time(&mut offset_slots, 10, &confirmed_sig, bbox).unwrap();
    assert!(
        (end_time - 2.160).abs() < 0.025,
        "expected offset near 2.160, got {end_time:.4}"
    );
}

#[test]
fn background_brightness_shift_does_not_count_as_subtitle_onset_progress() {
    let grid_w = 16u32;
    let grid_h = 8u32;
    let len = (grid_w * grid_h) as usize;
    let bbox = GridBBox {
        gx0: 2,
        gy0: 2,
        gx1: 14,
        gy1: 6,
    };
    let make_sig = |inside: u8, fill: u8| {
        let mut sig = RoiSignature {
            grid_w,
            grid_h,
            luma: vec![40; len],
            fill_mask: vec![0; len],
            stroke_mask: vec![0; len],
            ..RoiSignature::default()
        };
        for y in bbox.gy0..bbox.gy1 {
            for x in bbox.gx0..bbox.gx1 {
                let idx = (y * grid_w + x) as usize;
                sig.luma[idx] = inside;
                sig.fill_mask[idx] = fill;
            }
        }
        sig
    };
    let idle = make_sig(40, 0);
    let full = make_sig(200, 1);
    // Uniform brightness lift over the subtitle bbox: projects positively onto the subtitle
    // delta, but has no subtitle-shaped high-pass structure.
    let shifted_background = make_sig(140, 1);
    let progress = estimate_onset_progress(&idle, &full, bbox, &shifted_background)
        .unwrap_or(0.0);
    assert!(
        progress < 0.05,
        "flat background brightening must not look like subtitle fade progress, got {progress}"
    );
}

#[test]
fn onset_delay_compensation_eliminates_sampling_and_fade_lag_without_leaking_to_empty_frame() {
    fn make_moving_bg_fade_slot(time: f64, phase: usize, alpha: f32) -> RoiSlot {
        let mut gray = GrayBuffer::default();
        gray.resize_fill(320, 96, 55);
        // Rapidly moving high-contrast clutter on left & right sides (outside center subtitle bbox)
        for y in 10..86 {
            for x in (8..96).chain(224..312) {
                let moving = ((x + phase * 7) / 5 + (y + phase * 3) / 5).is_multiple_of(2);
                gray.data[y * 320 + x] = if moving { 230 } else { 20 };
            }
        }
        if alpha > 0.01 {
            let a = alpha.clamp(0.0, 1.0);
            for y in 36..62 {
                for x in 132..188 {
                    let gx = (x - 132) % 18;
                    if (2..15).contains(&gx) {
                        let outline = y <= 37 || y >= 60 || gx <= 3 || gx >= 13;
                        let target = if outline { 12.0 } else { 245.0 };
                        let blended = 55.0 * (1.0 - a) + target * a;
                        gray.data[y * 320 + x] = blended.round() as u8;
                    }
                }
            }
        }
        RoiSlot {
            time,
            gray,
            sig: RoiSignature::default(),
            has_sig: false,
        }
    }

    let mut full_sig = RoiSignature::default();
    compute_signature(&make_moving_bg_fade_slot(0.0, 0, 1.0).gray, &mut full_sig);
    let bbox = GridBBox {
        gx0: 65,
        gy0: 17,
        gx1: 95,
        gy1: 32,
    };

    let mut idle_anchor = RoiSignature::default();
    compute_signature(
        &make_moving_bg_fade_slot(0.920, 0, 0.0).gray,
        &mut idle_anchor,
    );

    // 1. Hard-cut subtitle with 80ms skipped-frame ring interval on a 25fps (40ms) video:
    //    Absent at t=1.160 (slot 2), skipped frame at t=1.200, first buffered at t=1.240 (slot 3).
    let mut hard_slots: Vec<RoiSlot> = (0..6)
        .map(|i| {
            let t = 1.000 + (i as f64) * 0.080;
            let alpha = if i >= 3 { 1.0 } else { 0.0 };
            make_moving_bg_fade_slot(t, i + 1, alpha)
        })
        .collect();
    let hard_len = hard_slots.len();
    let (idx_hard, comp_hard) = locate_onset_time(
        &mut hard_slots,
        hard_len,
        &idle_anchor,
        0.920,
        bbox,
        0.040,
        0.0,
    );
    assert_eq!(
        idx_hard, 3,
        "moving background must not push onset past slot 3"
    );
    // Compensated start must pull back from raw 1.240s into (1.160s, 1.205s] without leaking <= 1.160s!
    assert!(
        comp_hard > 1.160 && comp_hard <= 1.205,
        "expected unbiased hard-cut start in (1.160, 1.205], got {comp_hard:.4}"
    );

    // 2. Multi-frame fade-in subtitle on 25fps (40ms):
    //    True 0% fade start at 1.080s; 1.120s has faint 10% (sub-threshold),
    //    1.160s reaches 40% (first detected!), 1.200s reaches 78%, 1.240s reaches 100%.
    let alphas = [0.0f32, 0.0, 0.0, 0.10, 0.40, 0.78, 1.0, 1.0];
    let mut fade_slots: Vec<RoiSlot> = alphas
        .iter()
        .enumerate()
        .map(|(i, &a)| make_moving_bg_fade_slot(1.000 + (i as f64) * 0.040, i + 1, a))
        .collect();
    let fade_len = fade_slots.len();
    let (_, comp_fade) = locate_onset_time(
        &mut fade_slots,
        fade_len,
        &idle_anchor,
        0.960,
        bbox,
        0.040,
        0.0,
    );
    // Raw threshold hit was >= 1.160s (+80ms late relative to 1.080s fade start);
    // slope back-extrapolation must pull start back near 1.080s..1.125s!
    assert!(
        (1.060..=1.135).contains(&comp_fade),
        "expected fade-in ramp compensation near true 1.080s start, got {comp_fade:.4}"
    );

    // 3. Slow linear fade-in (10% opacity per 40ms frame): per-frame progress delta is only 0.10,
    // below the old 0.14 threshold; multi-slot ramp fitting must still recover the 0% start at 1.080s.
    let slow_alphas = [
        0.0f32, 0.0, 0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0, 1.0, 1.0,
    ];
    let mut slow_slots: Vec<RoiSlot> = slow_alphas
        .iter()
        .enumerate()
        .map(|(i, &a)| make_moving_bg_fade_slot(1.000 + (i as f64) * 0.040, i + 1, a))
        .collect();
    let slow_len = slow_slots.len();
    let (_, comp_slow) = locate_onset_time(
        &mut slow_slots,
        slow_len,
        &idle_anchor,
        0.960,
        bbox,
        0.040,
        0.0,
    );
    assert!(
        (1.040..=1.105).contains(&comp_slow),
        "expected slow-fade onset compensation near true 1.080s start, got {comp_slow:.4}"
    );

    // 4. Steep fade followed by a long slow tail: long-range linear extrapolation used to pull
    //    the onset hundreds of ms before the last absent frame. Local edge interpolation must
    //    stay between the last absent frame (1.08s) and the first visible fade frame (1.12s).
    let steep_alphas = [0.0f32, 0.0, 0.0, 0.70, 0.80, 0.90, 1.0, 1.0];
    let mut steep_slots: Vec<RoiSlot> = steep_alphas
        .iter()
        .enumerate()
        .map(|(i, &a)| make_moving_bg_fade_slot(1.000 + (i as f64) * 0.040, i + 1, a))
        .collect();
    let steep_len = steep_slots.len();
    let (_, comp_steep) = locate_onset_time(
        &mut steep_slots,
        steep_len,
        &idle_anchor,
        0.960,
        bbox,
        0.040,
        0.0,
    );
    assert!(
        (1.079..=1.121).contains(&comp_steep),
        "steep fade onset must not extrapolate before the last absent frame, got {comp_steep:.4}"
    );
}

fn make_new_subtitle_slot(time: f64) -> RoiSlot {
    let mut gray = GrayBuffer::default();
    gray.resize_fill(320, 96, 55);
    for y in 34..64 {
        for x in 100..220 {
            let gx = (x - 100) % 20;
            if (2..16).contains(&gx) {
                let outline = y <= 35 || y >= 62 || gx <= 3 || gx >= 14;
                gray.data[y * 320 + x] = if outline { 12 } else { 245 };
            }
        }
    }
    RoiSlot {
        time,
        gray,
        sig: RoiSignature::default(),
        has_sig: false,
    }
}

#[test]
fn transition_onset_uses_offset_boundary_for_direct_replacement() {
    let new_bbox = GridBBox {
        gx0: 47,
        gy0: 16,
        gx1: 113,
        gy1: 34,
    };

    // Direct cut: old subtitle slots 0..2, new subtitle starts at slot 3 and continues.
    let mut slots: Vec<RoiSlot> = (0..8)
        .map(|i| {
            let t = 1.0 + f64::from(i) * 0.040;
            if i < 3 {
                make_textured_slot(t, true)
            } else {
                make_new_subtitle_slot(t)
            }
        })
        .collect();
    let curr_sig = slots[7].ensure_signature().clone();
    let off_time = 1.10;
    let onset = locate_transition_start(&mut slots, 8, 3, off_time, &curr_sig, new_bbox, 0.040);
    assert!(
        (onset - off_time).abs() < 1e-6,
        "direct replacement must start at offset boundary {off_time}, got {onset}"
    );

    // Gap: old disappears at slot 3, slots 3..4 are blank, new subtitle starts at slot 5.
    let mut gap_slots: Vec<RoiSlot> = (0..8)
        .map(|i| {
            let t = 1.0 + f64::from(i) * 0.040;
            match i {
                0..=2 => make_textured_slot(t, true),
                3..=4 => make_textured_slot(t, false),
                _ => make_new_subtitle_slot(t),
            }
        })
        .collect();
    let gap_curr_sig = gap_slots[7].ensure_signature().clone();
    let gap_onset = locate_transition_start(
        &mut gap_slots,
        8,
        3,
        off_time,
        &gap_curr_sig,
        new_bbox,
        0.040,
    );
    assert!(
        gap_onset > 1.16 && gap_onset <= 1.20,
        "expected new onset in blank gap between 1.16 and 1.20, got {gap_onset:.4}"
    );
}

#[test]
fn clusters_bilingual_subtitle_anchors_and_rejects_static_corner_watermark() {
    let mut probed = Vec::new();
    for p in 0..12 {
        // Static bottom-right corner TV watermark on 10 of 12 keyframes
        if p < 10 {
            probed.push(ProbedBox {
                probe_idx: p,
                x: 0.86,
                y: 0.54,
                width: 0.09,
                height: 0.032,
            });
        }
        // Primary Chinese subtitle band around y=0.84..0.89 (varying sentence widths!)
        if p % 2 == 0 {
            let w = 0.28 + (p as f64) * 0.03;
            probed.push(ProbedBox {
                probe_idx: p,
                x: 0.5 - w * 0.5,
                y: 0.845,
                width: w,
                height: 0.046,
            });
            // Secondary English bilingual subtitle band around y=0.905..0.94
            let ew = 0.34 + (p as f64) * 0.025;
            probed.push(ProbedBox {
                probe_idx: p,
                x: 0.5 - ew * 0.5,
                y: 0.908,
                width: ew,
                height: 0.032,
            });
        }
    }

    let anchors = cluster_boxes_into_anchors(&probed, 12);
    assert_eq!(
        anchors.len(),
        2,
        "expected 2 bilingual anchors, got {anchors:?}"
    );
    // Top anchor = Chinese line, bottom anchor = English line, non-overlapping!
    assert!(anchors[0].y < anchors[1].y);
    assert!(anchors[0].y + anchors[0].height <= anchors[1].y + 1e-6);
    assert!(anchors[0].width >= 0.80);
}

#[test]
fn detects_sparse_wrapped_second_line_and_splits_merged_two_line_boxes() {
    let mut probed = Vec::new();
    // 60 probes: primary bottom line on 40 keyframes
    for p in 0..40 {
        probed.push(ProbedBox {
            probe_idx: p,
            x: 0.30,
            y: 0.880,
            width: 0.40,
            height: 0.045,
        });
    }
    // Wrapped upper line seen separately on only 2 keyframes (far below best_hits / 4 = 10)
    for p in [41, 47] {
        probed.push(ProbedBox {
            probe_idx: p,
            x: 0.28,
            y: 0.820,
            width: 0.44,
            height: 0.044,
        });
        probed.push(ProbedBox {
            probe_idx: p,
            x: 0.30,
            y: 0.880,
            width: 0.40,
            height: 0.045,
        });
    }
    // DBNet merged both lines into one tall box on 1 keyframe
    probed.push(ProbedBox {
        probe_idx: 52,
        x: 0.27,
        y: 0.820,
        width: 0.46,
        height: 0.105,
    });

    let anchors = cluster_boxes_into_anchors(&probed, 60);
    assert_eq!(
        anchors.len(),
        2,
        "expected wrapped 2-line anchors, got {anchors:?}"
    );
    assert!(anchors[0].y < anchors[1].y);
    assert!(
        anchors[0].hit_count >= 3,
        "merged box should add a hit to line 1"
    );
    assert!(anchors[0].y + anchors[0].height <= anchors[1].y + 1e-6);
}

#[test]
fn resolves_and_validates_time_range() {
    assert_eq!(resolve_time_range(100.0, None, None).unwrap(), (0.0, None));
    assert_eq!(
        resolve_time_range(100.0, Some(10.0), Some(80.0)).unwrap(),
        (10.0, Some(80.0))
    );
    // End at/after media end collapses to `None` (scan to EOF)
    assert_eq!(
        resolve_time_range(100.0, Some(5.0), Some(120.0)).unwrap(),
        (5.0, None)
    );
    assert!(resolve_time_range(100.0, Some(50.0), Some(50.05)).is_err());

    let w = ScanWindow {
        t_start: 10.0,
        t_end: Some(30.0),
    };
    assert!((w.progress(20.0, 100.0) - 0.5).abs() < 1e-9);
    assert!(w.is_past_end(30.5));
    assert!(!w.is_past_end(29.9));
}
