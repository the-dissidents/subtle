use super::*;
use crate::ocr::engine::OcrLineBox;

#[test]
fn lines_to_grid_bbox_maps_recognized_line_geometry_to_tight_region() {
    let lines = [OcrLineBox {
        x: 148.0,
        y: 52.0,
        width: 56.0,
        height: 26.0,
    }];
    let bbox = lines_to_grid_bbox(&lines, (352, 128), 160, 48);
    assert_eq!(
        bbox,
        GridBBox {
            gx0: 65,
            gy0: 17,
            gx1: 95,
            gy1: 32,
        }
    );
}

#[test]
fn vobsub_autocrop_separates_bright_glyph_from_dark_outline_and_pads() {
    let palette = [
        0x0000_0000u32,
        0xFF00_0000u32,
        0xFFFF_FFFFu32,
        0x8080_8080u32,
    ];
    let w = 40usize;
    let h = 20usize;
    let mut indices = vec![0u8; w * h];
    for y in 4..16 {
        for x in 8..32 {
            let is_border = y == 4 || y == 15 || x == 8 || x == 31;
            indices[y * w + x] = if is_border { 1 } else { 2 };
        }
    }

    let rect = RawBitmapRect {
        x: 100,
        y: 400,
        w: w as u32,
        h: h as u32,
        indices: &indices,
        linesize: w,
        palette_argb: &palette,
    };
    let mut out = GrayBuffer::default();
    assert!(prepare_bitmap_rects(&[rect], &mut out));
    assert_eq!(out.width, 92);
    assert_eq!(out.height, 68);
    assert_eq!(out.data[0], 255);
    let center =
        out.data[(out.height as usize / 2) * (out.width as usize) + (out.width as usize / 2)];
    assert!(
        center < 32,
        "expected dark glyph ink at center, got {center}"
    );
}

#[test]
fn signature_keeps_static_outlined_subtitle_unified_under_background_motion() {
    let mut frame1 = GrayBuffer::default();
    frame1.resize_fill(320, 96, 45);
    let mut frame2 = GrayBuffer::default();
    // Simulate background lighting shift from dark (45) to mid-bright (125)
    frame2.resize_fill(320, 96, 125);

    // Stamp identical outlined white subtitle glyphs (dark outline 16 + bright core 240) on both frames
    for f in [&mut frame1, &mut frame2] {
        for y in 30..62 {
            for x in 60..260 {
                let gx = x % 16;
                if (2..14).contains(&gx) {
                    let is_outline = y <= 31 || y >= 60 || gx <= 3 || gx >= 12;
                    f.data[y * 320 + x] = if is_outline { 16 } else { 242 };
                }
            }
        }
    }

    let mut sig1 = RoiSignature::default();
    let mut sig2 = RoiSignature::default();
    compute_signature(&frame1, &mut sig1);
    compute_signature(&frame2, &mut sig2);

    let diff = diff_signatures(&sig1, &sig2);
    assert!(
        diff.dilated_glyph_iou >= 0.70,
        "expected high glyph IoU under background shift, got {}",
        diff.dilated_glyph_iou
    );
    assert!(diff.is_same_static_subtitle());
    assert!(!diff.is_significant_change(7.5, 0.016));
}

#[test]
fn local_bbox_presence_detects_short_subtitle_disappearance_despite_busy_static_background() {
    let mut busy_bg = GrayBuffer::default();
    busy_bg.resize_fill(320, 96, 60);
    // Paint heavy static high-contrast background clutter on left & right sides of ROI
    for y in 8..88 {
        for x in (10..80).chain(240..310) {
            busy_bg.data[y * 320 + x] = if (x / 4 + y / 4) % 2 == 0 { 235 } else { 20 };
        }
    }

    // Frame with a short centered 3-char subtitle at x=132..188, y=36..62
    let mut with_sub = busy_bg.clone();
    for y in 36..62 {
        for x in 132..188 {
            let gx = (x - 132) % 18;
            if (2..15).contains(&gx) {
                let outline = y <= 37 || y >= 60 || gx <= 3 || gx >= 13;
                with_sub.data[y * 320 + x] = if outline { 12 } else { 245 };
            }
        }
    }

    let mut confirmed_sig = RoiSignature::default();
    let mut vanished_sig = RoiSignature::default();
    compute_signature(&with_sub, &mut confirmed_sig);
    compute_signature(&busy_bg, &mut vanished_sig);

    // Global glyph IoU is fooled by the huge static background clutter (> 0.70!),
    // proving why full-ROI comparison previously dragged subtitle duration!
    let global_diff = diff_signatures(&confirmed_sig, &vanished_sig);
    assert!(global_diff.dilated_glyph_iou > 0.65);

    // Local `GridBBox` around the subtitle region (320x96 ROI -> 160x48 signature grid).
    let bbox = GridBBox {
        gx0: 65,
        gy0: 17,
        gx1: 95,
        gy1: 32,
    };

    let same_check = check_active_subtitle_presence(&confirmed_sig, bbox, &confirmed_sig);
    assert!(same_check.unchanged);
    assert!(same_check.presence_score > 0.85);

    let vanished_check = check_active_subtitle_presence(&confirmed_sig, bbox, &vanished_sig);
    assert!(!vanished_check.unchanged);
    assert!(
        vanished_check.presence_score < 0.20,
        "expected sharp local presence drop when short subtitle vanished, got {}",
        vanished_check.presence_score
    );
}

#[test]
fn anchor_line_horizontal_trim_crops_tightly_and_skips_empty_lines() {
    let mut blank_line = GrayBuffer::default();
    blank_line.resize_fill(800, 48, 50);
    let mut blank_sig = RoiSignature::default();
    compute_signature(&blank_line, &mut blank_sig);
    assert!(trim_anchor_line_horizontal_span(&blank_sig, 800, 48).is_none());

    let mut text_line = blank_line;
    // Centered short subtitle at x=300..500, plus a tiny 2px edge pole at x=12..14
    for y in 10..38 {
        text_line.data[y * 800 + 13] = 230;
        for x in 300..500 {
            let gx = (x - 300) % 20;
            if (2..16).contains(&gx) {
                let outline = y <= 11 || y >= 36 || gx <= 3 || gx >= 14;
                text_line.data[y * 800 + x] = if outline { 10 } else { 245 };
            }
        }
    }
    let mut text_sig = RoiSignature::default();
    compute_signature(&text_line, &mut text_sig);
    let (tx, tw, bbox) =
        trim_anchor_line_horizontal_span(&text_sig, 800, 48).expect("expected trimmed span");
    assert!((240..=300).contains(&tx), "unexpected trim_x={tx}");
    assert!((200..=300).contains(&tw), "unexpected trim_w={tw}");
    assert!(bbox.gx0 > 40 && bbox.gx1 < 120);

    // Simulated diagonal criss-cross basketball net filling top-to-bottom without subtitle
    let mut net_only = GrayBuffer::default();
    net_only.resize_fill(800, 54, 42);
    for y in 0..54 {
        for x in 320..460 {
            let d1 = (x + y) % 12;
            let d2 = (x + 54 - y) % 12;
            if d1 <= 1 || d2 <= 1 {
                net_only.data[y * 800 + x] = 225;
            }
        }
    }
    let mut net_sig = RoiSignature::default();
    compute_signature(&net_only, &mut net_sig);
    assert!(
        trim_anchor_line_horizontal_span(&net_sig, 800, 54).is_none(),
        "expected uniform top-to-bottom basketball net texture without subtitle to be rejected"
    );

    // Same basketball net WITH a real outlined subtitle overlaid in the center core -> must be kept!
    let mut net_with_sub = net_only;
    for y in 14..40 {
        for x in 280..520 {
            let gx = (x - 280) % 22;
            if (2..18).contains(&gx) {
                let outline = y <= 15 || y >= 38 || gx <= 3 || gx >= 16;
                net_with_sub.data[y * 800 + x] = if outline { 10 } else { 248 };
            }
        }
    }
    let mut net_sub_sig = RoiSignature::default();
    compute_signature(&net_with_sub, &mut net_sub_sig);
    assert!(
        trim_anchor_line_horizontal_span(&net_sub_sig, 800, 54).is_some(),
        "expected real outlined subtitle in front of net to be preserved"
    );
}

