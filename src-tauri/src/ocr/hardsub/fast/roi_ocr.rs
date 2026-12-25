use std::time::{Duration, Instant};

use tauri::ipc::Channel;

use crate::ocr::{
    OcrAnchor, OcrDebugRecognizedLine, OcrDebugRecognizerCrops, OcrEvent, OcrImpression, OcrRect,
    OcrTaskState,
    engine::{OcrFrameOutput, OcrLineBox, OcrSession},
    preprocess::{
        GridBBox, RoiExtractor, RoiSignature, debug_crop_from_rgb, debug_rgba_from_rgb,
        extract_impression, lines_to_grid_bbox,
    },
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
                impression: None,
            })
        })
        .collect()
}

/// Very wide, thin anchor strips (e.g. a single subtitle line cropped tightly) confuse DBNet:
/// it has almost no vertical context and tends to hallucinate boxes over background texture. Expand
/// the visual OCR crop vertically to a reasonable aspect ratio while keeping the tracking ROI tight.
fn expand_ocr_px_roi(
    px_roi: (u32, u32, u32, u32),
    frame_w: u32,
    frame_h: u32,
    full_width_ocr: bool,
) -> (u32, u32, u32, u32) {
    const DETECTOR_MAX_WIDTH: f32 = 1280.0;
    // Target detector content height after the width-limited detector resize. About 176 px gives
    // DBNet enough vertical feature-map context for small subtitles.
    const MIN_DETECTED_CONTENT_H: f32 = 176.0;
    const MIN_OCR_ROI_HEIGHT: u32 = 96;
    let (px, y, pw, h) = px_roi;
    let (x, w) = if full_width_ocr && frame_w > 0 {
        (0, frame_w)
    } else {
        (px, pw)
    };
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
        return (x, y, w, h);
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

fn point_in_anchor(cx: f64, cy: f64, anchor: &OcrAnchor) -> bool {
    cx >= anchor.x
        && cx <= anchor.x + anchor.width
        && cy >= anchor.y
        && cy <= anchor.y + anchor.height
}

fn point_to_anchor_distance_sq(cx: f64, cy: f64, anchor: &OcrAnchor) -> f64 {
    let dx = (anchor.x - cx).max(0.0).max(cx - (anchor.x + anchor.width));
    let dy = (anchor.y - cy).max(0.0).max(cy - (anchor.y + anchor.height));
    dx * dx + dy * dy
}

fn extra_block_owner(cx: f64, cy: f64, anchors: &[OcrAnchor]) -> Option<usize> {
    anchors
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            point_to_anchor_distance_sq(cx, cy, a)
                .total_cmp(&point_to_anchor_distance_sq(cx, cy, b))
        })
        .map(|(idx, _)| idx)
}

fn sample_box_impression(
    roi_extractor: &mut RoiExtractor,
    frame: &ffmpeg::frame::Video,
    frame_size: (u32, u32),
    rect: (f32, f32, f32, f32),
    rgb_buf: &mut image::RgbImage,
) -> Option<OcrImpression> {
    let (fx, fy, fw, fh) = rect;
    if !fx.is_finite()
        || !fy.is_finite()
        || !fw.is_finite()
        || !fh.is_finite()
        || frame_size.0 == 0
        || frame_size.1 == 0
    {
        return None;
    }
    let frame_w = i64::from(frame_size.0);
    let frame_h = i64::from(frame_size.1);
    let pad = (fh * 0.08).clamp(1.0, 6.0);
    let x0 = ((fx - pad).floor() as i64).clamp(0, frame_w) as u32;
    let y0 = ((fy - pad).floor() as i64).clamp(0, frame_h) as u32;
    let x1 = ((fx + fw + pad).ceil() as i64).clamp(0, frame_w) as u32;
    let y1 = ((fy + fh + pad).ceil() as i64).clamp(0, frame_h) as u32;
    if x1 <= x0 + 1 || y1 <= y0 + 1 {
        return None;
    }
    let px_rect = (x0, y0, x1 - x0, y1 - y0);
    roi_extractor.extract_rgb_unenhanced(frame, px_rect, rgb_buf).ok()?;
    extract_impression(rgb_buf, frame_size.1)
}

/// Minimal OCR step for one frame of interest: run the full DBNet detector and
/// recognizer on a context-expanded view of the anchor ROI, keep blocks belonging to this
/// anchor (or extra blocks assigned to it), then keep the result only if its confidence
/// reaches the hard-subtitle threshold. Also maps the recognized line boxes into a tight
/// `GridBBox` for local subtitle-presence tracking and into normalized full-frame boxes for
/// GUI visualization.
#[allow(clippy::too_many_arguments)]
pub(super) fn recognize_frame_roi(
    ocr_session: &mut OcrSession,
    roi_extractor: &mut RoiExtractor,
    frame: &ffmpeg::frame::Video,
    frame_time: f64,
    px_roi: (u32, u32, u32, u32),
    frame_size: (u32, u32),
    anchors: &[OcrAnchor],
    anchor_idx: usize,
    curr_sig: &RoiSignature,
    high_contrast: bool,
    confidence_threshold: f32,
    rgb_buf: &mut image::RgbImage,
    impression_rgb_buf: &mut image::RgbImage,
    task_state: &OcrTaskState,
    ocr_cache: &mut Option<CachedOcrOutput>,
) -> Result<FrameOcrResult, String> {
    const OCR_BLOCK_CONFIDENCE_FLOOR: f32 = 0.5;
    // Background-texture hallucinations tend to span most of the crop height; real single-line
    // boxes occupy a modest fraction of the detector crop.
    const MAX_BLOCK_HEIGHT_FRACTION: f32 = 0.55;
    let full_width_ocr = anchors
        .get(anchor_idx)
        .is_some_and(|anchor| anchor.hit_count > 0);
    let ocr_px_roi = expand_ocr_px_roi(px_roi, frame_size.0, frame_size.1, full_width_ocr);
    let time_bits = frame_time.to_bits();
    let (out, ocr_size) = if let Some(cached) = ocr_cache.as_ref()
        && cached.frame_time_bits == time_bits
        && cached.ocr_px_roi == ocr_px_roi
    {
        (cached.out.clone(), cached.ocr_size)
    } else {
        roi_extractor.extract_rgb_for_ocr(frame, ocr_px_roi, high_contrast, rgb_buf)?;
        task_state.set_debug_crop(debug_crop_from_rgb(rgb_buf, frame_time, anchor_idx));
        let out = ocr_session.recognize_rgb_with_debug(
            rgb_buf,
            task_state.cancel_flag(),
            |crops, _boxes, detection_scores, recognized| {
                let lines = crops
                    .iter()
                    .enumerate()
                    .map(|(idx, crop)| {
                        let (source_width, source_height) = crop.dimensions();
                        let (width, height, rgba) = debug_rgba_from_rgb(crop, None);
                        let rec = recognized.get(idx);
                        OcrDebugRecognizedLine {
                            width,
                            height,
                            source_width,
                            source_height,
                            rgba,
                            text: rec
                                .map(|r| r.text.trim().to_string())
                                .unwrap_or_default(),
                            confidence: rec.map_or(0.0, |r| r.score.clamp(0.01, 0.999)),
                            detection_confidence: detection_scores.get(idx).copied().unwrap_or(0.0),
                        }
                    })
                    .collect();
                task_state.set_debug_recognizer_crops(OcrDebugRecognizerCrops {
                    time: frame_time,
                    anchor_idx,
                    lines,
                });
            },
        )?;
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
    let anchor_w = aw.max(1);
    let anchor_h = ah.max(1);
    let synthetic_ocr_size = (anchor_w.saturating_add(32), anchor_h.saturating_add(32));

    let mut text_parts: Vec<&str> = Vec::new();
    let mut extra_text_parts: Vec<&str> = Vec::new();
    let mut weighted_conf_sum = 0.0f32;
    let mut total_weight = 0.0f32;
    let mut extra_conf_sum = 0.0f32;
    let mut extra_weight = 0.0f32;
    let mut lines = Vec::new();
    let mut rects = Vec::new();
    let frame_w_f = f64::from(frame_size.0.max(1));
    let frame_h_f = f64::from(frame_size.1.max(1));

    for block in &filtered_out.blocks {
        let (frame_x, frame_y, frame_w, frame_h) =
            ocr_box_to_frame_pixels(block.bbox, ocr_size, ocr_px_roi);
        let trimmed = block.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let center_x = (f64::from(frame_x) + f64::from(frame_w) * 0.5) / frame_w_f;
        let center_y = (f64::from(frame_y) + f64::from(frame_h) * 0.5) / frame_h_f;
        let in_anchor = anchors
            .get(anchor_idx)
            .is_some_and(|anchor| point_in_anchor(center_x, center_y, anchor));
        if !in_anchor {
            if anchors
                .iter()
                .any(|anchor| point_in_anchor(center_x, center_y, anchor))
            {
                continue;
            }
            if extra_block_owner(center_x, center_y, anchors) != Some(anchor_idx) {
                continue;
            }
        }
        let weight = trimmed.chars().count().max(1) as f32;
        if in_anchor {
            weighted_conf_sum += block.confidence * weight;
            total_weight += weight;
            text_parts.push(trimmed);
            lines.push(OcrLineBox {
                x: frame_x - ax as f32 + 16.0,
                y: frame_y - ay as f32 + 16.0,
                width: frame_w.max(1.0),
                height: frame_h.max(1.0),
            });
        } else {
            extra_conf_sum += block.confidence * weight;
            extra_weight += weight;
            extra_text_parts.push(trimmed);
        }
        let impression = sample_box_impression(
            roi_extractor,
            frame,
            frame_size,
            (frame_x, frame_y, frame_w, frame_h),
            impression_rgb_buf,
        );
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
            impression,
        });
    }

    let (chosen_parts, confidence) = if !text_parts.is_empty() {
        let confidence = if total_weight > 0.0 {
            (weighted_conf_sum / total_weight).clamp(0.01, 0.999)
        } else {
            0.0
        };
        (text_parts, confidence)
    } else if !extra_text_parts.is_empty() {
        let confidence = if extra_weight > 0.0 {
            (extra_conf_sum / extra_weight).clamp(0.01, 0.999)
        } else {
            0.0
        };
        (extra_text_parts, confidence)
    } else {
        return Ok(FrameOcrResult {
            recognized: None,
            detections,
        });
    };
    if !confidence.is_finite() || confidence < confidence_threshold {
        return Ok(FrameOcrResult {
            recognized: None,
            detections,
        });
    }
    let text = chosen_parts.join("\n");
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

#[cfg(test)]
mod tests {
    use super::*;

    fn anchor(x: f64, y: f64, width: f64, height: f64) -> OcrAnchor {
        OcrAnchor {
            x,
            y,
            width,
            height,
            hit_count: 0,
        }
    }

    #[test]
    fn full_width_ocr_crop_spans_frame_even_when_anchor_height_is_sufficient() {
        let roi = (100, 50, 400, 240);
        assert_eq!(
            expand_ocr_px_roi(roi, 1920, 1080, true),
            (0, 50, 1920, 240)
        );
        assert_eq!(
            expand_ocr_px_roi(roi, 1920, 1080, false),
            (100, 50, 400, 240)
        );
    }

    #[test]
    fn full_width_ocr_crop_expands_short_anchor_horizontally_and_vertically() {
        let expanded = expand_ocr_px_roi((100, 900, 400, 40), 1920, 1080, true);
        assert_eq!(expanded.0, 0);
        assert_eq!(expanded.2, 1920);
        assert!(expanded.3 > 40);
    }

    #[test]
    fn extra_block_owner_follows_nearest_anchor() {
        let anchors = [
            anchor(0.08, 0.84, 0.84, 0.05),
            anchor(0.08, 0.90, 0.84, 0.04),
        ];
        assert_eq!(extra_block_owner(0.2, 0.95, &anchors), Some(1));
        assert_eq!(extra_block_owner(0.5, 0.80, &anchors), Some(0));
        assert_eq!(extra_block_owner(0.5, 0.88, &anchors), Some(0));
    }
}
