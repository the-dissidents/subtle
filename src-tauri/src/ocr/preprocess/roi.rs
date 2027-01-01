use crate::media::frame::Video as FrameVideo;
use crate::media::pixel::FrameProcessor;
use crate::ocr::OcrRoi;

use super::gray::GrayBuffer;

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

/// Extracts ROI grayscale slices during fast frame-difference scanning and padded 3-channel RGB
/// ROI crops on demand when OCR is triggered, using the shared media frame processor.
pub struct RoiExtractor {
    processor: FrameProcessor,
}

impl RoiExtractor {
    pub fn new() -> Self {
        Self {
            processor: FrameProcessor::new(),
        }
    }

    pub fn extract(
        &mut self,
        frame: &FrameVideo,
        px_roi: (u32, u32, u32, u32),
        out: &mut GrayBuffer,
    ) -> Result<(), String> {
        let (_, _, rw, rh) = px_roi;
        self.processor
            .extract_gray_into(frame, px_roi, &mut out.data)
            .map_err(|e| e.to_string())?;
        out.width = rw;
        out.height = rh;
        Ok(())
    }

    fn extract_subrect_into_rgb(
        &mut self,
        frame: &FrameVideo,
        px_rect: (u32, u32, u32, u32),
        scale: u32,
        pad_x: u32,
        pad_y: u32,
        out_rgb: &mut image::RgbImage,
    ) -> Result<(), String> {
        let (ow, oh) = FrameProcessor::rgb_output_size(px_rect, scale, pad_x, pad_y);
        if out_rgb.width() != ow || out_rgb.height() != oh {
            *out_rgb = image::RgbImage::new(ow, oh);
        }
        self.processor
            .extract_rgb_into(
                frame,
                px_rect,
                scale,
                pad_x,
                pad_y,
                out_rgb.as_mut(),
            )
            .map_err(|e| e.to_string())
    }

    /// Converts the live video frame's ROI into a padded 3-channel `image::RgbImage` for DBNet detection.
    pub fn extract_rgb_for_ocr(
        &mut self,
        frame: &FrameVideo,
        px_roi: (u32, u32, u32, u32),
        out_rgb: &mut image::RgbImage,
    ) -> Result<(), String> {
        let (_, _, rw, rh) = px_roi;
        let scale = if rh < 56 && rw * 2 <= 3800 {
            2u32
        } else {
            1u32
        };
        self.extract_subrect_into_rgb(frame, px_roi, scale, 16, 16, out_rgb)
    }

    /// Extracts a raw, unenhanced RGB crop of an exact frame rectangle for visual metadata sampling.
    pub fn extract_rgb_unenhanced(
        &mut self,
        frame: &FrameVideo,
        px_rect: (u32, u32, u32, u32),
        out_rgb: &mut image::RgbImage,
    ) -> Result<(), String> {
        self.extract_subrect_into_rgb(frame, px_rect, 1, 0, 0, out_rgb)
    }
}
