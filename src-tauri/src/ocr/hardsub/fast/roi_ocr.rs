use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use tauri::ipc::Channel;

use crate::ocr::{
    OcrRect, OcrEvent,
    engine::{OcrFrameOutput, OcrLineBox, OcrSession},
    preprocess::{GridBBox, RoiExtractor, RoiSignature, lines_to_grid_bbox},
};

#[derive(Clone)]
pub(super) struct RecognizedFrame {
    pub(super) text: String,
    pub(super) confidence: f32,
    pub(super) bbox: GridBBox,
    pub(super) rects: Vec<OcrRect>,
}

pub(super) struct FrameOcrResult {
    pub(super) recognized: Option<RecognizedFrame>,
    pub(super) detections: Vec<OcrRect>,
}

pub(super) struct CachedOcrOutput {
    frame_time_bits: u64,
    ocr_px_roi: (u32, u32, u32, u32),
    ocr_size: (u32, u32),
    out: OcrFrameOutput,
}

const DETECTION_REPORT_INTERVAL: Duration = Duration::from_millis(500);
pub(super) fn report_frame_detections(
    channel: &Channel<OcrEvent>,
    last_report: &mut Option<Instant>,
    frame_time: f64,
    boxes: Vec<OcrRect>,
) {
    let now = Instant::now();
    if last_report.is_some_and(|last| now.duration_since(last) < DETECTION_REPORT_INTERVAL) {
        return;
    }
    *last_report = Some(now);
    let _ = channel.send(OcrEvent::DetectedBoxes {
        time: frame_time,
        boxes,
    });
}

/// Maps recognized block boxes from padded/scaled OCR image coordinates into normalized
/// full-frame coordinates for live GUI visualization.
fn detected_boxes_from_output(
    out: &OcrFrameOutput,
    ocr_size: (u32, u32),
    frame_size: (u32, u32),
    px_roi: (u32, u32, u32, u32),
) -> Vec<OcrRect> {
    if frame_size.0 == 0 || frame_size.1 == 0 {
        return Vec::new();
    }
    const PAD: f32 = 16.0;
    let content_w = (ocr_size.0.saturating_sub(32)).max(1) as f32;
    let content_h = (ocr_size.1.saturating_sub(32)).max(1) as f32;
    let (rx, ry, rw, rh) = px_roi;
    let fw = f64::from(frame_size.0);
    let fh = f64::from(frame_size.1);

    out.blocks
        .iter()
        .filter_map(|block| {
            let bbox = block.bbox;
            if bbox.width <= 0.0 || bbox.height <= 0.0 {
                return None;
            }
            let rel_x = ((bbox.x - PAD) / content_w).clamp(0.0, 1.0);
            let rel_y = ((bbox.y - PAD) / content_h).clamp(0.0, 1.0);
            let rel_w = (bbox.width / content_w).clamp(0.0, 1.0 - rel_x);
            let rel_h = (bbox.height / content_h).clamp(0.0, 1.0 - rel_y);
            let x = ((f64::from(rx) + f64::from(rel_x) * f64::from(rw)) / fw).clamp(0.0, 1.0);
            let y = ((f64::from(ry) + f64::from(rel_y) * f64::from(rh)) / fh).clamp(0.0, 1.0);
            let width = (f64::from(rel_w) * f64::from(rw) / fw).clamp(0.0, 1.0 - x);
            let height = (f64::from(rel_h) * f64::from(rh) / fh).clamp(0.0, 1.0 - y);
            Some(OcrRect {
                x,
                y,
                width,
                height,
                text: block.text.clone(),
                confidence: block.confidence,
            })
        })
        .collect()
}

/// Very wide, thin anchor strips (e.g. a single subtitle line cropped tightly) confuse DBNet:
/// it has almost no vertical context and tends to hallucinate boxes over background texture. Expand
/// the visual OCR crop vertically to a reasonable aspect ratio while keeping the tracking ROI tight.
fn expand_ocr_px_roi(px_roi: (u32, u32, u32, u32), frame_h: u32) -> (u32, u32, u32, u32) {
    const DETECTOR_MAX_WIDTH: f32 = 1280.0;
    // Target detector content height after the width-limited detector resize. About 176 px gives
    // DBNet enough vertical feature-map context for small subtitles.
    const MIN_DETECTED_CONTENT_H: f32 = 176.0;
    const MIN_OCR_ROI_HEIGHT: u32 = 96;
    let (x, y, w, h) = px_roi;
    if frame_h == 0 || w == 0 || h == 0 {
        return px_roi;
    }
    let image_w = (w as f32 + 32.0).max(1.0);
    let scale = (DETECTOR_MAX_WIDTH / image_w).min(1.0);
    let min_h = ((MIN_DETECTED_CONTENT_H / scale).ceil() as u32)
        .saturating_sub(32)
        .max(MIN_OCR_ROI_HEIGHT)
        .min(frame_h);
    if h >= min_h {
        return px_roi;
    }
    let extra = min_h - h;
    let new_y = y
        .saturating_sub(extra / 2)
        .min(frame_h.saturating_sub(min_h));
    (x, new_y, w, min_h)
}

/// Maps a recognized box from the padded OCR crop image back to full-frame pixels.
fn ocr_box_to_frame_pixels(
    bbox: OcrLineBox,
    ocr_size: (u32, u32),
    ocr_px_roi: (u32, u32, u32, u32),
) -> (f32, f32, f32, f32) {
    const PAD: f32 = 16.0;
    let content_w = (ocr_size.0.saturating_sub(32)).max(1) as f32;
    let content_h = (ocr_size.1.saturating_sub(32)).max(1) as f32;
    let (rx, ry, rw, rh) = ocr_px_roi;
    let x = rx as f32 + ((bbox.x - PAD) / content_w) * rw as f32;
    let y = ry as f32 + ((bbox.y - PAD) / content_h) * rh as f32;
    let w = (bbox.width / content_w) * rw as f32;
    let h = (bbox.height / content_h) * rh as f32;
    (x, y, w, h)
}

/// Minimal OCR step for one frame of interest: run the full DBNet detector and
/// recognizer on a context-expanded view of the anchor ROI, assign only the blocks whose
/// vertical center lies inside this anchor's tight band, then keep the result only if its
/// confidence reaches the hard-subtitle threshold. Also maps the recognized line boxes into
/// a tight `GridBBox` for local subtitle-presence tracking and into normalized
/// full-frame boxes for GUI visualization.
#[allow(clippy::too_many_arguments)]
pub(super) fn recognize_frame_roi(
    ocr_session: &mut OcrSession,
    roi_extractor: &mut RoiExtractor,
    frame: &ffmpeg::frame::Video,
    frame_time: f64,
    px_roi: (u32, u32, u32, u32),
    frame_size: (u32, u32),
    curr_sig: &RoiSignature,
    high_contrast: bool,
    confidence_threshold: f32,
    rgb_buf: &mut image::RgbImage,
    cancel_flag: &AtomicBool,
    ocr_cache: &mut Option<CachedOcrOutput>,
) -> Result<FrameOcrResult, String> {
    const OCR_BLOCK_CONFIDENCE_FLOOR: f32 = 0.5;
    // Background-texture hallucinations tend to span most of the crop height; real single-line
    // boxes occupy a modest fraction of the detector crop.
    const MAX_BLOCK_HEIGHT_FRACTION: f32 = 0.55;
    let ocr_px_roi = expand_ocr_px_roi(px_roi, frame_size.1);
    let time_bits = frame_time.to_bits();
    let (out, ocr_size) = if let Some(cached) = ocr_cache.as_ref()
        && cached.frame_time_bits == time_bits
        && cached.ocr_px_roi == ocr_px_roi
    {
        (cached.out.clone(), cached.ocr_size)
    } else {
        roi_extractor.extract_rgb_for_ocr(frame, ocr_px_roi, high_contrast, rgb_buf)?;
        let out = ocr_session.recognize_rgb(rgb_buf, cancel_flag)?;
        let ocr_size = (rgb_buf.width(), rgb_buf.height());
        *ocr_cache = Some(CachedOcrOutput {
            frame_time_bits: time_bits,
            ocr_px_roi,
            ocr_size,
            out: out.clone(),
        });
        (out, ocr_size)
    };
    let max_block_h = ocr_px_roi.3 as f32 * MAX_BLOCK_HEIGHT_FRACTION;
    let mut filtered_out = out;
    filtered_out.blocks.retain(|block| {
        if !block.confidence.is_finite() || block.confidence < OCR_BLOCK_CONFIDENCE_FLOOR {
            return false;
        }
        let (_, _, _, frame_h) = ocr_box_to_frame_pixels(block.bbox, ocr_size, ocr_px_roi);
        frame_h <= max_block_h
    });
    let detections =
        detected_boxes_from_output(&filtered_out, ocr_size, frame_size, ocr_px_roi);

    let (ax, ay, aw, ah) = px_roi;
    let anchor_y0 = ay as f32;
    let anchor_y1 = (ay + ah) as f32;
    let anchor_w = aw.max(1);
    let anchor_h = ah.max(1);
    let synthetic_ocr_size = (anchor_w.saturating_add(32), anchor_h.saturating_add(32));

    let mut text_parts: Vec<&str> = Vec::new();
    let mut weighted_conf_sum = 0.0f32;
    let mut total_weight = 0.0f32;
    let mut lines = Vec::new();
    let mut rects = Vec::new();
    let frame_w_f = f64::from(frame_size.0.max(1));
    let frame_h_f = f64::from(frame_size.1.max(1));

    for block in &filtered_out.blocks {
        let (frame_x, frame_y, frame_w, frame_h) =
            ocr_box_to_frame_pixels(block.bbox, ocr_size, ocr_px_roi);
        let center_y = frame_y + frame_h * 0.5;
        if center_y < anchor_y0 || center_y > anchor_y1 {
            continue;
        }
        let trimmed = block.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let weight = trimmed.chars().count().max(1) as f32;
        weighted_conf_sum += block.confidence * weight;
        total_weight += weight;
        text_parts.push(trimmed);
        lines.push(OcrLineBox {
            x: frame_x - ax as f32 + 16.0,
            y: frame_y - ay as f32 + 16.0,
            width: frame_w.max(1.0),
            height: frame_h.max(1.0),
        });
        let x = (f64::from(frame_x) / frame_w_f).clamp(0.0, 1.0);
        let y = (f64::from(frame_y) / frame_h_f).clamp(0.0, 1.0);
        let width = (f64::from(frame_w) / frame_w_f).clamp(0.0, 1.0 - x);
        let height = (f64::from(frame_h) / frame_h_f).clamp(0.0, 1.0 - y);
        rects.push(OcrRect {
            x,
            y,
            width,
            height,
            text: trimmed.to_string(),
            confidence: block.confidence,
        });
    }

    if text_parts.is_empty() {
        return Ok(FrameOcrResult {
            recognized: None,
            detections,
        });
    }
    let confidence = if total_weight > 0.0 {
        (weighted_conf_sum / total_weight).clamp(0.01, 0.999)
    } else {
        0.0
    };
    if !confidence.is_finite() || confidence < confidence_threshold {
        return Ok(FrameOcrResult {
            recognized: None,
            detections,
        });
    }
    let text = text_parts.join("\n");
    let bbox = lines_to_grid_bbox(&lines, synthetic_ocr_size, curr_sig.grid_w, curr_sig.grid_h);
    Ok(FrameOcrResult {
        recognized: Some(RecognizedFrame {
            text,
            confidence,
            bbox,
            rects,
        }),
        detections,
    })
}

