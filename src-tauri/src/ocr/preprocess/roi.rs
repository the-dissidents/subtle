use ffmpeg::{format, software::scaling};

use crate::ocr::OcrRoi;

use super::gray::{GrayBuffer, upscale_2x_bilinear};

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
