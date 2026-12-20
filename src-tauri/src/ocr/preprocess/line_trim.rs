use super::signature::{GridBBox, RoiSignature};

/// Detects whether a single-line anchor signature contains subtitle-like foreground columns and
/// returns their padded grid bounding box, pruning isolated edge poles and uniform mesh textures.
/// Returns `None` when the strip has no distinct subtitle line.
pub fn detect_subtitle_line(sig: &RoiSignature) -> Option<GridBBox> {
    let gw = sig.grid_w as usize;
    let gh = sig.grid_h as usize;
    if gw < 8 || gh < 4 {
        return None;
    }
    if sig.fill_count < 5 && sig.stroke_density < 0.010 {
        return None;
    }

    let use_fill = sig.fill_count >= 5;
    let mut col_energy = vec![0u16; gw];
    for y in 1..(gh - 1) {
        let row_off = y * gw;
        for (x, energy) in col_energy.iter_mut().enumerate().take(gw - 1).skip(1) {
            let idx = row_off + x;
            let hit = if use_fill {
                u16::from(sig.fill_mask[idx]) * 2 + u16::from(sig.stroke_mask[idx])
            } else {
                u16::from(sig.stroke_mask[idx])
            };
            *energy += hit;
        }
    }

    let col_thresh = 2u16;
    let mut active_cols: Vec<usize> = Vec::new();
    for x in 1..(gw - 1) {
        if col_energy[x] >= col_thresh {
            // Require at least one nearby active column within ±2 cells to reject 1px vertical poles
            let lo = x.saturating_sub(2).max(1);
            let hi = (x + 2).min(gw - 2);
            let neighbor_support = (lo..=hi).any(|nx| nx != x && col_energy[nx] >= 1);
            if neighbor_support {
                active_cols.push(x);
            }
        }
    }

    if active_cols.len() < 2 {
        return None;
    }

    // Group active columns across inter-character / inter-word gaps (`<= 14` grid cells ≈ 9% of line width)
    let max_gap = (gw / 11).clamp(6, 16);
    let mut clusters: Vec<(usize, usize, u32)> = Vec::new();
    let mut cur_start = active_cols[0];
    let mut cur_end = active_cols[0];
    let mut cur_mass = u32::from(col_energy[active_cols[0]]);

    for &cx in &active_cols[1..] {
        if cx <= cur_end + max_gap {
            cur_end = cx;
            cur_mass += u32::from(col_energy[cx]);
        } else {
            clusters.push((cur_start, cur_end, cur_mass));
            cur_start = cx;
            cur_end = cx;
            cur_mass = u32::from(col_energy[cx]);
        }
    }
    clusters.push((cur_start, cur_end, cur_mass));

    let max_mass = clusters.iter().map(|c| c.2).max().unwrap_or(0);
    if max_mass < 5 {
        return None;
    }

    // Prune tiny isolated outer-edge background crumbs when a clear main subtitle cluster exists
    let margin_l = gw / 9;
    let margin_r = gw.saturating_sub(gw / 9);
    clusters.retain(|&(s, e, mass)| {
        let span = e - s + 1;
        let is_outer_crumb = (e <= margin_l || s >= margin_r) && span <= 3 && mass * 4 < max_mass;
        !is_outer_crumb
    });

    if clusters.is_empty() {
        return None;
    }

    let gx_min = clusters.iter().map(|c| c.0).min().unwrap();
    let gx_max = clusters.iter().map(|c| c.1).max().unwrap();
    if gx_max < gx_min + 1 {
        return None;
    }

    // Reject uniform top-to-bottom mesh/net/fence textures (e.g. basketball net cords or grilles)
    // when no distinct central subtitle band stands out above the top & bottom padding margins.
    let span_w = gx_max - gx_min + 1;
    if gh >= 14 && span_w >= 5 {
        let margin_rows = (gh / 6).clamp(2, 5);
        let top_end = 1 + margin_rows;
        let bot_start = (gh - 1).saturating_sub(margin_rows);
        if bot_start > top_end + 2 {
            let mut top_strokes = 0u32;
            let mut bot_strokes = 0u32;
            let mut core_strokes = 0u32;
            let mut margin_fill_cells = 0u32;
            let mut core_fill_cells = 0u32;

            for y in 1..top_end {
                let row = y * gw;
                for x in gx_min..=gx_max {
                    top_strokes += u32::from(sig.stroke_mask[row + x]);
                    margin_fill_cells += u32::from(sig.fill_mask[row + x]);
                }
            }
            for y in bot_start..(gh - 1) {
                let row = y * gw;
                for x in gx_min..=gx_max {
                    bot_strokes += u32::from(sig.stroke_mask[row + x]);
                    margin_fill_cells += u32::from(sig.fill_mask[row + x]);
                }
            }
            for y in top_end..bot_start {
                let row = y * gw;
                for x in gx_min..=gx_max {
                    core_strokes += u32::from(sig.stroke_mask[row + x]);
                    core_fill_cells += u32::from(sig.fill_mask[row + x]);
                }
            }

            let one_margin_area = (margin_rows * span_w) as f32;
            let both_margin_area = (2 * margin_rows * span_w) as f32;
            let core_area = ((bot_start - top_end) * span_w) as f32;

            let top_s_den = (top_strokes as f32) / one_margin_area;
            let bot_s_den = (bot_strokes as f32) / one_margin_area;
            let avg_margin_s_den = 0.5 * (top_s_den + bot_s_den);
            let core_s_den = (core_strokes as f32) / core_area;

            let margin_fill_density = (margin_fill_cells as f32) / both_margin_area;
            let core_fill_density = (core_fill_cells as f32) / core_area;

            let bleeds_uniformly_top_to_bottom = top_s_den >= 0.25
                && bot_s_den >= 0.25
                && avg_margin_s_den >= core_s_den * 0.86
                && core_fill_density < margin_fill_density * 1.35 + 0.02;
            if bleeds_uniformly_top_to_bottom {
                return None;
            }
        }
    }

    Some(GridBBox {
        gx0: (gx_min.saturating_sub(1)) as u32,
        gy0: 0,
        gx1: ((gx_max + 2).min(gw)) as u32,
        gy1: sig.grid_h,
    })
}
