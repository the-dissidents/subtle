#![allow(
    clippy::cast_possible_truncation,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]

use ffmpeg::{color, format, software::scaling};
use pic_scale::{
    ImageSize, ImageStore, ImageStoreMut, ResamplingFunction, Scaler, ThreadingPolicy, WorkloadStrategy,
};
use yuv::{
    YuvBiPlanarImage, YuvConversionMode, YuvGrayImage, YuvPlanarImage, YuvRange,
    YuvStandardMatrix, yuv400_to_rgb, yuv400_to_rgba, yuv420_to_rgb, yuv420_to_rgba,
    yuv422_to_rgb, yuv422_to_rgba, yuv444_to_rgb, yuv444_to_rgba, yuv_nv12_to_rgb,
    yuv_nv12_to_rgba, yuv_nv21_to_rgb, yuv_nv21_to_rgba,
};

use crate::media::{
    frame::{self, Video as FrameVideo, VideoData},
    internal::MediaError,
};

fn internal_error(message: impl Into<String>) -> MediaError {
    MediaError::InternalError(message.into())
}

fn yuv_range(decoded: &VideoData) -> YuvRange {
    let fmt = decoded.format();
    let full = matches!(
        fmt,
        format::Pixel::YUVJ420P
            | format::Pixel::YUVJ422P
            | format::Pixel::YUVJ444P
            | format::Pixel::YUVJ440P
            | format::Pixel::GRAY8
    ) || decoded.color_range() == color::Range::JPEG;
    if full {
        YuvRange::Full
    } else {
        YuvRange::Limited
    }
}

fn yuv_matrix(decoded: &VideoData) -> YuvStandardMatrix {
    match decoded.color_space() {
        color::Space::BT709 => YuvStandardMatrix::Bt709,
        color::Space::BT2020NCL | color::Space::BT2020CL => YuvStandardMatrix::Bt2020,
        color::Space::SMPTE240M => YuvStandardMatrix::Smpte240,
        color::Space::FCC => YuvStandardMatrix::Fcc,
        _ => YuvStandardMatrix::Bt601,
    }
}

fn plane_tail(plane: &[u8], offset: usize) -> Result<&[u8], MediaError> {
    plane
        .get(offset..)
        .ok_or_else(|| internal_error("plane offset is outside the frame buffer"))
}

fn has_8bit_luma_plane(fmt: format::Pixel) -> bool {
    matches!(
        fmt,
        format::Pixel::YUV420P
            | format::Pixel::YUVJ420P
            | format::Pixel::YUV422P
            | format::Pixel::YUVJ422P
            | format::Pixel::YUV444P
            | format::Pixel::YUVJ444P
            | format::Pixel::NV12
            | format::Pixel::NV21
            | format::Pixel::GRAY8
    )
}

fn scale_rgb_nearest(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    scale: usize,
    dst: &mut Vec<u8>,
) -> Result<(usize, usize), MediaError> {
    let dst_w = src_w * scale;
    let dst_h = src_h * scale;
    dst.clear();
    dst.resize(dst_w * dst_h * 3, 0);
    let src_store = ImageStore::<u8, 3>::from_slice(src, src_w, src_h)
        .map_err(|e| internal_error(format!("failed to wrap RGB source image: {e}")))?;
    let mut dst_store = ImageStoreMut::<u8, 3>::from_slice(dst, dst_w, dst_h)
        .map_err(|e| internal_error(format!("failed to wrap RGB destination image: {e}")))?;
    let mut scaler = Scaler::new(ResamplingFunction::Nearest);
    scaler
        .set_threading_policy(ThreadingPolicy::Single)
        .set_workload_strategy(WorkloadStrategy::PreferSpeed);
    let plan = scaler
        .plan_rgb_resampling(
            ImageSize::new(src_w, src_h),
            ImageSize::new(dst_w, dst_h),
        )
        .map_err(|e| internal_error(format!("failed to plan RGB resampling: {e}")))?;
    plan.resample(&src_store, &mut dst_store)
        .map_err(|e| internal_error(format!("RGB resampling failed: {e}")))?;
    drop(dst_store);
    Ok((dst_w, dst_h))
}

fn resize_rgba(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Result<Vec<u8>, MediaError> {
    if src_w == dst_w && src_h == dst_h {
        return Ok(src.to_vec());
    }
    let src_store = ImageStore::<u8, 4>::from_slice(src, src_w, src_h)
        .map_err(|e| internal_error(format!("failed to wrap RGBA source image: {e}")))?;
    let mut dst = vec![0u8; dst_w * dst_h * 4];
    let mut dst_store = ImageStoreMut::<u8, 4>::from_slice(&mut dst, dst_w, dst_h)
        .map_err(|e| internal_error(format!("failed to wrap RGBA destination image: {e}")))?;
    let mut scaler = Scaler::new(ResamplingFunction::Bilinear);
    scaler
        .set_threading_policy(ThreadingPolicy::Single)
        .set_workload_strategy(WorkloadStrategy::PreferSpeed);
    let plan = scaler
        .plan_rgba_resampling(
            ImageSize::new(src_w, src_h),
            ImageSize::new(dst_w, dst_h),
            false,
        )
        .map_err(|e| internal_error(format!("failed to plan RGBA resampling: {e}")))?;
    plan.resample(&src_store, &mut dst_store)
        .map_err(|e| internal_error(format!("RGBA resampling failed: {e}")))?;
    drop(dst_store);
    Ok(dst)
}

/// Stateful pixel converter/cropper for decoded video frames. Uses the `yuv` crate for YUV/NV12
/// color conversion and `pic-scale` for scaling; exotic formats fall back to `swscale`.
pub struct FrameProcessor {
    gray_scaler: Option<(format::Pixel, u32, u32, scaling::Context)>,
    gray_frame: VideoData,
    rgb_scaler: Option<(format::Pixel, u32, u32, scaling::Context)>,
    rgb_frame: VideoData,
    gray_rgb_scratch: Vec<u8>,
    rgb_scratch: Vec<u8>,
    scaled_scratch: Vec<u8>,
}

impl Default for FrameProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameProcessor {
    pub fn new() -> Self {
        Self {
            gray_scaler: None,
            gray_frame: VideoData::empty(),
            rgb_scaler: None,
            rgb_frame: VideoData::empty(),
            gray_rgb_scratch: Vec::new(),
            rgb_scratch: Vec::new(),
            scaled_scratch: Vec::new(),
        }
    }

    /// Extracts an ROI grayscale slice, using the `yuv` crate for 8-bit luma range conversion.
    pub fn extract_gray_into(
        &mut self,
        frame: &FrameVideo,
        px_roi: (u32, u32, u32, u32),
        out: &mut Vec<u8>,
    ) -> Result<(), MediaError> {
        let decoded = &frame.decoded;
        let (rx, ry, rw, rh) = px_roi;
        let fw = decoded.width();
        let fh = decoded.height();
        if rw == 0 || rh == 0 || rx + rw > fw || ry + rh > fh {
            return Err(internal_error("invalid ROI bounds for video frame"));
        }

        let fmt = decoded.format();
        let out_len = (rw as usize) * (rh as usize);
        if has_8bit_luma_plane(fmt) {
            let y_stride = decoded.stride(0);
            let y_plane = plane_tail(
                decoded.data(0),
                (ry as usize) * y_stride + (rx as usize),
            )?;
            let gray = YuvGrayImage {
                y_plane,
                y_stride: y_stride as u32,
                width: rw,
                height: rh,
            };
            let rgb_len = out_len * 3;
            self.gray_rgb_scratch.clear();
            self.gray_rgb_scratch.resize(rgb_len, 0);
            yuv400_to_rgb(
                &gray,
                &mut self.gray_rgb_scratch,
                rw * 3,
                yuv_range(decoded),
                yuv_matrix(decoded),
            )
            .map_err(|e| internal_error(format!("YUV luma conversion failed: {e}")))?;
            out.clear();
            out.resize(out_len, 0);
            let (pixels, _) = self.gray_rgb_scratch.as_chunks::<3>();
            for (dst, src) in out.iter_mut().zip(pixels) {
                *dst = src[0];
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
            .map_err(|e| internal_error(format!("swscale GRAY8 init failed: {e}")))?;
            self.gray_scaler = Some((fmt, fw, fh, ctx));
        }
        let (_, _, _, ctx) = self.gray_scaler.as_mut().unwrap();
        ctx.run(decoded, &mut self.gray_frame)
            .map_err(|e| internal_error(format!("swscale GRAY8 conversion failed: {e}")))?;
        let stride = self.gray_frame.stride(0);
        let plane = self.gray_frame.data(0);
        out.clear();
        out.resize(out_len, 0);
        for row_idx in 0..rh as usize {
            let src_offset = (ry as usize + row_idx) * stride + (rx as usize);
            let dst_offset = row_idx * (rw as usize);
            out[dst_offset..dst_offset + (rw as usize)]
                .copy_from_slice(&plane[src_offset..src_offset + (rw as usize)]);
        }
        Ok(())
    }

    /// Output dimensions for [`Self::extract_rgb_into`].
    #[must_use]
    pub fn rgb_output_size(
        px_rect: (u32, u32, u32, u32),
        scale: u32,
        pad_x: u32,
        pad_y: u32,
    ) -> (u32, u32) {
        let (_, _, rw, rh) = px_rect;
        let scale = scale.max(1);
        (rw * scale + pad_x * 2, rh * scale + pad_y * 2)
    }

    /// Converts the cropped ROI into packed RGB using the `yuv` crate, optionally scales it with
    /// `pic-scale`, and copies it into the padded destination buffer.
    pub fn extract_rgb_into(
        &mut self,
        frame: &FrameVideo,
        px_rect: (u32, u32, u32, u32),
        scale: u32,
        pad_x: u32,
        pad_y: u32,
        out_rgb: &mut [u8],
    ) -> Result<(), MediaError> {
        let decoded = &frame.decoded;
        let (rx, ry, rw, rh) = px_rect;
        let fw = decoded.width();
        let fh = decoded.height();
        if rw == 0 || rh == 0 || rx + rw > fw || ry + rh > fh {
            return Err(internal_error("invalid ROI bounds for video frame"));
        }
        let scale = scale.max(1);
        let content_w = rw * scale;
        let content_h = rh * scale;
        let ow = content_w + pad_x * 2;
        let oh = content_h + pad_y * 2;
        let expected_len = (ow as usize) * (oh as usize) * 3;
        if out_rgb.len() < expected_len {
            return Err(internal_error("RGB output buffer is too small"));
        }

        let converted = convert_roi_rgb(
            decoded,
            px_rect,
            &mut self.rgb_scratch,
            &mut self.rgb_scaler,
            &mut self.rgb_frame,
        )?;
        if !converted {
            return Err(internal_error("unsupported pixel format for RGB conversion"));
        }
        let (scaled_w, scaled_h) = if scale == 1 {
            (rw as usize, rh as usize)
        } else {
            scale_rgb_nearest(
                &self.rgb_scratch,
                rw as usize,
                rh as usize,
                scale as usize,
                &mut self.scaled_scratch,
            )?
        };
        let source = if scale == 1 {
            self.rgb_scratch.as_slice()
        } else {
            self.scaled_scratch.as_slice()
        };

        let dst_buf = &mut out_rgb[..expected_len];
        dst_buf.fill(16);
        let row_bytes = scaled_w * 3;
        for cy in 0..scaled_h {
            let src_row = &source[cy * row_bytes..(cy + 1) * row_bytes];
            let dst_start = (((cy + pad_y as usize) * ow as usize) + pad_x as usize) * 3;
            dst_buf[dst_start..dst_start + row_bytes].copy_from_slice(src_row);
        }
        Ok(())
    }
}

/// Converts the cropped ROI of `decoded` into packed RGB using the `yuv` crate.
fn convert_roi_rgb(
    decoded: &VideoData,
    px_rect: (u32, u32, u32, u32),
    out: &mut Vec<u8>,
    rgb_scaler: &mut Option<(format::Pixel, u32, u32, scaling::Context)>,
    rgb_frame: &mut VideoData,
) -> Result<bool, MediaError> {
    let (rx, ry, rw, rh) = px_rect;
    let fw = decoded.width();
    let fh = decoded.height();
    let fmt = decoded.format();
    let range = yuv_range(decoded);
    let matrix = yuv_matrix(decoded);
    let out_len = (rw as usize) * (rh as usize) * 3;
    out.clear();
    out.resize(out_len, 0);

    match fmt {
        format::Pixel::YUV420P
        | format::Pixel::YUVJ420P
        | format::Pixel::YUV422P
        | format::Pixel::YUVJ422P
        | format::Pixel::YUV444P
        | format::Pixel::YUVJ444P => {
            let (ss_x, ss_y) = match fmt {
                format::Pixel::YUV420P | format::Pixel::YUVJ420P => (1u32, 1u32),
                format::Pixel::YUV422P | format::Pixel::YUVJ422P => (1u32, 0u32),
                _ => (0u32, 0u32),
            };
            let y_stride = decoded.stride(0);
            let u_stride = decoded.stride(1);
            let v_stride = decoded.stride(2);
            let y_plane = plane_tail(
                decoded.data(0),
                (ry as usize) * y_stride + (rx as usize),
            )?;
            let u_plane = plane_tail(
                decoded.data(1),
                ((ry >> ss_y) as usize) * u_stride + ((rx >> ss_x) as usize),
            )?;
            let v_plane = plane_tail(
                decoded.data(2),
                ((ry >> ss_y) as usize) * v_stride + ((rx >> ss_x) as usize),
            )?;
            let planar = YuvPlanarImage {
                y_plane,
                y_stride: y_stride as u32,
                u_plane,
                u_stride: u_stride as u32,
                v_plane,
                v_stride: v_stride as u32,
                width: rw,
                height: rh,
            };
            let stride = rw * 3;
            match fmt {
                format::Pixel::YUV420P | format::Pixel::YUVJ420P => {
                    yuv420_to_rgb(&planar, out, stride, range, matrix)
                }
                format::Pixel::YUV422P | format::Pixel::YUVJ422P => {
                    yuv422_to_rgb(&planar, out, stride, range, matrix)
                }
                _ => yuv444_to_rgb(&planar, out, stride, range, matrix),
            }
            .map_err(|e| internal_error(format!("YUV RGB conversion failed: {e}")))?;
            Ok(true)
        }
        format::Pixel::NV12 | format::Pixel::NV21 => {
            let nv21 = fmt == format::Pixel::NV21;
            let y_stride = decoded.stride(0);
            let uv_stride = decoded.stride(1);
            let y_plane = plane_tail(
                decoded.data(0),
                (ry as usize) * y_stride + (rx as usize),
            )?;
            let uv_plane = plane_tail(
                decoded.data(1),
                ((ry >> 1) as usize) * uv_stride + ((rx >> 1) as usize) * 2,
            )?;
            let biplanar = YuvBiPlanarImage {
                y_plane,
                y_stride: y_stride as u32,
                uv_plane,
                uv_stride: uv_stride as u32,
                width: rw,
                height: rh,
            };
            let stride = rw * 3;
            if nv21 {
                yuv_nv21_to_rgb(
                    &biplanar,
                    out,
                    stride,
                    range,
                    matrix,
                    YuvConversionMode::Balanced,
                )
            } else {
                yuv_nv12_to_rgb(
                    &biplanar,
                    out,
                    stride,
                    range,
                    matrix,
                    YuvConversionMode::Balanced,
                )
            }
            .map_err(|e| internal_error(format!("NV12/NV21 RGB conversion failed: {e}")))?;
            Ok(true)
        }
        format::Pixel::GRAY8 => {
            let y_stride = decoded.stride(0);
            let y_plane = plane_tail(
                decoded.data(0),
                (ry as usize) * y_stride + (rx as usize),
            )?;
            let gray = YuvGrayImage {
                y_plane,
                y_stride: y_stride as u32,
                width: rw,
                height: rh,
            };
            yuv400_to_rgb(&gray, out, rw * 3, range, matrix)
                .map_err(|e| internal_error(format!("gray RGB conversion failed: {e}")))?;
            Ok(true)
        }
        _ => {
            // Unsupported formats (e.g. 10-bit) fall back to swscale for the full frame, then
            // crop the requested sub-rectangle.
            let needs_recreate = match rgb_scaler {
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
                .map_err(|e| internal_error(format!("swscale RGB24 init failed: {e}")))?;
                *rgb_scaler = Some((fmt, fw, fh, ctx));
            }
            let (_, _, _, ctx) = rgb_scaler.as_mut().unwrap();
            ctx.run(decoded, rgb_frame)
                .map_err(|e| internal_error(format!("swscale RGB24 conversion failed: {e}")))?;
            let stride = rgb_frame.stride(0);
            let plane = rgb_frame.data(0);
            for row in 0..rh as usize {
                let src_start = (ry as usize + row) * stride + (rx as usize) * 3;
                let dst_start = row * (rw as usize) * 3;
                out[dst_start..dst_start + (rw as usize) * 3]
                    .copy_from_slice(&plane[src_start..src_start + (rw as usize) * 3]);
            }
            Ok(true)
        }
    }
}

/// Scales a decoded frame to packed RGBA bytes using `yuv` conversion and `pic-scale` resampling.
pub fn scale_to_rgba(
    frame: &frame::Video,
    out_w: u32,
    out_h: u32,
) -> Result<Vec<u8>, MediaError> {
    let decoded = &frame.decoded;
    let fw = decoded.width();
    let fh = decoded.height();
    if fw == 0 || fh == 0 || out_w == 0 || out_h == 0 {
        return Err(internal_error("invalid dimensions for preview scaling"));
    }
    let stride = fw * 4;
    let mut rgba = vec![0u8; (fw as usize) * (fh as usize) * 4];
    let fmt = decoded.format();
    let range = yuv_range(decoded);
    let matrix = yuv_matrix(decoded);

    let converted = match fmt {
        format::Pixel::YUV420P
        | format::Pixel::YUVJ420P
        | format::Pixel::YUV422P
        | format::Pixel::YUVJ422P
        | format::Pixel::YUV444P
        | format::Pixel::YUVJ444P => {
            let (u_stride, v_stride) = (decoded.stride(1), decoded.stride(2));
            let planar = YuvPlanarImage {
                y_plane: decoded.data(0),
                y_stride: decoded.stride(0) as u32,
                u_plane: decoded.data(1),
                u_stride: u_stride as u32,
                v_plane: decoded.data(2),
                v_stride: v_stride as u32,
                width: fw,
                height: fh,
            };
            match fmt {
                format::Pixel::YUV420P | format::Pixel::YUVJ420P => {
                    yuv420_to_rgba(&planar, &mut rgba, stride, range, matrix)
                }
                format::Pixel::YUV422P | format::Pixel::YUVJ422P => {
                    yuv422_to_rgba(&planar, &mut rgba, stride, range, matrix)
                }
                _ => yuv444_to_rgba(&planar, &mut rgba, stride, range, matrix),
            }
            .map_err(|e| internal_error(format!("YUV RGBA conversion failed: {e}")))?;
            true
        }
        format::Pixel::NV12 | format::Pixel::NV21 => {
            let uv_stride = decoded.stride(1);
            let biplanar = YuvBiPlanarImage {
                y_plane: decoded.data(0),
                y_stride: decoded.stride(0) as u32,
                uv_plane: decoded.data(1),
                uv_stride: uv_stride as u32,
                width: fw,
                height: fh,
            };
            if fmt == format::Pixel::NV21 {
                yuv_nv21_to_rgba(
                    &biplanar,
                    &mut rgba,
                    stride,
                    range,
                    matrix,
                    YuvConversionMode::Balanced,
                )
            } else {
                yuv_nv12_to_rgba(
                    &biplanar,
                    &mut rgba,
                    stride,
                    range,
                    matrix,
                    YuvConversionMode::Balanced,
                )
            }
            .map_err(|e| internal_error(format!("NV12/NV21 RGBA conversion failed: {e}")))?;
            true
        }
        format::Pixel::GRAY8 => {
            let gray = YuvGrayImage {
                y_plane: decoded.data(0),
                y_stride: decoded.stride(0) as u32,
                width: fw,
                height: fh,
            };
            yuv400_to_rgba(&gray, &mut rgba, stride, range, matrix)
                .map_err(|e| internal_error(format!("gray RGBA conversion failed: {e}")))?;
            true
        }
        _ => false,
    };

    if !converted {
        let mut scaler = scaling::Context::get(
            fmt,
            fw,
            fh,
            format::Pixel::RGBA,
            fw,
            fh,
            scaling::Flags::FAST_BILINEAR,
        )
        .map_err(|e| internal_error(format!("swscale RGBA init failed: {e}")))?;
        let mut rgba_frame = VideoData::empty();
        scaler
            .run(decoded, &mut rgba_frame)
            .map_err(|e| internal_error(format!("swscale RGBA conversion failed: {e}")))?;
        let src_stride = rgba_frame.stride(0);
        let src_plane = rgba_frame.data(0);
        for y in 0..fh as usize {
            let start = y * src_stride;
            let dst_start = y * (fw as usize) * 4;
            rgba[dst_start..dst_start + (fw as usize) * 4]
                .copy_from_slice(&src_plane[start..start + (fw as usize) * 4]);
        }
    }

    resize_rgba(
        &rgba,
        fw as usize,
        fh as usize,
        out_w as usize,
        out_h as usize,
    )
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::frame::FrameMetadata;
    use crate::media::units;

    fn make_yuv420_frame(width: u32, height: u32, y: u8) -> FrameVideo {
        let mut decoded = VideoData::new(format::Pixel::YUV420P, width, height);
        let y_stride = decoded.stride(0);
        for row in 0..height as usize {
            let start = row * y_stride;
            decoded.data_mut(0)[start..start + width as usize].fill(y);
        }
        let cw = width.div_ceil(2) as usize;
        let ch = height.div_ceil(2) as usize;
        let u_stride = decoded.stride(1);
        let v_stride = decoded.stride(2);
        for row in 0..ch {
            let u_start = row * u_stride;
            let v_start = row * v_stride;
            decoded.data_mut(1)[u_start..u_start + cw].fill(128);
            decoded.data_mut(2)[v_start..v_start + cw].fill(128);
        }
        FrameVideo {
            meta: FrameMetadata {
                byte_pos: 0,
                pkt_pos: -1,
                time: units::Seconds(0.0),
            },
            decoded,
        }
    }

    #[test]
    fn preview_scales_yuv_to_rgba_with_libraries() {
        let frame = make_yuv420_frame(8, 6, 235);
        let rgba = scale_to_rgba(&frame, 4, 4).expect("preview conversion");
        assert_eq!(rgba.len(), 4 * 4 * 4);
        assert!(rgba[0] > 220 && rgba[1] > 220 && rgba[2] > 220);
        assert_eq!(rgba[3], 255);
    }

    #[test]
    fn rgb_roi_extraction_uses_yuv_conversion_and_padding() {
        let frame = make_yuv420_frame(8, 6, 200);
        let mut processor = FrameProcessor::new();
        let rect = (2, 1, 4, 4);
        let (ow, oh) = FrameProcessor::rgb_output_size(rect, 2, 2, 2);
        let mut out = vec![0u8; (ow * oh * 3) as usize];
        processor
            .extract_rgb_into(&frame, rect, 2, 2, 2, &mut out)
            .expect("RGB extraction");
        assert_eq!((ow, oh), (12, 12));
        assert_eq!(out[0], 16);
        let center = ((6 * ow + 6) * 3) as usize;
        assert!(out[center] > 150);
    }
}
