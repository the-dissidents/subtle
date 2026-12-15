//! Stripped-down PP-OCRv6 detection/recognition core derived from
//! `rapidocr-core` 0.3.1 (Apache-2.0).

#![allow(
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]

mod db_postprocess;
mod det;
mod geometry;
mod image_ops;
mod model;
mod rec;
mod session;

pub use det::{DetectedLine, Detector, DetectorConfig, TextBox};
pub use geometry::Quad;
pub use model::{
    DET_MODEL, MODEL_ASSETS, ModelPaths, REC_DICT, REC_MODEL, ensure_models, missing_model_count,
};
pub use rec::{RecognizedLine, Recognizer, RecognizerConfig, TokenSpan};
pub use session::{Provider, SessionOptions};
