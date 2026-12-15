use super::gray::{GrayBuffer, upscale_2x_bilinear};

/// Raw paletted bitmap rectangle decoded from VobSub / PGS (`AV_PIX_FMT_PAL8`).
pub struct RawBitmapRect<'a> {
    #[allow(dead_code)]
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub indices: &'a [u8],
    pub linesize: usize,
    pub palette_argb: &'a [u32],
}

#[inline]
fn argb_to_alpha_luma(argb: u32) -> (u8, u8) {
    let a = ((argb >> 24) & 0xFF) as u8;
    let r = (argb >> 16) & 0xFF;
    let g = (argb >> 8) & 0xFF;
    let b = argb & 0xFF;
    let y = ((77 * r + 150 * g + 29 * b + 128) >> 8).min(255) as u8;
    (a, y)
}

/// Converts one paletted subtitle bitmap into a tightly auto-cropped grayscale patch
/// where glyph strokes are dark ink (`0..180`) on a pure white background (`255`).
fn render_and_autocrop_rect(rect: &RawBitmapRect<'_>) -> Option<(i32, GrayBuffer)> {
    let w = rect.w as usize;
    let h = rect.h as usize;
    if w < 2 || h < 2 || rect.linesize < w || rect.indices.len() < (h - 1) * rect.linesize + w {
        return None;
    }

    let mut lut_alpha = [0u8; 256];
    let mut lut_luma = [0u8; 256];
    let mut min_opaque_y = 255u8;
    let mut max_opaque_y = 0u8;

    for (i, &c) in rect.palette_argb.iter().take(256).enumerate() {
        let (a, y) = argb_to_alpha_luma(c);
        lut_alpha[i] = a;
        lut_luma[i] = y;
        if a > 32 {
            min_opaque_y = min_opaque_y.min(y);
            max_opaque_y = max_opaque_y.max(y);
        }
    }

    let flat_palette = max_opaque_y.saturating_sub(min_opaque_y) < 12;

    let mut interior_luma_sum: u64 = 0;
    let mut interior_count: u64 = 0;
    let mut boundary_luma_sum: u64 = 0;
    let mut boundary_count: u64 = 0;

    if !flat_palette {
        for py in 0..h {
            let row = &rect.indices[py * rect.linesize..py * rect.linesize + w];
            for px in 0..w {
                let idx = row[px] as usize;
                let a = lut_alpha[idx];
                if a <= 32 {
                    continue;
                }
                let touches_bg = px == 0
                    || py == 0
                    || px + 1 == w
                    || py + 1 == h
                    || lut_alpha[row[px - 1] as usize] <= 32
                    || lut_alpha[row[px + 1] as usize] <= 32
                    || lut_alpha[rect.indices[(py - 1) * rect.linesize + px] as usize] <= 32
                    || lut_alpha[rect.indices[(py + 1) * rect.linesize + px] as usize] <= 32;
                let y = u64::from(lut_luma[idx]);
                if touches_bg {
                    boundary_luma_sum += y;
                    boundary_count += 1;
                } else {
                    interior_luma_sum += y;
                    interior_count += 1;
                }
            }
        }
    }

    let bright_glyph_fill = if flat_palette || interior_count == 0 || boundary_count == 0 {
        true
    } else {
        (interior_luma_sum * boundary_count) >= (boundary_luma_sum * interior_count)
    };

    let mut ink_lut = [255u8; 256];
    for i in 0..256 {
        let a = u32::from(lut_alpha[i]);
        if a <= 24 {
            ink_lut[i] = 255;
            continue;
        }
        if flat_palette {
            ink_lut[i] = (255u32.saturating_sub(a)) as u8;
        } else if bright_glyph_fill {
            let fg = (u32::from(lut_luma[i]) * a + 127) / 255;
            ink_lut[i] = (255u32.saturating_sub(fg)) as u8;
        } else {
            let inv = ((255 - u32::from(lut_luma[i])) * a + 127) / 255;
            ink_lut[i] = (255u32.saturating_sub(inv)) as u8;
        }
    }

    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut ink_pixels = 0usize;
    let mut darkest = 255u8;

    for py in 0..h {
        let row = &rect.indices[py * rect.linesize..py * rect.linesize + w];
        for (px, &idx) in row.iter().enumerate() {
            let v = ink_lut[idx as usize];
            if v < 232 {
                min_x = min_x.min(px);
                min_y = min_y.min(py);
                max_x = max_x.max(px);
                max_y = max_y.max(py);
                darkest = darkest.min(v);
                ink_pixels += 1;
            }
        }
    }

    if ink_pixels < 6 && !flat_palette {
        for i in 0..256 {
            let a = u32::from(lut_alpha[i]);
            ink_lut[i] = if a <= 24 { 255 } else { (255 - a) as u8 };
        }
        min_x = w;
        min_y = h;
        max_x = 0;
        max_y = 0;
        ink_pixels = 0;
        darkest = 255;
        for py in 0..h {
            let row = &rect.indices[py * rect.linesize..py * rect.linesize + w];
            for (px, &idx) in row.iter().enumerate() {
                let v = ink_lut[idx as usize];
                if v < 232 {
                    min_x = min_x.min(px);
                    min_y = min_y.min(py);
                    max_x = max_x.max(px);
                    max_y = max_y.max(py);
                    darkest = darkest.min(v);
                    ink_pixels += 1;
                }
            }
        }
    }

    if ink_pixels < 6 || min_x > max_x || min_y > max_y {
        return None;
    }

    let cw = (max_x - min_x + 1) as u32;
    let ch = (max_y - min_y + 1) as u32;
    if cw < 2 || ch < 3 {
        return None;
    }

    let span = 242u32.saturating_sub(u32::from(darkest)).max(1);
    let mut patch = GrayBuffer::default();
    patch.resize_fill(cw, ch, 255);

    for cy in 0..ch as usize {
        let src_row = &rect.indices[(min_y + cy) * rect.linesize..];
        let dst_row = &mut patch.data[cy * (cw as usize)..(cy + 1) * (cw as usize)];
        for cx in 0..cw as usize {
            let raw = u32::from(ink_lut[src_row[min_x + cx] as usize]);
            dst_row[cx] = if raw >= 242 {
                255
            } else {
                ((raw.saturating_sub(u32::from(darkest)) * 255) / span).min(255) as u8
            };
        }
    }

    let final_patch = if ch < 48 && cw * 2 <= 3600 && ch * 2 <= 1800 {
        let mut upscaled = GrayBuffer::default();
        upscale_2x_bilinear(&patch, &mut upscaled);
        upscaled
    } else {
        patch
    };

    Some((rect.y + (min_y as i32), final_patch))
}

/// Prepares one or more VobSub/PGS bitmap rectangles into a single padded, high-contrast
/// grayscale image ready for OCR. Returns `false` if all rectangles are blank/transparent.
pub fn prepare_bitmap_rects(rects: &[RawBitmapRect<'_>], out: &mut GrayBuffer) -> bool {
    let mut patches: Vec<(i32, GrayBuffer)> =
        rects.iter().filter_map(render_and_autocrop_rect).collect();

    if patches.is_empty() {
        return false;
    }

    patches.sort_by_key(|(y, _)| *y);

    const PAD: u32 = 24;
    const LINE_GAP: u32 = 18;

    let max_patch_w = patches.iter().map(|(_, p)| p.width).max().unwrap_or(0);
    let total_patch_h: u32 = patches.iter().map(|(_, p)| p.height).sum::<u32>()
        + LINE_GAP * (patches.len().saturating_sub(1) as u32);

    let out_w = max_patch_w + PAD * 2;
    let out_h = total_patch_h + PAD * 2;
    if out_w > 4096 || out_h > 4096 {
        return false;
    }

    out.resize_fill(out_w, out_h, 255);

    let mut cursor_y = PAD;
    for (_, patch) in &patches {
        let offset_x = PAD + (max_patch_w - patch.width) / 2;
        for py in 0..patch.height {
            let src_start = (py * patch.width) as usize;
            let dst_start = ((cursor_y + py) * out_w + offset_x) as usize;
            out.data[dst_start..dst_start + (patch.width as usize)]
                .copy_from_slice(&patch.data[src_start..src_start + (patch.width as usize)]);
        }
        cursor_y += patch.height + LINE_GAP;
    }

    true
}
