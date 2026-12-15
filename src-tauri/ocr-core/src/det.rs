use std::time::Instant;

use anyhow::{Result, bail};
use image::RgbImage;
use log::{debug, info};
use ndarray::Array4;
use ort::{session::Session, value::TensorRef};

use crate::{
    db_postprocess::{DbPostProcess, DbPostProcessConfig},
    geometry::Quad,
    image_ops::{
        apply_vertical_padding, crop_perspective, resize_image_within_bounds,
        resize_to_multiple_for_det, rgb_to_nchw,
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
            unclip_ratio: 1.6,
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
            let crop = crop_perspective(&det_image, &quad)?;
            map_back(&mut quad, ratio_w, ratio_h, padding_top, image.dimensions());
            out.push(DetectedLine {
                bbox: quad,
                score,
                crop,
            });
        }
        Ok(out)
    }

    fn detect_candidates(&mut self, det_image: &RgbImage) -> Result<Vec<(Quad, f32)>> {
        let input = resize_to_multiple_for_det(det_image, self.config.limit_side_len);
        let started = Instant::now();
        let tensor: Array4<f32> = rgb_to_nchw(&input, self.config.mean, self.config.std);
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
        let candidates = self
            .postprocess
            .process(array, det_image.width(), det_image.height())?;
        debug!(
            "ocr-core: detection on {}x{} (input {}x{}) -> {} boxes in {:.2} ms",
            det_image.width(),
            det_image.height(),
            input.width(),
            input.height(),
            candidates.len(),
            started.elapsed().as_secs_f64() * 1000.0
        );
        Ok(candidates
            .into_iter()
            .map(|candidate| (candidate.bbox, candidate.score))
            .collect())
    }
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
