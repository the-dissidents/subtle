use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use log::{debug, info};

use subtle_ocr_core::{
    Detector, DetectorConfig, ModelPaths, Provider, RecognizedLine, Recognizer, RecognizerConfig,
    SessionOptions, ensure_models, missing_model_count,
};

use crate::ocr::preprocess::GrayBuffer;

use super::types::{DetectedTextBox, OcrFrameOutput, OcrLineBox, OcrTextBlock};

fn log_frame_result(blocks: &[OcrTextBlock], started: Instant) {
    let mut summary = String::new();
    for (idx, block) in blocks.iter().enumerate() {
        if idx > 0 {
            summary.push_str(", ");
        }
        let _ = write!(summary, "{:?} ({:.3})", block.text, block.confidence);
    }
    debug!(
        "ocr: frame blocks=[{summary}] time={:.1} ms",
        started.elapsed().as_secs_f64() * 1000.0
    );
}

pub(crate) fn resolve_model_cache_dir() -> std::path::PathBuf {
    if let Ok(exe_path) = std::env::current_exe()
        && let Some(exe_dir) = exe_path.parent()
    {
        // Support bundling inside macOS `.app/Contents/Resources/ocr-models` or portable folder
        for candidate in [
            exe_dir.join("ocr-models"),
            exe_dir.join("../Resources/ocr-models"),
        ] {
            if candidate.is_dir() {
                return candidate;
            }
        }
    }
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("com.haha.subtle")
        .join("ocr-models")
}

pub struct OcrSession {
    model_paths: ModelPaths,
    intra_threads: usize,
    full_det: Option<Detector>,
    det_only: Option<Detector>,
    recognizer: Option<Recognizer>,
    rgb_scratch: image::RgbImage,
}

impl OcrSession {
    pub fn create<F>(requested_lang: &str, mut on_notice: F) -> Result<Self, String>
    where
        F: FnMut(String),
    {
        let cache_dir = resolve_model_cache_dir();
        let missing = missing_model_count(&cache_dir);
        info!(
            "ocr: initializing session (lang={}, cache_dir={}, missing_assets={missing})",
            requested_lang.trim(),
            cache_dir.display()
        );
        if missing > 0 {
            on_notice(format!(
                "首次运行正在自动下载自包含多语种 ONNX OCR 模型（共 {missing} 个文件，约 30 MB，缓存在本地后永久免下载）…"
            ));
        }
        let model_paths = ensure_models(&cache_dir).map_err(|e| {
            format!(
                "准备本地 ONNX OCR 模型失败（目录：{}）：{e}",
                cache_dir.display()
            )
        })?;
        let intra_threads = (num_cpus::get() / 2).clamp(2, 6);
        let provider = provider_override().unwrap_or(Provider::Auto);
        info!(
            "ocr: session ready (intra_threads={intra_threads}, provider={provider:?}, det={}, rec={}, dict={})",
            model_paths.det.display(),
            model_paths.rec.display(),
            model_paths.dict.display()
        );
        Ok(Self {
            model_paths,
            intra_threads,
            full_det: None,
            det_only: None,
            recognizer: None,
            rgb_scratch: image::RgbImage::new(1, 1),
        })
    }

    fn session_options(&self) -> SessionOptions {
        SessionOptions {
            intra_threads: self.intra_threads,
            inter_threads: 1,
            provider: provider_override().unwrap_or(Provider::Auto),
        }
    }

    fn ensure_full_det(&mut self) -> Result<&mut Detector, String> {
        if self.full_det.is_none() {
            let started = Instant::now();
            info!("ocr: creating full-image detector (max_side=1280)");
            let detector = Detector::new(
                &self.model_paths,
                DetectorConfig::ppocr_v6(1280),
                self.session_options(),
            )
            .map_err(|e| format!("初始化 ONNX OCR 检测会话失败：{e}"))?;
            info!(
                "ocr: full-image detector ready in {:.1} ms",
                started.elapsed().as_secs_f64() * 1000.0
            );
            self.full_det = Some(detector);
        }
        Ok(self.full_det.as_mut().unwrap())
    }

    fn ensure_det_only(&mut self) -> Result<&mut Detector, String> {
        if self.det_only.is_none() {
            let started = Instant::now();
            info!("ocr: creating anchor-probing detector (max_side=960)");
            let detector = Detector::new(
                &self.model_paths,
                DetectorConfig::ppocr_v6(960),
                self.session_options(),
            )
            .map_err(|e| format!("初始化字幕范围预探测会话失败：{e}"))?;
            info!(
                "ocr: anchor-probing detector ready in {:.1} ms",
                started.elapsed().as_secs_f64() * 1000.0
            );
            self.det_only = Some(detector);
        }
        Ok(self.det_only.as_mut().unwrap())
    }

    fn ensure_recognizer(&mut self) -> Result<&mut Recognizer, String> {
        if self.recognizer.is_none() {
            let started = Instant::now();
            info!("ocr: creating line recognizer");
            let recognizer = Recognizer::new(
                &self.model_paths,
                RecognizerConfig::default(),
                self.session_options(),
            )
            .map_err(|e| format!("初始化 ONNX OCR 识别会话失败：{e}"))?;
            info!(
                "ocr: line recognizer ready in {:.1} ms",
                started.elapsed().as_secs_f64() * 1000.0
            );
            self.recognizer = Some(recognizer);
        }
        Ok(self.recognizer.as_mut().unwrap())
    }

    /// Stage 1 (`predet`): Runs lightweight DBNet text-box detection ONLY on sampled keyframes
    /// to automatically lock onto subtitle line anchor bands.
    pub fn detect_boxes_only(
        &mut self,
        img: &image::RgbImage,
        cancel_flag: &AtomicBool,
    ) -> Result<Vec<DetectedTextBox>, String> {
        if img.width() == 0 || img.height() == 0 || cancel_flag.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }
        let boxes = {
            let det = self.ensure_det_only()?;
            det.detect_boxes(img)
                .map_err(|e| format!("字幕范围预探测执行失败：{e}"))?
        };
        let mut out = Vec::with_capacity(boxes.len());
        for b in boxes {
            let score = b.score;
            if score < 0.54 {
                continue;
            }
            let (min_x, min_y, max_x, max_y) = b.quad.axis_aligned_bounds();
            let w = (max_x as f32 - min_x as f32).max(0.0);
            let h = (max_y as f32 - min_y as f32).max(0.0);
            if w >= 10.0 && h >= 8.0 && w >= h * 0.52 {
                out.push(DetectedTextBox {
                    x: min_x as f32,
                    y: min_y as f32,
                    width: w,
                    height: h,
                    score,
                });
            }
        }
        Ok(out)
    }

    #[allow(dead_code)]
    pub fn recognize_gray(
        &mut self,
        buf: &GrayBuffer,
        cancel_flag: &AtomicBool,
    ) -> Result<OcrFrameOutput, String> {
        self.recognize_gray_with_debug(buf, cancel_flag, |_, _, _, _| {})
    }

    pub fn recognize_gray_with_debug<F>(
        &mut self,
        buf: &GrayBuffer,
        cancel_flag: &AtomicBool,
        on_debug: F,
    ) -> Result<OcrFrameOutput, String>
    where
        F: FnOnce(&[image::RgbImage], &[OcrLineBox], &[f32], &[RecognizedLine]),
    {
        if buf.is_empty() {
            return Ok(OcrFrameOutput::default());
        }
        if self.rgb_scratch.width() != buf.width || self.rgb_scratch.height() != buf.height {
            self.rgb_scratch = image::RgbImage::new(buf.width, buf.height);
        }
        let raw_rgb = self.rgb_scratch.as_mut();
        for (i, &g) in buf.data.iter().enumerate() {
            let base = i * 3;
            raw_rgb[base] = g;
            raw_rgb[base + 1] = g;
            raw_rgb[base + 2] = g;
        }
        let img = std::mem::replace(&mut self.rgb_scratch, image::RgbImage::new(1, 1));
        let res = self.recognize_rgb_with_debug(&img, cancel_flag, on_debug);
        self.rgb_scratch = img;
        res
    }

    /// Minimal full OCR for one image: run DBNet detection, crop detected boxes,
    /// run the recognition model on each crop, and return trimmed text lines.
    /// No heuristic filters, token cleanup, row grouping, or verification passes.
    #[allow(dead_code)]
    pub fn recognize_rgb(
        &mut self,
        img: &image::RgbImage,
        cancel_flag: &AtomicBool,
    ) -> Result<OcrFrameOutput, String> {
        self.recognize_rgb_with_debug(img, cancel_flag, |_, _, _, _| {})
    }

    pub fn recognize_rgb_with_debug<F>(
        &mut self,
        img: &image::RgbImage,
        cancel_flag: &AtomicBool,
        on_debug: F,
    ) -> Result<OcrFrameOutput, String>
    where
        F: FnOnce(&[image::RgbImage], &[OcrLineBox], &[f32], &[RecognizedLine]),
    {
        if img.width() == 0 || img.height() == 0 || cancel_flag.load(Ordering::Relaxed) {
            return Ok(OcrFrameOutput::default());
        }
        let started = Instant::now();
        let detected = {
            let det = self.ensure_full_det()?;
            det.detect_and_crop(img)
                .map_err(|e| format!("ONNX OCR 检测执行失败：{e}"))?
        };
        if detected.is_empty() || cancel_flag.load(Ordering::Relaxed) {
            log_frame_result(&[], started);
            return Ok(OcrFrameOutput::default());
        }

        let mut crops = Vec::with_capacity(detected.len());
        let mut boxes = Vec::with_capacity(detected.len());
        let mut detection_scores = Vec::with_capacity(detected.len());
        for line in detected {
            let (min_x, min_y, max_x, max_y) = line.bbox.axis_aligned_bounds();
            boxes.push(OcrLineBox {
                x: min_x as f32,
                y: min_y as f32,
                width: (max_x - min_x) as f32,
                height: (max_y - min_y) as f32,
            });
            detection_scores.push(line.score);
            crops.push(line.crop);
        }
        let recognized = {
            let rec = self.ensure_recognizer()?;
            rec.recognize(&crops)
                .map_err(|e| format!("ONNX OCR 识别执行失败：{e}"))?
        };
        on_debug(&crops, &boxes, &detection_scores, &recognized);

        let mut blocks = Vec::new();
        for (line_box, rec) in boxes.into_iter().zip(recognized) {
            let text = rec.text.trim().to_string();
            if text.is_empty() {
                continue;
            }
            blocks.push(OcrTextBlock {
                text,
                confidence: rec.score.clamp(0.01, 0.999),
                bbox: line_box,
            });
        }

        if blocks.is_empty() {
            log_frame_result(&[], started);
            return Ok(OcrFrameOutput::default());
        }
        log_frame_result(&blocks, started);
        Ok(OcrFrameOutput { blocks })
    }

}

fn provider_override() -> Option<Provider> {
    let value = std::env::var("SUBTLE_OCR_PROVIDER").ok()?;
    if value.eq_ignore_ascii_case("cpu") {
        info!("ocr: provider override from SUBTLE_OCR_PROVIDER=cpu");
        Some(Provider::Cpu)
    } else if value.eq_ignore_ascii_case("auto") {
        info!("ocr: provider override from SUBTLE_OCR_PROVIDER=auto");
        Some(Provider::Auto)
    } else {
        None
    }
}
