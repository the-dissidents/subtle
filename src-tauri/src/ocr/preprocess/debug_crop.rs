use crate::ocr::OcrDebugCrop;

use super::GrayBuffer;

const DEBUG_CROP_MAX_WIDTH: u32 = 480;
const DEBUG_REC_LINE_MAX_WIDTH: u32 = 960;

fn target_dimensions(width: u32, height: u32, max_width: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (0, 0);
    }
    if width <= max_width {
        return (width, height);
    }
    let out_w = max_width;
    let out_h = ((u64::from(height) * u64::from(out_w) + u64::from(width) / 2)
        / u64::from(width))
    .max(1) as u32;
    (out_w, out_h)
}

/// Builds a compact RGBA preview of the RGB crop actually passed to the recognizer.
pub fn debug_rgba_from_rgb(
    rgb: &image::RgbImage,
    max_width: Option<u32>,
) -> (u32, u32, Vec<u8>) {
    let (sw, sh) = rgb.dimensions();
    let (width, height) = target_dimensions(sw, sh, max_width.unwrap_or(DEBUG_REC_LINE_MAX_WIDTH));
    if width == 0 || height == 0 {
        return (0, 0, Vec::new());
    }
    let src = rgb.as_raw();
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    for y in 0..height {
        let sy = ((u64::from(y) * u64::from(sh)) / u64::from(height)).min(u64::from(sh - 1)) as usize;
        for x in 0..width {
            let sx = ((u64::from(x) * u64::from(sw)) / u64::from(width)).min(u64::from(sw - 1)) as usize;
            let src_i = (sy * sw as usize + sx) * 3;
            let dst_i = (y as usize * width as usize + x as usize) * 4;
            rgba[dst_i] = src[src_i];
            rgba[dst_i + 1] = src[src_i + 1];
            rgba[dst_i + 2] = src[src_i + 2];
            rgba[dst_i + 3] = 255;
        }
    }
    (width, height, rgba)
}

/// Builds a compact RGBA preview of the RGB crop actually passed to the detector.
pub fn debug_crop_from_rgb(
    rgb: &image::RgbImage,
    time: f64,
    anchor_idx: usize,
) -> OcrDebugCrop {
    let (source_width, source_height) = rgb.dimensions();
    let (width, height, rgba) = debug_rgba_from_rgb(rgb, Some(DEBUG_CROP_MAX_WIDTH));
    OcrDebugCrop {
        time,
        anchor_idx,
        width,
        height,
        source_width,
        source_height,
        rgba,
    }
}

/// Builds a compact RGBA preview of a grayscale crop (used by the VobSub pipeline).
pub fn debug_crop_from_gray(buf: &GrayBuffer, time: f64, anchor_idx: usize) -> OcrDebugCrop {
    let (width, height) = target_dimensions(buf.width, buf.height, DEBUG_CROP_MAX_WIDTH);
    if width == 0 || height == 0 {
        return OcrDebugCrop {
            time,
            anchor_idx,
            width: 0,
            height: 0,
            source_width: buf.width,
            source_height: buf.height,
            rgba: Vec::new(),
        };
    }
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    for y in 0..height {
        let sy = ((u64::from(y) * u64::from(buf.height)) / u64::from(height))
            .min(u64::from(buf.height - 1)) as usize;
        for x in 0..width {
            let sx = ((u64::from(x) * u64::from(buf.width)) / u64::from(width))
                .min(u64::from(buf.width - 1)) as usize;
            let value = buf.data[sy * buf.width as usize + sx];
            let dst_i = (y as usize * width as usize + x as usize) * 4;
            rgba[dst_i] = value;
            rgba[dst_i + 1] = value;
            rgba[dst_i + 2] = value;
            rgba[dst_i + 3] = 255;
        }
    }
    OcrDebugCrop {
        time,
        anchor_idx,
        width,
        height,
        source_width: buf.width,
        source_height: buf.height,
        rgba,
    }
}
