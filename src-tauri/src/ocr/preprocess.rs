use ffmpeg::{format, software::scaling};

use super::{OcrRoi, engine::OcrLineMetric};

/// Reusable 8-bit grayscale image buffer (`0` = black, `255` = white).
/// Capacity is retained across frames to avoid per-frame heap allocations.
#[derive(Clone, Debug, Default)]
pub struct GrayBuffer {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl GrayBuffer {
    pub fn with_capacity(bytes: usize) -> Self {
        Self {
            data: Vec::with_capacity(bytes),
            width: 0,
            height: 0,
        }
    }

    pub fn resize_fill(&mut self, width: u32, height: u32, fill: u8) {
        self.width = width;
        self.height = height;
        let len = (width as usize) * (height as usize);
        self.data.clear();
        self.data.resize(len, fill);
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0 || self.data.is_empty()
    }
}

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

/// Bilinear 2x upscaling into `dst` (reusing `dst`'s allocation).
pub fn upscale_2x_bilinear(src: &GrayBuffer, dst: &mut GrayBuffer) {
    let sw = src.width as usize;
    let sh = src.height as usize;
    if sw == 0 || sh == 0 {
        dst.resize_fill(0, 0, 255);
        return;
    }
    let dw = sw * 2;
    let dh = sh * 2;
    dst.resize_fill(dw as u32, dh as u32, 255);

    for dy in 0..dh {
        let sy_f = (dy as isize) - 1;
        let y0 = (sy_f.div_euclid(2)).clamp(0, (sh - 1) as isize) as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = if sy_f.rem_euclid(2) == 0 { 1u32 } else { 3u32 };

        let row0 = &src.data[y0 * sw..(y0 + 1) * sw];
        let row1 = &src.data[y1 * sw..(y1 + 1) * sw];
        let dst_row = &mut dst.data[dy * dw..(dy + 1) * dw];

        for (dx, dst_pixel) in dst_row.iter_mut().enumerate() {
            let sx_f = (dx as isize) - 1;
            let x0 = (sx_f.div_euclid(2)).clamp(0, (sw - 1) as isize) as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = if sx_f.rem_euclid(2) == 0 { 1u32 } else { 3u32 };

            let top = u32::from(row0[x0]) * (4 - wx) + u32::from(row0[x1]) * wx;
            let bot = u32::from(row1[x0]) * (4 - wx) + u32::from(row1[x1]) * wx;
            let val = (top * (4 - wy) + bot * wy + 8) >> 4;
            *dst_pixel = val.min(255) as u8;
        }
    }
}

/// Clamps normalized ROI `[0..1]` coordinates into safe pixel bounds `(x, y, w, h)`.
pub fn compute_pixel_roi(frame_w: u32, frame_h: u32, roi: &OcrRoi) -> (u32, u32, u32, u32) {
    if frame_w == 0 || frame_h == 0 {
        return (0, 0, 0, 0);
    }
    let nx = roi.x.clamp(0.0, 0.96);
    let ny = roi.y.clamp(0.0, 0.96);
    let nw = roi.width.clamp(0.04, 1.0 - nx);
    let nh = roi.height.clamp(0.03, 1.0 - ny);

    let x = ((nx * f64::from(frame_w)).round() as u32).min(frame_w.saturating_sub(8));
    let y = ((ny * f64::from(frame_h)).round() as u32).min(frame_h.saturating_sub(8));
    let w = ((nw * f64::from(frame_w)).round() as u32)
        .max(16)
        .min(frame_w - x);
    let h = ((nh * f64::from(frame_h)).round() as u32)
        .max(12)
        .min(frame_h - y);

    (x, y, w, h)
}

#[inline]
fn has_direct_8bit_luma_plane(fmt: format::Pixel) -> (bool, bool) {
    match fmt {
        format::Pixel::YUVJ420P
        | format::Pixel::YUVJ422P
        | format::Pixel::YUVJ444P
        | format::Pixel::YUVJ440P
        | format::Pixel::GRAY8 => (true, true),
        format::Pixel::YUV420P
        | format::Pixel::YUV422P
        | format::Pixel::YUV444P
        | format::Pixel::YUV440P
        | format::Pixel::YUV410P
        | format::Pixel::YUV411P
        | format::Pixel::NV12
        | format::Pixel::NV21 => (true, false),
        _ => (false, false),
    }
}

#[inline]
fn expand_limited_luma(y: u8) -> u8 {
    let v = (i32::from(y) - 16).max(0);
    ((v * 255 + 109) / 219).min(255) as u8
}

/// Extracts ROI grayscale slices during fast frame-difference scanning (zero full-frame swscale
/// for 8-bit YUV/NV12), and extracts padded 3-channel RGB ROI crops on demand when OCR is triggered.
pub struct RoiExtractor {
    gray_scaler: Option<(format::Pixel, u32, u32, scaling::Context)>,
    gray_frame: ffmpeg::frame::Video,
    rgb_scaler: Option<(format::Pixel, u32, u32, scaling::Context)>,
    rgb_frame: ffmpeg::frame::Video,
}

impl RoiExtractor {
    pub fn new() -> Self {
        Self {
            gray_scaler: None,
            gray_frame: ffmpeg::frame::Video::empty(),
            rgb_scaler: None,
            rgb_frame: ffmpeg::frame::Video::empty(),
        }
    }

    pub fn extract(
        &mut self,
        decoded: &ffmpeg::frame::Video,
        px_roi: (u32, u32, u32, u32),
        out: &mut GrayBuffer,
    ) -> Result<(), String> {
        let (rx, ry, rw, rh) = px_roi;
        let fw = decoded.width();
        let fh = decoded.height();
        if rw == 0 || rh == 0 || rx + rw > fw || ry + rh > fh {
            return Err("invalid ROI bounds for video frame".to_string());
        }

        let fmt = decoded.format();
        let (direct_luma, always_full_range) = has_direct_8bit_luma_plane(fmt);

        if direct_luma {
            let is_full_range =
                always_full_range || decoded.color_range() == ffmpeg::color::Range::JPEG;
            let stride = decoded.stride(0);
            let plane = decoded.data(0);
            out.resize_fill(rw, rh, 0);

            for row_idx in 0..rh as usize {
                let src_offset = (ry as usize + row_idx) * stride + (rx as usize);
                let src_slice = &plane[src_offset..src_offset + (rw as usize)];
                let dst_slice =
                    &mut out.data[row_idx * (rw as usize)..(row_idx + 1) * (rw as usize)];
                if is_full_range {
                    dst_slice.copy_from_slice(src_slice);
                } else {
                    for (d, &s) in dst_slice.iter_mut().zip(src_slice.iter()) {
                        *d = expand_limited_luma(s);
                    }
                }
            }
            return Ok(());
        }

        let needs_recreate = match &self.gray_scaler {
            Some((cached_fmt, cw, ch, _)) => *cached_fmt != fmt || *cw != fw || *ch != fh,
            None => true,
        };

        if needs_recreate {
            let ctx = scaling::Context::get(
                fmt,
                fw,
                fh,
                format::Pixel::GRAY8,
                fw,
                fh,
                scaling::Flags::FAST_BILINEAR,
            )
            .map_err(|e| format!("swscale GRAY8 init failed: {e}"))?;
            self.gray_scaler = Some((fmt, fw, fh, ctx));
        }

        let (_, _, _, ctx) = self.gray_scaler.as_mut().unwrap();
        ctx.run(decoded, &mut self.gray_frame)
            .map_err(|e| format!("swscale GRAY8 conversion failed: {e}"))?;

        let stride = self.gray_frame.stride(0);
        let plane = self.gray_frame.data(0);
        out.resize_fill(rw, rh, 0);

        for row_idx in 0..rh as usize {
            let src_offset = (ry as usize + row_idx) * stride + (rx as usize);
            let dst_offset = row_idx * (rw as usize);
            out.data[dst_offset..dst_offset + (rw as usize)]
                .copy_from_slice(&plane[src_offset..src_offset + (rw as usize)]);
        }

        Ok(())
    }

    /// Converts a sub-rectangle `(rx, ry, rw, rh)` of `decoded` directly from 8-bit YUV/NV12/GRAY8
    /// planes into `out_rgb` (with `(pad_x, pad_y)` border and `scale`x magnification), completely
    /// avoiding full-frame 1080p/4K `swscale` RGB conversion! Falls back to `swscale` for 10-bit/exotic formats.
    fn extract_subrect_into_rgb(
        &mut self,
        decoded: &ffmpeg::frame::Video,
        px_rect: (u32, u32, u32, u32),
        scale: u32,
        pad_x: u32,
        pad_y: u32,
        high_contrast: bool,
        out_rgb: &mut image::RgbImage,
    ) -> Result<(), String> {
        let (rx, ry, rw, rh) = px_rect;
        let fw = decoded.width();
        let fh = decoded.height();
        if rw == 0 || rh == 0 || rx + rw > fw || ry + rh > fh {
            return Err("invalid ROI bounds for RGB extraction".to_string());
        }

        let scale = scale.max(1);
        let content_w = rw * scale;
        let content_h = rh * scale;
        let ow = content_w + pad_x * 2;
        let oh = content_h + pad_y * 2;

        if out_rgb.width() != ow || out_rgb.height() != oh {
            *out_rgb = image::RgbImage::new(ow, oh);
        }
        let dst_buf = out_rgb.as_mut();
        dst_buf.fill(16);

        #[inline]
        fn enhance_channel(v: i32, hc: bool) -> u8 {
            let clamped = v.clamp(0, 255) as u32;
            if !hc {
                clamped as u8
            } else if clamped < 88 {
                ((clamped * 36) / 88) as u8
            } else {
                (36 + ((clamped - 88) * 219) / (255 - 88)).min(255) as u8
            }
        }

        let fmt = decoded.format();
        let is_jpeg_range = matches!(
            fmt,
            format::Pixel::YUVJ420P | format::Pixel::YUVJ422P | format::Pixel::YUVJ444P
        ) || decoded.color_range() == ffmpeg::color::Range::JPEG;

        let fast_planar_handled = match fmt {
            format::Pixel::YUV420P
            | format::Pixel::YUVJ420P
            | format::Pixel::YUV422P
            | format::Pixel::YUVJ422P
            | format::Pixel::YUV444P
            | format::Pixel::YUVJ444P => {
                let (ss_x, ss_y) = match fmt {
                    format::Pixel::YUV420P | format::Pixel::YUVJ420P => (1usize, 1usize),
                    format::Pixel::YUV422P | format::Pixel::YUVJ422P => (1usize, 0usize),
                    _ => (0usize, 0usize),
                };
                let y_stride = decoded.stride(0);
                let u_stride = decoded.stride(1);
                let v_stride = decoded.stride(2);
                let y_plane = decoded.data(0);
                let u_plane = decoded.data(1);
                let v_plane = decoded.data(2);

                for cy in 0..content_h {
                    let sy = (ry + cy / scale) as usize;
                    let y_row = &y_plane[sy * y_stride..];
                    let u_row = &u_plane[(sy >> ss_y) * u_stride..];
                    let v_row = &v_plane[(sy >> ss_y) * v_stride..];
                    let dst_start = (((cy + pad_y) * ow + pad_x) as usize) * 3;
                    let dst_row = &mut dst_buf[dst_start..dst_start + (content_w as usize) * 3];

                    for cx in 0..content_w {
                        let sx = (rx + cx / scale) as usize;
                        let y_val = i32::from(y_row[sx]);
                        let d = i32::from(u_row[sx >> ss_x]) - 128;
                        let e = i32::from(v_row[sx >> ss_x]) - 128;
                        let (r, g, b) = if is_jpeg_range {
                            (
                                (256 * y_val + 359 * e + 128) >> 8,
                                (256 * y_val - 88 * d - 183 * e + 128) >> 8,
                                (256 * y_val + 454 * d + 128) >> 8,
                            )
                        } else {
                            let c = (y_val - 16).max(0) * 298;
                            (
                                (c + 459 * e + 128) >> 8,
                                (c - 55 * d - 136 * e + 128) >> 8,
                                (c + 541 * d + 128) >> 8,
                            )
                        };
                        let di = (cx as usize) * 3;
                        dst_row[di] = enhance_channel(r, high_contrast);
                        dst_row[di + 1] = enhance_channel(g, high_contrast);
                        dst_row[di + 2] = enhance_channel(b, high_contrast);
                    }
                }
                true
            }
            format::Pixel::NV12 | format::Pixel::NV21 => {
                // Native output format of macOS VideoToolbox & Windows D3D11VA hardware decoders!
                let nv21 = fmt == format::Pixel::NV21;
                let y_stride = decoded.stride(0);
                let uv_stride = decoded.stride(1);
                let y_plane = decoded.data(0);
                let uv_plane = decoded.data(1);

                for cy in 0..content_h {
                    let sy = (ry + cy / scale) as usize;
                    let y_row = &y_plane[sy * y_stride..];
                    let uv_row = &uv_plane[(sy >> 1) * uv_stride..];
                    let dst_start = (((cy + pad_y) * ow + pad_x) as usize) * 3;
                    let dst_row = &mut dst_buf[dst_start..dst_start + (content_w as usize) * 3];

                    for cx in 0..content_w {
                        let sx = (rx + cx / scale) as usize;
                        let y_val = i32::from(y_row[sx]);
                        let uv_idx = (sx >> 1) * 2;
                        let (u_raw, v_raw) = if nv21 {
                            (uv_row[uv_idx + 1], uv_row[uv_idx])
                        } else {
                            (uv_row[uv_idx], uv_row[uv_idx + 1])
                        };
                        let d = i32::from(u_raw) - 128;
                        let e = i32::from(v_raw) - 128;
                        let (r, g, b) = if is_jpeg_range {
                            (
                                (256 * y_val + 359 * e + 128) >> 8,
                                (256 * y_val - 88 * d - 183 * e + 128) >> 8,
                                (256 * y_val + 454 * d + 128) >> 8,
                            )
                        } else {
                            let c = (y_val - 16).max(0) * 298;
                            (
                                (c + 459 * e + 128) >> 8,
                                (c - 55 * d - 136 * e + 128) >> 8,
                                (c + 541 * d + 128) >> 8,
                            )
                        };
                        let di = (cx as usize) * 3;
                        dst_row[di] = enhance_channel(r, high_contrast);
                        dst_row[di + 1] = enhance_channel(g, high_contrast);
                        dst_row[di + 2] = enhance_channel(b, high_contrast);
                    }
                }
                true
            }
            format::Pixel::GRAY8 => {
                let y_stride = decoded.stride(0);
                let y_plane = decoded.data(0);
                for cy in 0..content_h {
                    let sy = (ry + cy / scale) as usize;
                    let y_row = &y_plane[sy * y_stride..];
                    let dst_start = (((cy + pad_y) * ow + pad_x) as usize) * 3;
                    let dst_row = &mut dst_buf[dst_start..dst_start + (content_w as usize) * 3];
                    for cx in 0..content_w {
                        let sx = (rx + cx / scale) as usize;
                        let g = enhance_channel(i32::from(y_row[sx]), high_contrast);
                        let di = (cx as usize) * 3;
                        dst_row[di] = g;
                        dst_row[di + 1] = g;
                        dst_row[di + 2] = g;
                    }
                }
                true
            }
            _ => false,
        };

        if fast_planar_handled {
            return Ok(());
        }

        // Fallback for 10-bit / non-planar pixel formats via swscale
        let needs_recreate = match &self.rgb_scaler {
            Some((cached_fmt, cw, ch, _)) => *cached_fmt != fmt || *cw != fw || *ch != fh,
            None => true,
        };

        if needs_recreate {
            let ctx = scaling::Context::get(
                fmt,
                fw,
                fh,
                format::Pixel::RGB24,
                fw,
                fh,
                scaling::Flags::FAST_BILINEAR,
            )
            .map_err(|e| format!("swscale RGB24 init failed: {e}"))?;
            self.rgb_scaler = Some((fmt, fw, fh, ctx));
        }

        let (_, _, _, ctx) = self.rgb_scaler.as_mut().unwrap();
        ctx.run(decoded, &mut self.rgb_frame)
            .map_err(|e| format!("swscale RGB24 conversion failed: {e}"))?;

        let stride = self.rgb_frame.stride(0);
        let plane = self.rgb_frame.data(0);

        for cy in 0..content_h {
            let sy = ry + (cy / scale);
            let src_row = &plane[(sy as usize) * stride + (rx as usize) * 3..];
            let dst_row_start = (((cy + pad_y) * ow + pad_x) as usize) * 3;
            let dst_row = &mut dst_buf[dst_row_start..dst_row_start + (content_w as usize) * 3];

            for cx in 0..content_w {
                let sx = (cx / scale) as usize;
                let di = (cx as usize) * 3;
                dst_row[di] = enhance_channel(i32::from(src_row[sx * 3]), high_contrast);
                dst_row[di + 1] = enhance_channel(i32::from(src_row[sx * 3 + 1]), high_contrast);
                dst_row[di + 2] = enhance_channel(i32::from(src_row[sx * 3 + 2]), high_contrast);
            }
        }

        Ok(())
    }

    /// Converts the live video frame's ROI into a padded 3-channel `image::RgbImage` for DBNet detection.
    pub fn extract_rgb_for_ocr(
        &mut self,
        decoded: &ffmpeg::frame::Video,
        px_roi: (u32, u32, u32, u32),
        high_contrast: bool,
        out_rgb: &mut image::RgbImage,
    ) -> Result<(), String> {
        let (_, _, rw, rh) = px_roi;
        let scale = if rh < 56 && rw * 2 <= 3800 {
            2u32
        } else {
            1u32
        };
        self.extract_subrect_into_rgb(decoded, px_roi, scale, 16, 16, high_contrast, out_rgb)
    }

    /// Extracts a tightly-trimmed single-line subtitle RGB crop directly from `decoded` without
    /// bulky DBNet padding, ready for `OcrSession::recognize_line_batch` (`[N, 3, 48, W]`).
    pub fn extract_line_crop_rgb(
        &mut self,
        decoded: &ffmpeg::frame::Video,
        px_rect: (u32, u32, u32, u32),
        high_contrast: bool,
    ) -> Result<image::RgbImage, String> {
        let mut crop = image::RgbImage::new(1, 1);
        self.extract_subrect_into_rgb(decoded, px_rect, 1, 6, 2, high_contrast, &mut crop)?;
        Ok(crop)
    }
}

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

/// Maps DBNet recognized line boxes (in padded `ocr_img_size` pixel coordinates, `PAD = 16`)
/// into `RoiSignature`'s `(grid_w, grid_h)` grid coordinates with a ±1-cell safety margin.
pub fn lines_to_grid_bbox(
    lines: &[OcrLineMetric],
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

    // Detect if a new subtitle line/word appeared OUTSIDE `bbox`
    let mut outside_new_glyphs = 0u32;
    let mut outside_cells = 0u32;
    for y in 0..gh {
        for x in 0..gw {
            if (x0..x1).contains(&x) && (y0..y1).contains(&y) {
                continue;
            }
            outside_cells += 1;
            let idx = y * gw + x;
            if curr.glyph_mask[idx] != 0 && !has_neighbor_one(&confirmed.glyph_mask, gw, gh, x, y) {
                outside_new_glyphs += 1;
            }
        }
    }
    let outside_burst = outside_new_glyphs >= 12
        && ((outside_new_glyphs as f32) / (outside_cells.max(1) as f32)) >= 0.004;

    let unchanged = presence_score >= 0.58 && !text_mutated_in_place && !outside_burst;
    ActivePresence {
        presence_score,
        unchanged,
    }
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

/// Scans a single-line `SubtitleAnchor` signature horizontally to locate the tight `[trim_x, trim_w]`
/// pixel span containing actual subtitle glyphs while pruning isolated edge-hugging background poles.
/// Returns `None` in ~0.02 ms when the anchor strip contains no subtitle text!
pub fn trim_anchor_line_horizontal_span(
    sig: &RoiSignature,
    line_w: u32,
    line_h: u32,
) -> Option<(u32, u32, GridBBox)> {
    let gw = sig.grid_w as usize;
    let gh = sig.grid_h as usize;
    if gw < 8 || gh < 4 || line_w < 16 || line_h < 8 {
        return None;
    }
    if sig.glyph_count < 5 && sig.stroke_density < 0.010 {
        return None;
    }

    let use_glyphs = sig.glyph_count >= 5;
    let mut col_energy = vec![0u16; gw];
    for y in 1..(gh - 1) {
        let row_off = y * gw;
        for (x, energy) in col_energy.iter_mut().enumerate().take(gw - 1).skip(1) {
            let idx = row_off + x;
            let hit = if use_glyphs {
                u16::from(sig.glyph_mask[idx]) * 2 + u16::from(sig.stroke_mask[idx])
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
            let mut margin_glyphs = 0u32;
            let mut core_glyphs = 0u32;

            for y in 1..top_end {
                let row = y * gw;
                for x in gx_min..=gx_max {
                    top_strokes += u32::from(sig.stroke_mask[row + x]);
                    margin_glyphs += u32::from(sig.glyph_mask[row + x]);
                }
            }
            for y in bot_start..(gh - 1) {
                let row = y * gw;
                for x in gx_min..=gx_max {
                    bot_strokes += u32::from(sig.stroke_mask[row + x]);
                    margin_glyphs += u32::from(sig.glyph_mask[row + x]);
                }
            }
            for y in top_end..bot_start {
                let row = y * gw;
                for x in gx_min..=gx_max {
                    core_strokes += u32::from(sig.stroke_mask[row + x]);
                    core_glyphs += u32::from(sig.glyph_mask[row + x]);
                }
            }

            let one_margin_area = (margin_rows * span_w) as f32;
            let both_margin_area = (2 * margin_rows * span_w) as f32;
            let core_area = ((bot_start - top_end) * span_w) as f32;

            let top_s_den = (top_strokes as f32) / one_margin_area;
            let bot_s_den = (bot_strokes as f32) / one_margin_area;
            let avg_margin_s_den = 0.5 * (top_s_den + bot_s_den);
            let core_s_den = (core_strokes as f32) / core_area;

            let margin_g_den = (margin_glyphs as f32) / both_margin_area;
            let core_g_den = (core_glyphs as f32) / core_area;

            let bleeds_uniformly_top_to_bottom = top_s_den >= 0.25
                && bot_s_den >= 0.25
                && avg_margin_s_den >= core_s_den * 0.86
                && core_g_den < margin_g_den * 1.35 + 0.02;
            if bleeds_uniformly_top_to_bottom {
                return None;
            }
        }
    }

    let bbox = GridBBox {
        gx0: (gx_min.saturating_sub(1)) as u32,
        gy0: 0,
        gx1: ((gx_max + 2).min(gw)) as u32,
        gy1: sig.grid_h,
    };

    let pad_px = (line_h * 3 / 4).clamp(12, 48);
    let raw_x0 = ((gx_min as u64 * u64::from(line_w)) / (gw as u64)) as u32;
    let raw_x1 = (((gx_max + 1) as u64 * u64::from(line_w)).div_ceil(gw as u64)) as u32;
    let trim_x0 = raw_x0.saturating_sub(pad_px).min(line_w.saturating_sub(8));
    let trim_x1 = (raw_x1 + pad_px).clamp((trim_x0 + 16).min(line_w), line_w);

    Some((trim_x0, trim_x1 - trim_x0, bbox))
}

/// Fallback grayscale ROI preparation for OCR when only a buffered `GrayBuffer` is available.
pub fn prepare_hardsub_for_ocr(
    roi_gray: &GrayBuffer,
    high_contrast: bool,
    scratch: &mut GrayBuffer,
    out: &mut GrayBuffer,
) {
    if roi_gray.is_empty() {
        out.resize_fill(0, 0, 0);
        return;
    }

    let source: &GrayBuffer = if roi_gray.height < 56 && roi_gray.width * 2 <= 3800 {
        upscale_2x_bilinear(roi_gray, scratch);
        scratch
    } else {
        roi_gray
    };

    const PAD: u32 = 16;
    let ow = source.width + PAD * 2;
    let oh = source.height + PAD * 2;

    let mut border_sum: u64 = 0;
    let mut border_cnt: u64 = 0;
    let sw = source.width as usize;
    let sh = source.height as usize;
    for x in 0..sw {
        border_sum += u64::from(source.data[x]) + u64::from(source.data[(sh - 1) * sw + x]);
        border_cnt += 2;
    }
    let pad_fill = if high_contrast {
        16u8
    } else {
        ((border_sum / border_cnt.max(1)) as u8).clamp(16, 240)
    };

    out.resize_fill(ow, oh, pad_fill);

    if high_contrast {
        let mut p_low = 255u8;
        let mut p_high = 0u8;
        for &v in &source.data {
            p_low = p_low.min(v);
            p_high = p_high.max(v);
        }
        let span = u32::from(p_high.saturating_sub(p_low)).max(1);
        for y in 0..sh {
            let src_row = &source.data[y * sw..(y + 1) * sw];
            let dst_start = ((y as u32 + PAD) * ow + PAD) as usize;
            let dst_row = &mut out.data[dst_start..dst_start + sw];
            for (d, &s) in dst_row.iter_mut().zip(src_row.iter()) {
                let norm = ((u32::from(s.saturating_sub(p_low)) * 255) / span).min(255);
                *d = if norm < 96 {
                    ((norm * 40) / 96) as u8
                } else {
                    (40 + ((norm - 96) * 215) / (255 - 96)).min(255) as u8
                };
            }
        }
    } else {
        for y in 0..sh {
            let src_row = &source.data[y * sw..(y + 1) * sw];
            let dst_start = ((y as u32 + PAD) * ow + PAD) as usize;
            out.data[dst_start..dst_start + sw].copy_from_slice(src_row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        // Local `GridBBox` around the recognized subtitle (ocr_img_size = 352x128 with PAD=16)
        let lines = vec![OcrLineMetric {
            text: "我知道".to_string(),
            x: 132.0 + 16.0,
            y: 36.0 + 16.0,
            width: 56.0,
            height: 26.0,
            word_count: 1,
        }];
        let bbox = lines_to_grid_bbox(
            &lines,
            (352, 128),
            confirmed_sig.grid_w,
            confirmed_sig.grid_h,
        );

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
}
