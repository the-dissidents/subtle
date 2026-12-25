use anyhow::{Result, bail};
use image::RgbImage;
use log::info;
use ndarray::Array4;
use ort::{session::Session, value::TensorRef};

use crate::{
    db_postprocess::{DbPostProcess, DbPostProcessConfig},
    geometry::Quad,
    image_ops::{
        apply_vertical_padding, prepare_det_input, resize_image_within_bounds, rgb_to_nchw,
    },
    model::ModelPaths,
    session::{SessionOptions, build_session},
};

#[derive(Clone, Debug)]
pub struct DetectorConfig {
    pub limit_side_len: u32,
    pub min_side_len: u32,
    pub max_side_len: u32,
    pub min_height: u32,
    pub width_height_ratio: f32,
    pub mean: [f32; 3],
    pub std: [f32; 3],
    pub thresh: f32,
    pub box_thresh: f32,
    pub max_candidates: usize,
    pub unclip_ratio: f32,
    pub min_size: u32,
}

impl DetectorConfig {
    #[must_use]
    pub fn ppocr_v6(max_side_len: u32) -> Self {
        Self {
            limit_side_len: max_side_len,
            min_side_len: 48,
            max_side_len,
            min_height: 48,
            width_height_ratio: 8.0,
            mean: [0.5, 0.5, 0.5],
            std: [0.5, 0.5, 0.5],
            thresh: 0.34,
            box_thresh: 0.56,
            max_candidates: 1000,
            unclip_ratio: 0.8,
            min_size: 3,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TextBox {
    pub quad: Quad,
    pub score: f32,
}

#[derive(Clone, Debug)]
pub struct DetectedLine {
    pub bbox: Quad,
    pub score: f32,
    pub crop: RgbImage,
}

pub struct Detector {
    session: Session,
    config: DetectorConfig,
    postprocess: DbPostProcess,
}

impl Detector {
    /// Loads the detection ONNX session from `paths`.
    ///
    /// # Errors
    ///
    /// Returns an error if the ONNX session cannot be initialized or the model file
    /// cannot be loaded.
    pub fn new(
        paths: &ModelPaths,
        config: DetectorConfig,
        session: SessionOptions,
    ) -> Result<Self> {
        let session = build_session(&paths.det, session)?;
        info!(
            "ocr-core: detector ready (limit_side={}, min_side={}, thresh={:.2}, box_thresh={:.2}, unclip={:.2})",
            config.limit_side_len,
            config.min_side_len,
            config.thresh,
            config.box_thresh,
            config.unclip_ratio
        );
        let postprocess = DbPostProcess::new(DbPostProcessConfig {
            thresh: config.thresh,
            box_thresh: config.box_thresh,
            max_candidates: config.max_candidates,
            unclip_ratio: config.unclip_ratio,
            min_size: config.min_size,
        });
        Ok(Self {
            session,
            config,
            postprocess,
        })
    }

    /// Detects text boxes in `image`. Returned boxes are in original image coordinates.
    ///
    /// # Errors
    ///
    /// Returns an error if resizing, inference, or `DBNet` postprocessing fails.
    pub fn detect_boxes(&mut self, image: &RgbImage) -> Result<Vec<TextBox>> {
        let (resized, ratio_w, ratio_h) =
            resize_image_within_bounds(image, self.config.min_side_len, self.config.max_side_len)?;
        let (det_image, padding_top) = apply_vertical_padding(
            &resized,
            self.config.width_height_ratio,
            self.config.min_height,
        );
        let candidates = self.detect_candidates(&det_image)?;
        Ok(candidates
            .into_iter()
            .map(|(mut quad, score)| {
                map_back(&mut quad, ratio_w, ratio_h, padding_top, image.dimensions());
                TextBox { quad, score }
            })
            .collect())
    }

    /// Detects text boxes, crops each box from the detector's resized image, and
    /// returns boxes mapped back to original input coordinates.
    ///
    /// # Errors
    ///
    /// Returns an error if resizing, inference, `DBNet` postprocessing, or cropping fails.
    pub fn detect_and_crop(&mut self, image: &RgbImage) -> Result<Vec<DetectedLine>> {
        let (resized, ratio_w, ratio_h) =
            resize_image_within_bounds(image, self.config.min_side_len, self.config.max_side_len)?;
        let (det_image, padding_top) = apply_vertical_padding(
            &resized,
            self.config.width_height_ratio,
            self.config.min_height,
        );
        let candidates = self.detect_candidates(&det_image)?;
        let mut out = Vec::with_capacity(candidates.len());
        for (mut quad, score) in candidates {
            map_back(&mut quad, ratio_w, ratio_h, padding_top, image.dimensions());
            // Crop from the original-resolution image after mapping boxes back so small glyphs
            // retain detail instead of being cropped from the downscaled detector input.
            // Subtitle lines are effectively unrotated, so use the axis-aligned bounding box
            // and skip perspective resampling. Give the recognizer a little horizontal margin
            // so thin leading/trailing glyphs (e.g. a leading "I") are not clipped out.
            let Some((x, y, width, height)) =
                expanded_crop_bounds(&quad, image.width(), image.height())
            else {
                continue;
            };
            let crop = image::imageops::crop_imm(image, x, y, width, height).to_image();
            out.push(DetectedLine {
                bbox: quad,
                score,
                crop,
            });
        }
        Ok(out)
    }

    fn detect_candidates(&mut self, det_image: &RgbImage) -> Result<Vec<(Quad, f32)>> {
        let input = prepare_det_input(det_image, self.config.limit_side_len);
        let tensor: Array4<f32> = rgb_to_nchw(&input.image, self.config.mean, self.config.std);
        let tensor_ref = TensorRef::from_array_view(&tensor)
            .map_err(|e| anyhow::anyhow!("failed to build detection input tensor: {e}"))?;
        let outputs = self
            .session
            .run(ort::inputs![tensor_ref])
            .map_err(|e| anyhow::anyhow!("detection ONNX inference failed: {e}"))?;
        let first = outputs
            .values()
            .next()
            .ok_or_else(|| anyhow::anyhow!("detection model returned no output tensor"))?;
        let array = first
            .try_extract_array::<f32>()
            .map_err(|e| anyhow::anyhow!("failed to extract detection tensor: {e}"))?
            .to_owned();
        if array.ndim() != 4 {
            bail!(
                "detection output must have rank 4, got rank {}",
                array.ndim()
            );
        }
        let candidates = self.postprocess.process(
            array,
            input.image.width(),
            input.image.height(),
        )?;
        let (content_w, content_h) = input.content_size;
        let (pad_left, pad_top) = input.pad_offset;
        let scale_x = det_image.width() as f32 / content_w.max(1) as f32;
        let scale_y = det_image.height() as f32 / content_h.max(1) as f32;
        Ok(candidates
            .into_iter()
            .filter_map(|candidate| {
                let mut quad = candidate.bbox;
                for point in &mut quad.points {
                    point[0] = (point[0] - pad_left as f32).max(0.0) * scale_x;
                    point[1] = (point[1] - pad_top as f32).max(0.0) * scale_y;
                }
                if quad.width_f32() <= 1.0 || quad.height_f32() <= 1.0 {
                    return None;
                }
                Some((quad, candidate.score))
            })
            .collect())
    }
}

/// Returns the clipped `(x, y, width, height)` axis-aligned crop rectangle for a detected quad,
/// expanded horizontally by a fraction of the line height on both sides.
fn expanded_crop_bounds(
    quad: &Quad,
    image_w: u32,
    image_h: u32,
) -> Option<(u32, u32, u32, u32)> {
    const HORIZONTAL_PADDING_RATIO: f32 = 0.50;
    if image_w == 0 || image_h == 0 {
        return None;
    }
    let (x0, y0, x1, y1) = quad.axis_aligned_bounds();
    let pad = (quad.height_f32() * HORIZONTAL_PADDING_RATIO).ceil() as u32;
    let x0 = x0.min(image_w).saturating_sub(pad);
    let x1 = x1.min(image_w).saturating_add(pad).min(image_w);
    let y0 = y0.min(image_h);
    let y1 = y1.min(image_h);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some((x0, y0, x1 - x0, y1 - y0))
}

fn map_back(quad: &mut Quad, ratio_w: f32, ratio_h: f32, padding_top: u32, size: (u32, u32)) {
    if padding_top > 0 {
        for point in &mut quad.points {
            point[1] -= padding_top as f32;
        }
    }
    quad.scale(ratio_w, ratio_h);
    quad.clip(size.0, size.1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expanded_crop_bounds_adds_horizontal_margin_and_clips() {
        let quad = Quad::from_xyxy(10.0, 10.0, 40.0, 30.0);
        assert_eq!(
            expanded_crop_bounds(&quad, 100, 100),
            Some((0, 10, 50, 20))
        );

        let near_edge = Quad::from_xyxy(0.0, 0.0, 20.0, 10.0);
        assert_eq!(
            expanded_crop_bounds(&near_edge, 100, 100),
            Some((0, 0, 25, 10))
        );

        let degenerate = Quad::from_xyxy(10.0, 10.0, 10.0, 10.0);
        assert_eq!(expanded_crop_bounds(&degenerate, 100, 100), None);
    }

    #[test]
    fn axis_aligned_crop_preserves_source_pixels() {
        let mut img = RgbImage::from_pixel(20, 20, image::Rgb([0, 0, 0]));
        for y in 5..15 {
            for x in 4..16 {
                img.put_pixel(x, y, image::Rgb([200, 100, 50]));
            }
        }
        let quad = Quad::from_xyxy(6.0, 6.0, 14.0, 14.0);
        let (x, y, width, height) = expanded_crop_bounds(&quad, 20, 20).expect("crop bounds");
        let crop = image::imageops::crop_imm(&img, x, y, width, height).to_image();
        assert_eq!(crop.dimensions(), (16, 8));
        assert_eq!(crop.get_pixel(2, 0).0, [200, 100, 50]);
        assert_eq!(crop.get_pixel(0, 0).0, [0, 0, 0]);
    }
}
