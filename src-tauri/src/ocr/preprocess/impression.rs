use std::collections::VecDeque;

use crate::ocr::{OcrColor, OcrImpression};

const LOCAL_RADIUS: usize = 2;
const MIN_LOCAL_CONTRAST: i32 = 45;
const FILL_COLOR_RADIUS: i32 = 48;

#[inline]
fn pixel_rgb(raw: &[u8], idx: usize) -> [u8; 3] {
    let base = idx * 3;
    [raw[base], raw[base + 1], raw[base + 2]]
}

#[inline]
fn luma(rgb: [u8; 3]) -> i32 {
    (77 * i32::from(rgb[0]) + 150 * i32::from(rgb[1]) + 29 * i32::from(rgb[2]) + 128) >> 8
}

#[inline]
fn color_bin(rgb: [u8; 3]) -> usize {
    ((usize::from(rgb[0]) >> 4) << 8)
        | ((usize::from(rgb[1]) >> 4) << 4)
        | (usize::from(rgb[2]) >> 4)
}

fn dominant_color(raw: &[u8], indices: &[usize]) -> Option<OcrColor> {
    if indices.is_empty() {
        return None;
    }
    let mut bins = vec![0u32; 4096];
    for &idx in indices {
        bins[color_bin(pixel_rgb(raw, idx))] += 1;
    }
    let mut best_bin = 0usize;
    let mut best_count = 0u32;
    for (bin, &count) in bins.iter().enumerate() {
        if count > best_count {
            best_bin = bin;
            best_count = count;
        }
    }
    if best_count == 0 {
        return None;
    }
    let br = ((best_bin >> 8) & 0xF) as i32;
    let bg = ((best_bin >> 4) & 0xF) as i32;
    let bb = (best_bin & 0xF) as i32;
    let mut sums = [0u64; 3];
    let mut count = 0u64;
    for &idx in indices {
        let [r, g, b] = pixel_rgb(raw, idx);
        if (i32::from(r >> 4) - br).abs() <= 1
            && (i32::from(g >> 4) - bg).abs() <= 1
            && (i32::from(b >> 4) - bb).abs() <= 1
        {
            sums[0] += u64::from(r);
            sums[1] += u64::from(g);
            sums[2] += u64::from(b);
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    Some(OcrColor {
        r: (sums[0] / count) as u8,
        g: (sums[1] / count) as u8,
        b: (sums[2] / count) as u8,
    })
}

fn color_close(a: OcrColor, b: OcrColor) -> bool {
    let dr = i32::from(a.r) - i32::from(b.r);
    let dg = i32::from(a.g) - i32::from(b.g);
    let db = i32::from(a.b) - i32::from(b.b);
    dr * dr + dg * dg + db * db <= FILL_COLOR_RADIUS * FILL_COLOR_RADIUS
}

/// Extracts a rough visual impression (dominant fill color, adjacent outline color, and fill
/// height normalized to the full frame) from a raw RGB crop of one recognized text line. Uses
/// local luminance extrema and border-connected background flood fill to ignore the surrounding
/// background where possible.
pub fn extract_impression(rgb: &image::RgbImage, frame_height: u32) -> Option<OcrImpression> {
    let w = rgb.width() as usize;
    let h = rgb.height() as usize;
    if w < 4 || h < 4 {
        return None;
    }
    let raw = rgb.as_raw();
    let mut luma_buf = vec![0i32; w * h];
    for (idx, slot) in luma_buf.iter_mut().enumerate() {
        *slot = luma(pixel_rgb(raw, idx));
    }

    // The crop is padded with surrounding frame pixels. Flood-fill the background inward from
    // the border, stopping at strong edges such as the subtitle outline. This keeps enclosed
    // subtitle fill pixels even when the fill color matches the background color.
    let mut background = vec![false; w * h];
    let mut queue = VecDeque::new();
    for y in 0..h {
        for x in 0..w {
            if x == 0 || y == 0 || x + 1 == w || y + 1 == h {
                let idx = y * w + x;
                background[idx] = true;
                queue.push_back(idx);
            }
        }
    }
    while let Some(idx) = queue.pop_front() {
        let rgb_px = pixel_rgb(raw, idx);
        let x = idx % w;
        let y = idx / w;
        let mut visit = |nx: usize, ny: usize| {
            let nidx = ny * w + nx;
            if background[nidx] {
                return;
            }
            let np = pixel_rgb(raw, nidx);
            let diff = i32::from(rgb_px[0])
                .abs_diff(i32::from(np[0]))
                .max(i32::from(rgb_px[1]).abs_diff(i32::from(np[1])))
                .max(i32::from(rgb_px[2]).abs_diff(i32::from(np[2])));
            if diff <= 16 {
                background[nidx] = true;
                queue.push_back(nidx);
            }
        };
        if x > 0 {
            visit(x - 1, y);
        }
        if x + 1 < w {
            visit(x + 1, y);
        }
        if y > 0 {
            visit(x, y - 1);
        }
        if y + 1 < h {
            visit(x, y + 1);
        }
    }

    let mut bright_indices = Vec::new();
    let mut dark_indices = Vec::new();
    let r = LOCAL_RADIUS;
    for y in r..h - r {
        for x in r..w - r {
            let idx = y * w + x;
            let center = luma_buf[idx];
            let mut min_nb = center;
            let mut max_nb = center;
            for yy in y - r..=y + r {
                let row = yy * w;
                for xx in x - r..=x + r {
                    let v = luma_buf[row + xx];
                    min_nb = min_nb.min(v);
                    max_nb = max_nb.max(v);
                }
            }
            if max_nb - min_nb < MIN_LOCAL_CONTRAST {
                continue;
            }
            if background[idx] {
                continue;
            }
            if center >= max_nb - 12 && center - min_nb >= 40 {
                bright_indices.push(idx);
            }
            if center <= min_nb + 12 && max_nb - center >= 40 {
                dark_indices.push(idx);
            }
        }
    }

    let primary = if bright_indices.len() >= 8 {
        bright_indices
    } else if dark_indices.len() >= 8 {
        dark_indices
    } else {
        return None;
    };
    let color = dominant_color(raw, &primary)?;

    let mut fill_mask = vec![false; w * h];
    let mut matched_fill = 0usize;
    for &idx in &primary {
        let rgb_px = pixel_rgb(raw, idx);
        if color_close(
            OcrColor {
                r: rgb_px[0],
                g: rgb_px[1],
                b: rgb_px[2],
            },
            color,
        ) {
            fill_mask[idx] = true;
            matched_fill += 1;
        }
    }
    if matched_fill < 4 {
        for &idx in &primary {
            fill_mask[idx] = true;
        }
    }
    let mut min_fill_y = h;
    let mut max_fill_y = 0usize;
    for y in 0..h {
        for x in 0..w {
            if fill_mask[y * w + x] {
                min_fill_y = min_fill_y.min(y);
                max_fill_y = max_fill_y.max(y);
            }
        }
    }
    if max_fill_y < min_fill_y {
        return None;
    }
    let fill_height = (max_fill_y - min_fill_y + 1) as f64 / f64::from(frame_height.max(1));

    let fill_luma = luma([color.r, color.g, color.b]);
    let mut outline_indices = Vec::new();
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let idx = y * w + x;
            if fill_mask[idx] {
                continue;
            }
            let adjacent = fill_mask[idx - 1]
                || fill_mask[idx + 1]
                || fill_mask[idx - w]
                || fill_mask[idx + w];
            if adjacent && (luma_buf[idx] - fill_luma).abs() >= MIN_LOCAL_CONTRAST {
                outline_indices.push(idx);
            }
        }
    }
    let outline_color = if outline_indices.len() >= 6 {
        dominant_color(raw, &outline_indices)
    } else {
        None
    };

    Some(OcrImpression {
        color,
        outline_color,
        height: fill_height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outlined_line(fill: [u8; 3], outline: [u8; 3]) -> image::RgbImage {
        let mut img = image::RgbImage::from_pixel(120, 32, image::Rgb([70, 80, 90]));
        for y in 6..26 {
            for x in 10..110 {
                let gx = (x - 10) % 14;
                if (2..11).contains(&gx) {
                    let border = y <= 7 || y >= 24 || gx <= 3 || gx >= 9;
                    let c = if border { outline } else { fill };
                    img.put_pixel(x as u32, y as u32, image::Rgb(c));
                }
            }
        }
        img
    }

    #[test]
    fn extracts_white_fill_and_dark_outline() {
        let img = outlined_line([245, 245, 245], [12, 12, 12]);
        let imp = extract_impression(&img, 1080).expect("impression");
        assert!(imp.color.r > 220 && imp.color.g > 220 && imp.color.b > 220);
        let outline = imp.outline_color.expect("outline");
        assert!(outline.r < 45 && outline.g < 45 && outline.b < 45);
    }

    #[test]
    fn extracts_colored_fill() {
        let img = outlined_line([240, 210, 30], [10, 10, 10]);
        let imp = extract_impression(&img, 1080).expect("impression");
        assert!(imp.color.r > 210 && imp.color.g > 180 && imp.color.b < 70);
    }

    #[test]
    fn extracts_white_fill_even_when_background_is_white() {
        let mut img = image::RgbImage::from_pixel(120, 32, image::Rgb([245, 245, 245]));
        for y in 6..26 {
            for x in 10..110 {
                let gx = (x - 10) % 14;
                if (2..11).contains(&gx) {
                    let border = y <= 7 || y >= 24 || gx <= 3 || gx >= 9;
                    let c = if border { [12, 12, 12] } else { [245, 245, 245] };
                    img.put_pixel(x as u32, y as u32, image::Rgb(c));
                }
            }
        }
        let imp = extract_impression(&img, 1080).expect("impression");
        assert!(imp.color.r > 220 && imp.color.g > 220 && imp.color.b > 220);
        let outline = imp.outline_color.expect("outline");
        assert!(outline.r < 45 && outline.g < 45 && outline.b < 45);
    }

    #[test]
    fn returns_none_for_flat_image() {
        let img = image::RgbImage::from_pixel(40, 20, image::Rgb([90, 90, 90]));
        assert!(extract_impression(&img, 1080).is_none());
    }
}
