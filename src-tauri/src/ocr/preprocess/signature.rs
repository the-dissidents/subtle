use crate::ocr::engine::OcrLineBox;

use super::gray::GrayBuffer;

/// Compact downsampled feature representation for two-stage change detection:
/// tracks both sharp edge gradients (`stroke_mask`) and foreground outlined subtitle glyph
/// cores (`glyph_mask`) so moving video backgrounds behind a static subtitle do NOT split it!
#[derive(Clone, Debug, Default)]
pub struct RoiSignature {
    pub grid_w: u32,
    pub grid_h: u32,
    pub luma: Vec<u8>,
    pub stroke_mask: Vec<u8>,
    pub glyph_mask: Vec<u8>,
    pub stroke_density: f32,
    pub glyph_count: u32,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct FrameDiff {
    /// Mean absolute grayscale difference across downsampled ROI (`0.0..=255.0`).
    pub mad: f32,
    /// Fraction of pixels whose high-contrast stroke mask toggled (`0.0..=1.0`).
    pub stroke_xor: f32,
    /// Fraction of stroke pixels changed relative to the union of active stroke pixels (`0.0..=1.0`).
    pub stroke_jaccard_dist: f32,
    /// ±1-cell dilated Intersection-over-Union of foreground outlined subtitle glyph pixels (`0.0..=1.0`).
    /// Remains high (`>= 0.58`) when the subtitle text on screen is unchanged even if the background moves!
    pub dilated_glyph_iou: f32,
}

impl FrameDiff {
    /// Returns `true` when the foreground subtitle glyphs remain stationary on screen despite background motion.
    #[inline]
    pub fn is_same_static_subtitle(self) -> bool {
        self.dilated_glyph_iou >= 0.58
    }

    #[inline]
    pub fn is_significant_change(self, mad_thresh: f32, xor_thresh: f32) -> bool {
        if self.is_same_static_subtitle() {
            return false;
        }
        self.stroke_xor >= xor_thresh
            || (self.stroke_jaccard_dist >= 0.38 && self.stroke_xor >= xor_thresh * 0.5)
            || (self.mad >= mad_thresh && self.stroke_xor >= xor_thresh * 0.45)
    }
}

/// Extracts a compact downsampled luma + stroke mask + outlined glyph-core mask from `gray` into `sig`.
pub fn compute_signature(gray: &GrayBuffer, sig: &mut RoiSignature) {
    const MAX_W: u32 = 160;
    const MAX_H: u32 = 48;

    if gray.width < 4 || gray.height < 4 {
        sig.grid_w = 0;
        sig.grid_h = 0;
        sig.luma.clear();
        sig.stroke_mask.clear();
        sig.glyph_mask.clear();
        sig.stroke_density = 0.0;
        sig.glyph_count = 0;
        return;
    }

    let gw = gray.width.clamp(4, MAX_W);
    let gh = gray.height.clamp(4, MAX_H);
    let len = (gw * gh) as usize;

    sig.grid_w = gw;
    sig.grid_h = gh;
    sig.luma.clear();
    sig.luma.resize(len, 0);
    sig.stroke_mask.clear();
    sig.stroke_mask.resize(len, 0);
    sig.glyph_mask.clear();
    sig.glyph_mask.resize(len, 0);

    let sw = gray.width as usize;
    let sh = gray.height as usize;

    for gy in 0..gh as usize {
        let y0 = (gy * sh) / (gh as usize);
        let y1 = (((gy + 1) * sh) / (gh as usize)).max(y0 + 1).min(sh);
        for gx in 0..gw as usize {
            let x0 = (gx * sw) / (gw as usize);
            let x1 = (((gx + 1) * sw) / (gw as usize)).max(x0 + 1).min(sw);
            let mut sum = 0u32;
            let mut cnt = 0u32;
            let step_x = ((x1 - x0) / 2).max(1);
            let step_y = ((y1 - y0) / 2).max(1);
            let mut sy = y0;
            while sy < y1 {
                let row = &gray.data[sy * sw..];
                let mut sx = x0;
                while sx < x1 {
                    sum += u32::from(row[sx]);
                    cnt += 1;
                    sx += step_x;
                }
                sy += step_y;
            }
            sig.luma[gy * (gw as usize) + gx] = (sum / cnt.max(1)) as u8;
        }
    }

    let gwu = gw as usize;
    let ghu = gh as usize;
    let mut stroke_count = 0usize;
    let mut glyph_count = 0u32;

    for gy in 1..ghu - 1 {
        for gx in 1..gwu - 1 {
            let idx = gy * gwu + gx;
            let c = i32::from(sig.luma[idx]);
            let left = i32::from(sig.luma[idx - 1]);
            let right = i32::from(sig.luma[idx + 1]);
            let up = i32::from(sig.luma[idx - gwu]);
            let down = i32::from(sig.luma[idx + gwu]);

            let grad = (right - left).abs() + (down - up).abs();
            let laplacian = (4 * c - left - right - up - down).abs();

            if grad >= 48 && (laplacian >= 38 || c >= 185 || c <= 55) {
                sig.stroke_mask[idx] = 1;
                stroke_count += 1;
            }

            // Foreground outlined subtitle glyph core: high-contrast bright-fill + dark-outline
            // (or dark-fill + bright-outline) within a ±2-cell radius.
            let x_lo = gx.saturating_sub(2);
            let x_hi = (gx + 2).min(gwu - 1);
            let y_lo = gy.saturating_sub(2);
            let y_hi = (gy + 2).min(ghu - 1);
            let min_nb = i32::from(
                sig.luma[gy * gwu + x_lo]
                    .min(sig.luma[gy * gwu + x_hi])
                    .min(sig.luma[y_lo * gwu + gx])
                    .min(sig.luma[y_hi * gwu + gx])
                    .min(left as u8)
                    .min(right as u8)
                    .min(up as u8)
                    .min(down as u8),
            );
            let max_nb = i32::from(
                sig.luma[gy * gwu + x_lo]
                    .max(sig.luma[gy * gwu + x_hi])
                    .max(sig.luma[y_lo * gwu + gx])
                    .max(sig.luma[y_hi * gwu + gx])
                    .max(left as u8)
                    .max(right as u8)
                    .max(up as u8)
                    .max(down as u8),
            );

            let bright_outlined_glyph = c >= 178 && min_nb <= 112 && (c - min_nb) >= 72;
            let dark_outlined_glyph = c <= 58 && max_nb >= 168 && (max_nb - c) >= 90;
            if bright_outlined_glyph || dark_outlined_glyph {
                sig.glyph_mask[idx] = 1;
                glyph_count += 1;
            }
        }
    }

    sig.stroke_density = (stroke_count as f32) / (len.max(1) as f32);
    sig.glyph_count = glyph_count;
}

#[inline]
fn has_neighbor_one(mask: &[u8], gw: usize, gh: usize, x: usize, y: usize) -> bool {
    let y0 = y.saturating_sub(1);
    let y1 = (y + 1).min(gh - 1);
    let x0 = x.saturating_sub(1);
    let x1 = (x + 1).min(gw - 1);
    for ny in y0..=y1 {
        let row = &mask[ny * gw..];
        for &cell in &row[x0..=x1] {
            if cell != 0 {
                return true;
            }
        }
    }
    false
}

/// Computes MAD, stroke-mask XOR/Jaccard, and ±1-cell dilated foreground glyph IoU.
pub fn diff_signatures(a: &RoiSignature, b: &RoiSignature) -> FrameDiff {
    let n = a.luma.len().min(b.luma.len());
    if n == 0 || a.grid_w != b.grid_w || a.grid_h != b.grid_h {
        return FrameDiff {
            mad: 255.0,
            stroke_xor: 1.0,
            stroke_jaccard_dist: 1.0,
            dilated_glyph_iou: 0.0,
        };
    }

    let mut abs_sum: u64 = 0;
    let mut xor_count: u32 = 0;
    let mut union_count: u32 = 0;

    for i in 0..n {
        abs_sum += u64::from(a.luma[i].abs_diff(b.luma[i]));
        let ma = a.stroke_mask[i];
        let mb = b.stroke_mask[i];
        xor_count += u32::from(ma ^ mb);
        union_count += u32::from(ma | mb);
    }

    // Compute dilated foreground glyph IoU when both frames have outlined glyph pixels
    let dilated_glyph_iou = if a.glyph_count >= 8 && b.glyph_count >= 8 {
        let gw = a.grid_w as usize;
        let gh = a.grid_h as usize;
        let mut matched_a = 0u32;
        let mut matched_b = 0u32;
        for y in 0..gh {
            for x in 0..gw {
                let idx = y * gw + x;
                if a.glyph_mask[idx] != 0 && has_neighbor_one(&b.glyph_mask, gw, gh, x, y) {
                    matched_a += 1;
                }
                if b.glyph_mask[idx] != 0 && has_neighbor_one(&a.glyph_mask, gw, gh, x, y) {
                    matched_b += 1;
                }
            }
        }
        let soft_inter = 0.5 * (matched_a as f32 + matched_b as f32);
        let soft_union = (a.glyph_count as f32 + b.glyph_count as f32 - soft_inter).max(1.0);
        (soft_inter / soft_union).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let nf = n as f32;
    FrameDiff {
        mad: (abs_sum as f32) / nf,
        stroke_xor: (xor_count as f32) / nf,
        stroke_jaccard_dist: if union_count < 6 {
            0.0
        } else {
            (xor_count as f32) / (union_count as f32)
        },
        dilated_glyph_iou,
    }
}

/// Tight bounding box inside `RoiSignature`'s downsampled `(grid_w, grid_h)` coordinate space
/// corresponding to the actual recognized subtitle lines (`[gx0..gx1, gy0..gy1)`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct GridBBox {
    pub gx0: u32,
    pub gy0: u32,
    pub gx1: u32,
    pub gy1: u32,
}

/// Maps recognized line boxes (in padded OCR image pixel coordinates, `PAD = 16`)
/// into `RoiSignature`'s `(grid_w, grid_h)` grid coordinates with a ±1-cell safety margin.
pub fn lines_to_grid_bbox(
    lines: &[OcrLineBox],
    ocr_img_size: (u32, u32),
    grid_w: u32,
    grid_h: u32,
) -> GridBBox {
    if grid_w < 4 || grid_h < 4 || lines.is_empty() {
        return GridBBox {
            gx0: 0,
            gy0: 0,
            gx1: grid_w,
            gy1: grid_h,
        };
    }

    const PAD: f32 = 16.0;
    let content_w = (ocr_img_size.0.saturating_sub(32)).max(1) as f32;
    let content_h = (ocr_img_size.1.saturating_sub(32)).max(1) as f32;

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = 0.0f32;
    let mut max_y = 0.0f32;

    for l in lines {
        min_x = min_x.min(l.x);
        min_y = min_y.min(l.y);
        max_x = max_x.max(l.x + l.width.max(1.0));
        max_y = max_y.max(l.y + l.height.max(1.0));
    }

    if !min_x.is_finite() || !min_y.is_finite() || max_x <= min_x || max_y <= min_y {
        return GridBBox {
            gx0: 0,
            gy0: 0,
            gx1: grid_w,
            gy1: grid_h,
        };
    }

    let nx0 = ((min_x - PAD) / content_w).clamp(0.0, 1.0);
    let ny0 = ((min_y - PAD) / content_h).clamp(0.0, 1.0);
    let nx1 = ((max_x - PAD) / content_w).clamp(0.0, 1.0);
    let ny1 = ((max_y - PAD) / content_h).clamp(0.0, 1.0);

    let gx0 = ((nx0 * (grid_w as f32)).floor() as u32)
        .saturating_sub(1)
        .min(grid_w - 1);
    let gy0 = ((ny0 * (grid_h as f32)).floor() as u32)
        .saturating_sub(1)
        .min(grid_h - 1);
    let gx1 = (((nx1 * (grid_w as f32)).ceil() as u32) + 1).clamp((gx0 + 4).min(grid_w), grid_w);
    let gy1 = (((ny1 * (grid_h as f32)).ceil() as u32) + 1).clamp((gy0 + 3).min(grid_h), grid_h);

    GridBBox { gx0, gy0, gx1, gy1 }
}

#[derive(Copy, Clone, Debug, Default)]
pub struct ActivePresence {
    /// `0.0..=1.0` local match score measuring whether the confirmed subtitle's strokes/glyphs
    /// inside `bbox` are STILL physically present on screen.
    pub presence_score: f32,
    /// True ONLY when the confirmed subtitle remains intact inside `bbox` AND no new subtitle
    /// block sprouted outside `bbox`.
    pub unchanged: bool,
}

/// Fraction of the template's foreground glyph cells that still have a glyph cell within ±1 cell
/// in `curr`. Background texture changes add/remove unrelated glyph cells but do not erase the
/// stationary subtitle glyph geometry, so this is a simple motion-robust line identity check.
pub fn glyph_presence_ratio(
    template: &RoiSignature,
    bbox: GridBBox,
    curr: &RoiSignature,
) -> f32 {
    if template.grid_w == 0
        || template.grid_w != curr.grid_w
        || template.grid_h != curr.grid_h
        || template.glyph_mask.len() != curr.glyph_mask.len()
    {
        return 0.0;
    }
    let gw = template.grid_w as usize;
    let gh = template.grid_h as usize;
    let x0 = (bbox.gx0 as usize).min(gw);
    let y0 = (bbox.gy0 as usize).min(gh);
    let x1 = (bbox.gx1 as usize).clamp(x0, gw);
    let y1 = (bbox.gy1 as usize).clamp(y0, gh);
    let mut total = 0u32;
    let mut matched = 0u32;
    for y in y0..y1 {
        for x in x0..x1 {
            let idx = y * gw + x;
            if template.glyph_mask[idx] == 0 {
                continue;
            }
            total += 1;
            if has_neighbor_one(&curr.glyph_mask, gw, gh, x, y) {
                matched += 1;
            }
        }
    }
    if total == 0 {
        0.0
    } else {
        matched as f32 / total as f32
    }
}

/// Evaluates whether a previously OCR-confirmed subtitle (`confirmed` frozen reference signature
/// inside tight `bbox`) is still present and unchanged in `curr`, immune to unrelated background
/// edges elsewhere in the wide ROI and immune to slow fade-out drift.
pub fn check_active_subtitle_presence(
    confirmed: &RoiSignature,
    bbox: GridBBox,
    curr: &RoiSignature,
) -> ActivePresence {
    if confirmed.grid_w == 0
        || confirmed.grid_w != curr.grid_w
        || confirmed.grid_h != curr.grid_h
        || confirmed.luma.len() != curr.luma.len()
    {
        return ActivePresence::default();
    }

    let gw = confirmed.grid_w as usize;
    let gh = confirmed.grid_h as usize;
    let x0 = (bbox.gx0 as usize).min(gw);
    let y0 = (bbox.gy0 as usize).min(gh);
    let x1 = (bbox.gx1 as usize).clamp(x0, gw);
    let y1 = (bbox.gy1 as usize).clamp(y0, gh);
    if x1 <= x0 || y1 <= y0 {
        return ActivePresence::default();
    }

    let mut conf_glyphs = 0u32;
    let mut curr_glyphs = 0u32;
    let mut matched_conf_g = 0u32;
    let mut matched_curr_g = 0u32;

    let mut conf_strokes = 0u32;
    let mut curr_strokes = 0u32;
    let mut matched_conf_s = 0u32;
    let mut matched_curr_s = 0u32;
    let mut exact_stroke_xor = 0u32;
    let mut exact_stroke_union = 0u32;

    for y in y0..y1 {
        for x in x0..x1 {
            let idx = y * gw + x;

            let cg = confirmed.glyph_mask[idx] != 0;
            let ng = curr.glyph_mask[idx] != 0;
            if cg {
                conf_glyphs += 1;
                if has_neighbor_one(&curr.glyph_mask, gw, gh, x, y) {
                    matched_conf_g += 1;
                }
            }
            if ng {
                curr_glyphs += 1;
                if has_neighbor_one(&confirmed.glyph_mask, gw, gh, x, y) {
                    matched_curr_g += 1;
                }
            }

            let cs = confirmed.stroke_mask[idx] != 0;
            let ns = curr.stroke_mask[idx] != 0;
            if cs {
                conf_strokes += 1;
                if has_neighbor_one(&curr.stroke_mask, gw, gh, x, y) {
                    matched_conf_s += 1;
                }
            }
            if ns {
                curr_strokes += 1;
                if has_neighbor_one(&confirmed.stroke_mask, gw, gh, x, y) {
                    matched_curr_s += 1;
                }
            }
            exact_stroke_xor += u32::from(cs ^ ns);
            exact_stroke_union += u32::from(cs | ns);
        }
    }

    let score_s = if conf_strokes > 0 {
        let recall_s = (matched_conf_s as f32) / (conf_strokes as f32);
        let inter_s = 0.5 * (matched_conf_s as f32 + matched_curr_s as f32);
        let union_s = (conf_strokes as f32 + curr_strokes as f32 - inter_s).max(1.0);
        let iou_s = (inter_s / union_s).clamp(0.0, 1.0);
        iou_s.min(recall_s)
    } else {
        0.0
    };

    let presence_score = if conf_glyphs >= 4 {
        let recall_g = (matched_conf_g as f32) / (conf_glyphs as f32);
        let inter_g = 0.5 * (matched_conf_g as f32 + matched_curr_g as f32);
        let union_g = (conf_glyphs as f32 + curr_glyphs as f32 - inter_g).max(1.0);
        let iou_g = (inter_g / union_g).clamp(0.0, 1.0);
        0.68 * iou_g.min(recall_g) + 0.32 * score_s
    } else {
        score_s
    };

    // Detect if a DIFFERENT subtitle replaced the text at the exact same location
    let text_mutated_in_place = exact_stroke_union >= 8
        && ((exact_stroke_xor as f32) / (exact_stroke_union as f32)) > 0.52
        && presence_score < 0.72;

    // Detect if a substantial part of the current glyph geometry is new (a replacement line).
    let unmatched_glyphs = curr_glyphs.saturating_sub(matched_curr_g);
    let outside_burst = curr_glyphs >= 8
        && unmatched_glyphs >= 6
        && (unmatched_glyphs as f32) >= (curr_glyphs as f32) * 0.35;

    let unchanged = presence_score >= 0.58 && !text_mutated_in_place && !outside_burst;
    ActivePresence {
        presence_score,
        unchanged,
    }
}

#[inline]
fn luma_highpass(sig: &RoiSignature, idx: usize, gw: usize) -> f32 {
    let c = f32::from(sig.luma[idx]);
    let left = f32::from(sig.luma[idx - 1]);
    let right = f32::from(sig.luma[idx + 1]);
    let up = f32::from(sig.luma[idx - gw]);
    let down = f32::from(sig.luma[idx + gw]);
    c - 0.25 * (left + right + up + down)
}

/// Mean absolute high-pass luma energy inside `bbox`, used to detect the end of a fade-in ramp.
pub fn bbox_highpass_energy(sig: &RoiSignature, bbox: GridBBox) -> f32 {
    let gw = sig.grid_w as usize;
    let gh = sig.grid_h as usize;
    if gw < 3 || gh < 3 || sig.luma.len() < gw * gh {
        return 0.0;
    }
    let x0 = (bbox.gx0 as usize).clamp(1, gw.saturating_sub(1));
    let y0 = (bbox.gy0 as usize).clamp(1, gh.saturating_sub(1));
    let x1 = (bbox.gx1 as usize).clamp(x0, gw.saturating_sub(1));
    let y1 = (bbox.gy1 as usize).clamp(y0, gh.saturating_sub(1));
    if x1 <= x0 || y1 <= y0 {
        return 0.0;
    }
    let mut sum = 0.0f32;
    let mut count = 0u32;
    for y in y0..y1 {
        for x in x0..x1 {
            let idx = y * gw + x;
            sum += luma_highpass(sig, idx, gw).abs();
            count += 1;
        }
    }
    if count == 0 {
        0.0
    } else {
        sum / count as f32
    }
}

/// Continuous fade estimate of `candidate` against a full-opacity subtitle template.
/// Compares high-pass (Laplacian) luma on the template's high-contrast cells so slow opacity ramps
/// remain observable after binary glyph/stroke masks have already disappeared.
#[derive(Copy, Clone, Debug, Default)]
pub struct TemplateFadeEstimate {
    /// Projection magnitude onto the template's high-pass luma (`~1.0` at full opacity).
    pub opacity: f32,
    /// Spatial correlation between candidate and template high-pass textures.
    pub correlation: f32,
}

/// Estimates the fade opacity/correlation of `candidate` relative to a peak `template` signature.
/// Returns `None` when the signatures are incompatible or there are too few template cells.
pub fn estimate_template_fade(
    template: &RoiSignature,
    bbox: GridBBox,
    candidate: &RoiSignature,
) -> Option<TemplateFadeEstimate> {
    let gw = template.grid_w as usize;
    let gh = template.grid_h as usize;
    if gw < 3
        || gh < 3
        || template.grid_w != candidate.grid_w
        || template.grid_h != candidate.grid_h
        || template.luma.len() < gw * gh
        || candidate.luma.len() < template.luma.len()
    {
        return None;
    }
    let x0 = (bbox.gx0 as usize).clamp(1, gw.saturating_sub(1));
    let y0 = (bbox.gy0 as usize).clamp(1, gh.saturating_sub(1));
    let x1 = (bbox.gx1 as usize).clamp(x0, gw.saturating_sub(1));
    let y1 = (bbox.gy1 as usize).clamp(y0, gh.saturating_sub(1));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    // Select only cells that stand out from the bbox's average luma in the full-opacity template.
    // This isolates the subtitle strokes from background texture, which otherwise keeps a
    // spurious correlation floor after the text has faded away.
    let mut luma_sum = 0.0f64;
    let mut luma_sq = 0.0f64;
    let mut count = 0u64;
    for y in y0..y1 {
        for x in x0..x1 {
            let value = f64::from(template.luma[y * gw + x]);
            luma_sum += value;
            luma_sq += value * value;
            count += 1;
        }
    }
    if count < 6 {
        return None;
    }
    let mean = luma_sum / count as f64;
    let variance = (luma_sq / count as f64 - mean * mean).max(0.0);
    let deviation_threshold = (variance.sqrt() * 0.75).max(18.0) as f32;

    let mut dot = 0.0f32;
    let mut template_sq = 0.0f32;
    let mut candidate_sq = 0.0f32;
    let mut cells = 0u32;
    for y in y0..y1 {
        for x in x0..x1 {
            let idx = y * gw + x;
            let template_luma = f32::from(template.luma[idx]);
            if (template_luma - mean as f32).abs() < deviation_threshold {
                continue;
            }
            let ht = luma_highpass(template, idx, gw);
            if ht.abs() < 4.0 {
                continue;
            }
            let hc = luma_highpass(candidate, idx, gw);
            dot += ht * hc;
            template_sq += ht * ht;
            candidate_sq += hc * hc;
            cells += 1;
        }
    }
    if cells < 6 || template_sq <= f32::EPSILON || candidate_sq <= f32::EPSILON {
        return None;
    }
    let correlation = dot / (template_sq * candidate_sq).sqrt();
    let opacity = (dot / template_sq).clamp(0.0, 2.0);
    Some(TemplateFadeEstimate {
        opacity,
        correlation,
    })
}

/// Counts newly emerged foreground glyph-core cells in `curr` that were NOT present near the
/// same coordinates in `idle_anchor` (catches short 2-character subtitle onsets on static backgrounds).
pub fn count_emerged_glyph_cells(idle_anchor: &RoiSignature, curr: &RoiSignature) -> u32 {
    if idle_anchor.grid_w == 0
        || idle_anchor.grid_w != curr.grid_w
        || idle_anchor.grid_h != curr.grid_h
    {
        return curr.glyph_count;
    }
    let gw = curr.grid_w as usize;
    let gh = curr.grid_h as usize;
    let mut emerged = 0u32;
    for y in 0..gh {
        for x in 0..gw {
            let idx = y * gw + x;
            if curr.glyph_mask[idx] != 0 && !has_neighbor_one(&idle_anchor.glyph_mask, gw, gh, x, y)
            {
                emerged += 1;
            }
        }
    }
    emerged
}
