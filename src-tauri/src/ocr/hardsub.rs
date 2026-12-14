use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use ffmpeg::{codec, decoder, error::EAGAIN};
use log::{debug, warn};
use tauri::ipc::Channel;

use crate::media::{accel, demux, units, video};

use super::{
    OcrAnchor, OcrEvent, OcrRoi,
    engine::{OcrLineMetric, OcrSession},
    postprocess::{self, FinalSrtCue, RawOcrCue},
    preprocess::{
        GrayBuffer, GridBBox, RoiExtractor, RoiSignature, check_active_subtitle_presence,
        compute_pixel_roi, compute_signature, count_emerged_glyph_cells, diff_signatures,
        lines_to_grid_bbox, prepare_hardsub_for_ocr, trim_anchor_line_horizontal_span,
    },
    resolve_time_range,
};

/// Normalized `[t_start, t_end]` scan window shared by both hard-subtitle pipelines.
#[derive(Copy, Clone, Debug)]
struct ScanWindow {
    t_start: f64,
    t_end: Option<f64>,
}

impl ScanWindow {
    fn span(&self, total_duration: f64) -> f64 {
        (self.t_end.unwrap_or(total_duration) - self.t_start).max(0.1)
    }

    fn progress(&self, frame_time: f64, total_duration: f64) -> f64 {
        ((frame_time - self.t_start).max(0.0) / self.span(total_duration)).clamp(0.0, 0.99)
    }

    fn is_past_end(&self, frame_time: f64) -> bool {
        self.t_end.is_some_and(|e| frame_time > e)
    }
}

/// Minimum fraction of downsampled ROI cells exhibiting high-contrast text-stroke gradients
/// to consider an idle frame potentially containing burned-in subtitle text.
const MIN_STROKE_DENSITY: f32 = 0.008;
/// Minimum OCR confidence required to start or continue a hard-subtitle segment.
const MIN_HARDSUB_CONF: f32 = 0.55;
/// MAD threshold (`0..255`) for idle-state onset detection.
const IDLE_MAD_THRESH: f32 = 8.0;
/// Stroke-mask XOR threshold (`0..1`) for idle-state onset detection.
const IDLE_XOR_THRESH: f32 = 0.014;
/// Maximum seconds an active subtitle segment may skip OCR before running a verification slice.
const MAX_UNVERIFIED_SPAN_SEC: f64 = 1.25;
/// Minimum spacing between frames buffered into the transition ring (`~31 fps` = frame-exact on
/// 23.976 / 24 / 25 / 29.97 / 30 fps videos, and 33ms spacing skipping 50% of VRAM transfers on 60fps).
/// Checked on `AVFrame::pts()` BEFORE GPU->CPU `HardwareDecoder::transfer_frame` with zero extra OCR!
const MIN_RING_SLOT_INTERVAL_SEC: f64 = 0.032;
/// Fixed ring-buffer capacity holding intermediate ROI frames across a coarse sample step (plus overlap).
const RING_CAP: usize = 48;
/// Sliding tail slots (~130ms) retained across idle coarse ticks so faint fade-ins beginning just
/// before a coarse check are never clipped or absorbed into `idle_anchor_sig`.
const IDLE_OVERLAP_SLOTS: usize = 4;
/// Maximum number of tightly-trimmed single-line crops processed per batched ONNX recognition call.
const REC_BATCH_SIZE: usize = 8;

#[derive(Default)]
struct RoiSlot {
    time: f64,
    gray: GrayBuffer,
    sig: RoiSignature,
    has_sig: bool,
}

impl RoiSlot {
    fn ensure_signature(&mut self) -> &RoiSignature {
        if !self.has_sig {
            compute_signature(&self.gray, &mut self.sig);
            self.has_sig = true;
        }
        &self.sig
    }
}

/// One normalized text bounding box observed on keyframe `probe_idx` during Stage 1 (`predet`).
#[derive(Copy, Clone, Debug)]
pub struct ProbedBox {
    pub probe_idx: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Number of keyframes probed by Stage 1 for a given scan span (seconds). Dense enough that sparse
/// wrapped 2nd subtitle lines (often only 10%–20% of cues) are still observed at least twice.
fn probe_count_for_span(span: f64) -> usize {
    if span >= 120.0 {
        60
    } else if span >= 20.0 {
        36
    } else {
        16
    }
}

/// Clusters detected horizontal text boxes from sampled keyframes into 1 or 2 tight single-line
/// `OcrAnchor` bands, supporting monolingual, bilingual AND sparse wrapped 2-line subtitles:
/// - Merged 2-line DBNet boxes (`1.70x..2.75x` the dominant single-line height) are split into two
///   virtual single-line boxes before clustering.
/// - A companion band directly above/below the primary band is accepted with only 2 keyframe hits.
/// - Static off-center corner TV logos/watermarks are rejected.
pub fn cluster_boxes_into_anchors(boxes: &[ProbedBox], probed_frames: usize) -> Vec<OcrAnchor> {
    if boxes.is_empty() || probed_frames == 0 {
        return Vec::new();
    }

    // 1. Filter out implausible giant graphics, tiny specks, and static off-center corner logos
    let mut filtered: Vec<ProbedBox> = Vec::with_capacity(boxes.len());
    for (i, b) in boxes.iter().enumerate() {
        if b.height < 0.016 || b.height > 0.30 || b.width < 0.025 || b.width < b.height * 0.5 {
            continue;
        }
        let cx = b.x + b.width * 0.5;
        let is_off_center_short = (cx - 0.5).abs() > 0.22 && b.width < 0.24;
        if is_off_center_short && probed_frames >= 6 {
            // Count how many distinct probed keyframes contain an almost identical static box
            let mut same_spot_hits = 0usize;
            for (j, other) in boxes.iter().enumerate() {
                if i != j
                    && other.probe_idx != b.probe_idx
                    && (other.x - b.x).abs() < 0.012
                    && (other.y - b.y).abs() < 0.010
                    && (other.width - b.width).abs() < 0.015
                {
                    same_spot_hits += 1;
                }
            }
            if (same_spot_hits + 1) * 100 >= probed_frames * 45 {
                // Static corner TV logo / watermark -> reject!
                continue;
            }
        }
        filtered.push(*b);
    }

    // 2. Estimate the dominant single-line height from the lower-middle height percentile
    let mut heights: Vec<f64> = filtered
        .iter()
        .map(|b| b.height)
        .filter(|&h| h <= 0.145)
        .collect();
    if heights.is_empty() {
        return Vec::new();
    }
    heights.sort_by(f64::total_cmp);
    let h_base = heights[(heights.len() - 1) * 2 / 5].max(1e-4);

    // 3. Decompose merged 2-line boxes into two virtual single-line boxes
    let mut line_boxes: Vec<ProbedBox> = Vec::with_capacity(filtered.len() + 8);
    for b in filtered {
        let ratio = b.height / h_base;
        if (1.70..=2.75).contains(&ratio) {
            let half = b.height * 0.5;
            line_boxes.push(ProbedBox { height: half, ..b });
            line_boxes.push(ProbedBox {
                y: b.y + half,
                height: half,
                ..b
            });
        } else if ratio < 1.70 && b.height <= 0.145 {
            line_boxes.push(b);
        }
    }

    struct BandCluster {
        cy_sum: f64,
        heights: Vec<f64>,
        min_x: f64,
        max_x: f64,
        seen_probes: Vec<usize>,
    }

    impl BandCluster {
        fn center_y(&self) -> f64 {
            self.cy_sum / (self.heights.len() as f64)
        }
        fn median_h(&self) -> f64 {
            let mut hs = self.heights.clone();
            hs.sort_by(f64::total_cmp);
            hs[hs.len() / 2]
        }
        fn center_x(&self) -> f64 {
            0.5 * (self.min_x + self.max_x)
        }
    }

    let mut clusters: Vec<BandCluster> = Vec::new();
    for b in line_boxes {
        let cy = b.y + b.height * 0.5;
        let mut best_c: Option<usize> = None;
        let mut best_dist = f64::INFINITY;

        for (ci, c) in clusters.iter().enumerate() {
            let avg_cy = c.center_y();
            let avg_h = c.heights.iter().sum::<f64>() / (c.heights.len() as f64);
            let h_ratio = b.height.max(avg_h) / b.height.min(avg_h).max(1e-4);
            let dy = (cy - avg_cy).abs();
            if dy <= 0.55 * b.height.min(avg_h) && h_ratio <= 1.70 && dy < best_dist {
                best_dist = dy;
                best_c = Some(ci);
            }
        }

        if let Some(ci) = best_c {
            let c = &mut clusters[ci];
            c.cy_sum += cy;
            c.heights.push(b.height);
            c.min_x = c.min_x.min(b.x);
            c.max_x = c.max_x.max(b.x + b.width);
            if !c.seen_probes.contains(&b.probe_idx) {
                c.seen_probes.push(b.probe_idx);
            }
        } else {
            clusters.push(BandCluster {
                cy_sum: cy,
                heights: vec![b.height],
                min_x: b.x,
                max_x: b.x + b.width,
                seen_probes: vec![b.probe_idx],
            });
        }
    }

    if clusters.is_empty() {
        return Vec::new();
    }

    // 4. Rank clusters by unique keyframe hit count, then pick primary + companion/secondary band
    clusters.sort_by(|a, b| b.seen_probes.len().cmp(&a.seen_probes.len()));
    let best_hits = clusters[0].seen_probes.len();
    let generic_min_hits = if probed_frames <= 4 {
        1
    } else {
        (best_hits / 4).max(2)
    };
    let companion_min_hits = if probed_frames <= 4 { 1 } else { 2 };

    let p_cy = clusters[0].center_y();
    let p_h = clusters[0].median_h().max(1e-4);

    // Prefer a line stacked directly above/below the primary band (wrapped 2-line subtitle)
    let companion = clusters
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, c)| {
            let dist = (c.center_y() - p_cy).abs();
            let h_ratio = c.median_h() / p_h;
            c.seen_probes.len() >= companion_min_hits
                && (0.75 * p_h..=2.35 * p_h).contains(&dist)
                && (0.55..=1.50).contains(&h_ratio)
                && (c.center_x() - 0.5).abs() <= 0.22
        })
        .max_by_key(|(_, c)| c.seen_probes.len())
        .map(|(i, _)| i);

    let secondary = companion.or_else(|| {
        clusters
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, c)| c.seen_probes.len() >= generic_min_hits)
            .map(|(i, _)| i)
    });

    let mut chosen_idx = vec![0usize];
    if let Some(si) = secondary {
        chosen_idx.push(si);
    }

    let mut chosen: Vec<(f64, f64, f64, f64, f64, usize)> = chosen_idx
        .into_iter()
        .map(|ci| {
            let c = &clusters[ci];
            let cy = c.center_y();
            let mut hs = c.heights.clone();
            hs.sort_by(f64::total_cmp);
            let ref_h = hs[((hs.len() - 1) * 3) / 4];
            let padded_h = (ref_h * 1.48).clamp(0.038, 0.135);
            // Expand horizontal range generously so longer future lines are never clipped
            let x0 = c.min_x.min(0.08).clamp(0.02, 0.45);
            let x1 = c.max_x.max(0.92).clamp(0.55, 0.98);
            (cy, padded_h, ref_h, x0, x1, c.seen_probes.len())
        })
        .collect();

    // Sort top-to-bottom (e.g. wrapped line 1 above line 2, or bilingual top + bottom)
    chosen.sort_by(|a, b| a.0.total_cmp(&b.0));

    // Prevent vertical overlap between adjacent anchors using the inter-glyph gap seam
    // (protects taller CJK top line above shorter Latin bottom line from descender clipping)
    if chosen.len() == 2 {
        let bottom_of_top = chosen[0].0 + chosen[0].1 * 0.5;
        let top_of_bot = chosen[1].0 - chosen[1].1 * 0.5;
        if bottom_of_top > top_of_bot {
            let raw_bot_of_top = chosen[0].0 + chosen[0].2 * 0.5;
            let raw_top_of_bot = chosen[1].0 - chosen[1].2 * 0.5;
            let mid = 0.5 * (raw_bot_of_top + raw_top_of_bot);
            let top_y0 = (chosen[0].0 - chosen[0].1 * 0.5).clamp(0.0, mid - 0.02);
            let bot_y1 = (chosen[1].0 + chosen[1].1 * 0.5).clamp(mid + 0.02, 1.0);
            chosen[0].0 = 0.5 * (top_y0 + mid);
            chosen[0].1 = (mid - top_y0).max(0.03);
            chosen[1].0 = 0.5 * (mid + bot_y1);
            chosen[1].1 = (bot_y1 - mid).max(0.03);
        }
    }

    chosen
        .into_iter()
        .map(|(cy, h, _raw_h, x0, x1, hits)| {
            let y0 = (cy - h * 0.5).clamp(0.0, (1.0 - h).max(0.0));
            let clamped_h = h.min(1.0 - y0).max(0.03);
            OcrAnchor {
                x: x0,
                y: y0,
                width: (x1 - x0).clamp(0.10, 1.0 - x0),
                height: clamped_h,
                hit_count: hits,
            }
        })
        .collect()
}

/// Stage 1 (`predet`): Seeks across 16–60 frames inside the selected `[start_time, end_time]`
/// window, runs DBNet detection-only on the subtitle candidate zone, and clusters discovered
/// subtitle lines into tight `OcrAnchor` bands without requiring manual ROI selection.
pub fn probe_subtitle_anchors(
    path: &Path,
    video_stream_index: i32,
    start_time: Option<f64>,
    end_time: Option<f64>,
    ocr_session: &mut OcrSession,
    cancel_flag: &AtomicBool,
) -> Result<Vec<OcrAnchor>, String> {
    let mut demuxer =
        demux::Demuxer::open(path).map_err(|e| format!("无法打开媒体文件：{e}"))?;
    let index_opt = (video_stream_index >= 0).then_some(video_stream_index as usize);
    let mut decoder = video::Decoder::create(&demuxer, index_opt, false)
        .map_err(|e| format!("初始化探测视频解码器失败：{e}"))?;

    let (fw, fh) = decoder.original_size();
    if fw == 0 || fh == 0 {
        return Err("视频帧尺寸无效 (0x0)".to_string());
    }

    let duration = demuxer.duration().0.max(0.0);
    let (range_start, range_end_opt) = resolve_time_range(duration, start_time, end_time)?;
    let user_restricted = range_start > 0.0 || range_end_opt.is_some();
    let range_end = range_end_opt.unwrap_or(duration);
    let span = (range_end - range_start).max(0.0);
    let num_probes = probe_count_for_span(span);

    // Full-movie scans skip OP/ED-heavy edges; explicit user ranges keep only a 1% inner margin
    let (t_start, t_end) = if span > 4.0 {
        if user_restricted {
            (range_start + span * 0.01, range_end - span * 0.01)
        } else {
            (range_start + span * 0.05, range_end - span * 0.07)
        }
    } else {
        (range_start, range_end.max(range_start + 1.0))
    };

    let stream_info = *decoder.stream_info();
    let target_idx = stream_info.index();

    // Scan lower 52% of video frame where subtitles reside (avoids top-corner TV logos & clocks)
    let search_roi = OcrRoi {
        x: 0.03,
        y: 0.46,
        width: 0.94,
        height: 0.52,
    };
    let px_search = compute_pixel_roi(fw, fh, &search_roi);

    let mut extractor = RoiExtractor::new();
    let mut probe_rgb = image::RgbImage::new(1, 1);
    let mut all_boxes: Vec<ProbedBox> = Vec::new();
    let mut actual_frames = 0usize;
    let mut last_grab_time = f64::NEG_INFINITY;

    for p_idx in 0..num_probes {
        if cancel_flag.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }
        let ratio = if num_probes > 1 {
            (p_idx as f64) / ((num_probes - 1) as f64)
        } else {
            0.5
        };
        let target_t = t_start + (t_end - t_start) * ratio;

        if duration > 0.5 {
            let _ = demuxer.seek_stream(units::Seconds(target_t), &stream_info);
            decoder.flush();
        }

        // Decode forward from the preceding keyframe towards `target_t` (bounded) so that long-GOP
        // videos still yield distinct sample times instead of repeating the same keyframe.
        let mut grabbed: Option<crate::media::frame::Video> = None;
        let mut pkts_tried = 0usize;
        while let Some((s_idx, pkt)) = demuxer.next_packet() {
            if s_idx != target_idx {
                continue;
            }
            pkts_tried += 1;
            let _ = decoder.feed(&pkt);
            while let Ok(Some(vf)) = decoder.try_receive() {
                let reached = vf.meta.time.0 + 0.05 >= target_t;
                grabbed = Some(vf);
                if reached {
                    break;
                }
            }
            let reached = grabbed
                .as_ref()
                .is_some_and(|f| f.meta.time.0 + 0.05 >= target_t);
            if reached || pkts_tried >= 24 {
                break;
            }
        }

        let Some(vf) = grabbed else {
            continue;
        };
        let grab_t = vf.meta.time.0;
        if (grab_t - last_grab_time).abs() < 0.04 {
            continue;
        }
        last_grab_time = grab_t;

        extractor.extract_rgb_for_ocr(&vf.decoded, px_search, false, &mut probe_rgb)?;
        let det_boxes = ocr_session.detect_boxes_only(&probe_rgb, cancel_flag)?;
        actual_frames += 1;

        const PAD: f32 = 16.0;
        let content_w = (probe_rgb.width().saturating_sub(32)).max(1) as f32;
        let content_h = (probe_rgb.height().saturating_sub(32)).max(1) as f32;

        for db in det_boxes {
            let rel_x = ((db.x - PAD) / content_w).clamp(0.0, 1.0);
            let rel_y = ((db.y - PAD) / content_h).clamp(0.0, 1.0);
            let rel_w = (db.width / content_w).clamp(0.0, 1.0 - rel_x);
            let rel_h = (db.height / content_h).clamp(0.0, 1.0 - rel_y);

            all_boxes.push(ProbedBox {
                probe_idx: p_idx,
                x: search_roi.x + f64::from(rel_x) * search_roi.width,
                y: search_roi.y + f64::from(rel_y) * search_roi.height,
                width: f64::from(rel_w) * search_roi.width,
                height: f64::from(rel_h) * search_roi.height,
            });
        }
    }

    Ok(cluster_boxes_into_anchors(&all_boxes, actual_frames))
}

/// Binary-searches `slots[..count]` while an active subtitle is tracked to pinpoint the exact
/// millisecond frame where the confirmed subtitle inside `bbox` vanished or mutated.
fn binary_search_active_change_slot(
    slots: &mut [RoiSlot],
    count: usize,
    confirmed_sig: &RoiSignature,
    bbox: GridBBox,
) -> usize {
    if count <= 1 {
        return 0;
    }

    let end_sig = slots[count - 1].ensure_signature().clone();
    let end_presence = check_active_subtitle_presence(confirmed_sig, bbox, &end_sig);
    let cut_score = if end_presence.unchanged {
        0.58
    } else {
        (0.5 * (0.82 + end_presence.presence_score)).clamp(0.42, 0.58)
    };

    let mut lo = 0usize;
    let mut hi = count - 1;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mid_sig = slots[mid].ensure_signature();
        let mid_pres = check_active_subtitle_presence(confirmed_sig, bbox, mid_sig);
        let changed = !mid_pres.unchanged || mid_pres.presence_score < cut_score;
        if changed {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

/// Continuous `[0.0, 1.0]` estimator of how much of the confirmed subtitle inside `bbox` (`full_sig`)
/// has already materialized in `candidate` relative to `idle_anchor`:
/// - Combines a 2D patch-correlated least-squares luminance projection (linearly sensitive down to
///   ~15% fade-in opacity, long before binary glyph thresholds fire at ~65% opacity!) with
///   `idle_anchor`-independent outlined-glyph presence (for simultaneous scene-cut subtitle entries).
fn estimate_local_onset_progress(
    idle_anchor: &RoiSignature,
    full_sig: &RoiSignature,
    bbox: GridBBox,
    candidate: &RoiSignature,
) -> Option<f32> {
    let gw = full_sig.grid_w as usize;
    let gh = full_sig.grid_h as usize;
    if gw == 0
        || full_sig.grid_w != candidate.grid_w
        || full_sig.grid_h != candidate.grid_h
        || full_sig.luma.len() != candidate.luma.len()
    {
        return None;
    }

    // 1. Scene-cut-resilient binary glyph/stroke presence normalized against `idle_anchor`
    let s_peak = check_active_subtitle_presence(full_sig, bbox, full_sig).presence_score;
    let s_idle = if idle_anchor.grid_w == full_sig.grid_w && idle_anchor.grid_h == full_sig.grid_h {
        check_active_subtitle_presence(full_sig, bbox, idle_anchor).presence_score
    } else {
        0.0
    };
    let binary_alpha = if s_peak > s_idle + 0.16 {
        let s_cand = check_active_subtitle_presence(full_sig, bbox, candidate).presence_score;
        ((s_cand - s_idle) / (s_peak - s_idle)).clamp(0.0, 1.0)
    } else {
        0.0
    };

    // 2. Continuous 2D luminance subspace projection `alpha = <L_cand - L_idle, L_full - L_idle> / ||L_full - L_idle||^2`
    //    gated by 2D patch cosine correlation so uncorrelated background motion never triggers!
    let mut luma_alpha = 0.0f32;
    if idle_anchor.grid_w == full_sig.grid_w
        && idle_anchor.grid_h == full_sig.grid_h
        && idle_anchor.luma.len() == full_sig.luma.len()
    {
        let x0 = (bbox.gx0 as usize).min(gw);
        let y0 = (bbox.gy0 as usize).min(gh);
        let x1 = (bbox.gx1 as usize).clamp(x0, gw);
        let y1 = (bbox.gy1 as usize).clamp(y0, gh);

        let mut dot: i64 = 0;
        let mut full_sq: i64 = 0;
        let mut cand_bbox_sq: i64 = 0;
        let mut active_cells = 0usize;

        for y in y0..y1 {
            let row = y * gw;
            for x in x0..x1 {
                let idx = row + x;
                let li = i64::from(idle_anchor.luma[idx]);
                let lc = i64::from(candidate.luma[idx]);
                let dc = lc - li;
                cand_bbox_sq += dc * dc;

                if full_sig.glyph_mask[idx] != 0 || full_sig.stroke_mask[idx] != 0 {
                    let lf = i64::from(full_sig.luma[idx]);
                    let df = lf - li;
                    if df.abs() >= 18 {
                        dot += dc * df;
                        full_sq += df * df;
                        active_cells += 1;
                    }
                }
            }
        }

        if active_cells >= 6 && full_sq > 0 && dot > 0 && cand_bbox_sq > 0 {
            let denom_corr = ((full_sq as f64) * (cand_bbox_sq as f64)).sqrt();
            let cosine_corr = (dot as f64) / denom_corr.max(1.0);
            if cosine_corr >= 0.45 {
                luma_alpha = ((dot as f64) / (full_sq as f64)).clamp(0.0, 1.0) as f32;
            }
        }
    }

    if s_peak <= s_idle + 0.16 && luma_alpha == 0.0 {
        // Confirm whether `full_sig` itself actually had enough contrast over `idle_anchor`
        let self_check_ok = idle_anchor.grid_w == full_sig.grid_w
            && idle_anchor.luma.len() == full_sig.luma.len()
            && count_emerged_glyph_cells(idle_anchor, full_sig) >= 4;
        if !self_check_ok {
            return None;
        }
    }

    Some(luma_alpha.max(binary_alpha))
}

/// Binary-searches `slots[..count]` during idle (no active subtitle) scanning to pinpoint the
/// earliest frame where the newly detected subtitle (`target_bbox` in `slots[count - 1]`) began
/// appearing relative to `idle_anchor`, immune to unrelated background motion outside `target_bbox`.
fn binary_search_idle_onset_slot(
    slots: &mut [RoiSlot],
    count: usize,
    idle_anchor: &RoiSignature,
    target_bbox: Option<GridBBox>,
) -> usize {
    if count <= 1 {
        return 0;
    }

    let curr_sig = slots[count - 1].ensure_signature().clone();

    if let Some(bbox) = target_bbox
        && let Some(peak_prog) =
            estimate_local_onset_progress(idle_anchor, &curr_sig, bbox, &curr_sig)
        && peak_prog >= 0.50
    {
        // Trigger as soon as continuous local glyph opacity reaches 18% of full contrast
        let onset_cut = (0.18 * peak_prog).clamp(0.14, 0.35);
        let mut lo = 0usize;
        let mut hi = count - 1;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mid_sig = slots[mid].ensure_signature();
            let mid_prog = estimate_local_onset_progress(idle_anchor, &curr_sig, bbox, mid_sig)
                .unwrap_or(0.0);
            if mid_prog >= onset_cut {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        return lo;
    }

    let total_emerged = count_emerged_glyph_cells(idle_anchor, &curr_sig);
    let glyph_thresh = (total_emerged / 3).clamp(4, 10);

    let mut lo = 0usize;
    let mut hi = count - 1;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mid_sig = slots[mid].ensure_signature();
        let emerged = count_emerged_glyph_cells(idle_anchor, mid_sig);
        let dist_idle = diff_signatures(idle_anchor, mid_sig);
        let dist_curr = diff_signatures(&curr_sig, mid_sig);

        let onset_started = emerged >= glyph_thresh
            || (dist_idle.is_significant_change(IDLE_MAD_THRESH, IDLE_XOR_THRESH)
                && dist_curr.stroke_xor <= dist_idle.stroke_xor + 0.008);

        if onset_started {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

/// Estimates and subtracts causal onset detection delay `(t_raw - t_true)` without extra OCR calls:
/// 1. Sub-interval sampling & frame-burn quantization compensation inside `(t_last_absent, t_first_present]`
///    (aligns to the unbiased half-frame midpoint `(t0 + t1)/2`, matching Aegisub frame-timing convention
///    and ensuring `entry.start <= frame.time` in `subtle`'s `SubtitleRenderer`).
/// 2. Multi-frame fade-in ramp slope back-extrapolation when consecutive ring slots exhibit a rising
///    continuous opacity ramp (`r1 -> r2`), recovering the sub-threshold `0%`-opacity fade start.
fn locate_compensated_onset(
    slots: &mut [RoiSlot],
    count: usize,
    idle_anchor: &RoiSignature,
    last_idle_time: f64,
    target_bbox: Option<GridBBox>,
    frame_dur: f64,
    min_allowed_time: f64,
) -> (usize, f64) {
    if count == 0 {
        return (0, min_allowed_time.max(0.0));
    }

    let split_idx = binary_search_idle_onset_slot(slots, count, idle_anchor, target_bbox);
    let raw_t1 = slots[split_idx].time;
    let eff_fd = frame_dur.clamp(0.008, 0.085);

    let has_valid_t0 = split_idx > 0 || (last_idle_time.is_finite() && last_idle_time < raw_t1);
    let t0 = if split_idx > 0 {
        slots[split_idx - 1].time
    } else if has_valid_t0 {
        last_idle_time
    } else {
        (raw_t1 - eff_fd).max(min_allowed_time)
    };
    let gap = (raw_t1 - t0).max(0.0);

    // Measure continuous local opacity `r1` at `split_idx` (and `r2` at `split_idx + 1` for fade slope)
    let (r1, fade_extra) = if let Some(bbox) = target_bbox {
        let curr_sig = slots[count - 1].ensure_signature().clone();
        let norm_r1 = {
            let sig1 = slots[split_idx].ensure_signature();
            estimate_local_onset_progress(idle_anchor, &curr_sig, bbox, sig1).unwrap_or(1.0)
        };

        // Detect genuine rising fade-in ramp across `split_idx -> split_idx + 1`
        let ramp_back = if norm_r1 < 0.76 && split_idx + 1 < count {
            let t2 = slots[split_idx + 1].time;
            let dt12 = t2 - raw_t1;
            let norm_r2 = {
                let sig2 = slots[split_idx + 1].ensure_signature();
                estimate_local_onset_progress(idle_anchor, &curr_sig, bbox, sig2)
                    .unwrap_or(norm_r1)
            };
            if dt12 > 0.004 && norm_r2 >= norm_r1 + 0.14 {
                let slope = f64::from(norm_r2 - norm_r1) / dt12;
                (f64::from(norm_r1) / slope).min(2.2 * eff_fd)
            } else {
                0.0
            }
        } else {
            0.0
        };
        (f64::from(norm_r1), ramp_back)
    } else {
        (1.0, 0.0)
    };

    let compensated = if fade_extra > 0.004 {
        // Multi-frame fade-in: back-extrapolate past sub-threshold faint first frame(s)
        let max_shift = 2.5 * eff_fd + (gap - eff_fd).max(0.0);
        let shift = (fade_extra + 0.35 * eff_fd).min(max_shift);
        (raw_t1 - shift).max(min_allowed_time)
    } else {
        // Hard-cut onset: compensate half-frame burn-in quantization + any skipped-frame ring gap,
        // clamped strictly after `t0` so the subtitle never leaks onto the preceding empty frame!
        let skipped_gap = (gap - eff_fd).max(0.0);
        let shift = 0.5 * eff_fd.min(gap.max(eff_fd)) + (0.35 + 0.30 * r1) * skipped_gap;
        let floor_t = if has_valid_t0 {
            (t0 + 0.002).max(min_allowed_time)
        } else {
            min_allowed_time
        };
        (raw_t1 - shift).max(floor_t)
    };

    (split_idx, compensated.min(raw_t1).max(0.0))
}

/// Locates the exact active-subtitle disappearance slot and removes right-endpoint sampling bias
/// so `entry.end` sits cleanly in `(t_last_present, t_first_absent]`.
fn locate_compensated_offset(
    slots: &mut [RoiSlot],
    count: usize,
    confirmed_sig: &RoiSignature,
    last_active_time: f64,
    bbox: GridBBox,
    frame_dur: f64,
    min_allowed_time: f64,
) -> (usize, f64) {
    if count == 0 {
        return (0, min_allowed_time.max(0.0));
    }

    let split_idx = binary_search_active_change_slot(slots, count, confirmed_sig, bbox);
    let raw_t1 = slots[split_idx].time;
    let eff_fd = frame_dur.clamp(0.008, 0.085);

    let has_valid_t0 = split_idx > 0 || (last_active_time.is_finite() && last_active_time < raw_t1);
    if !has_valid_t0 {
        return (split_idx, raw_t1.max(min_allowed_time));
    }

    let t0 = if split_idx > 0 {
        slots[split_idx - 1].time
    } else {
        last_active_time
    };
    let gap = (raw_t1 - t0).clamp(0.0, 4.0 * eff_fd);
    let compensated = (raw_t1 - 0.5 * gap).max(t0 + 0.002).max(min_allowed_time);
    (split_idx, compensated.min(raw_t1))
}

/// Retains a small zero-copy sliding tail (`IDLE_OVERLAP_SLOTS - 1` frames) across idle coarse steps
/// while anchoring `idle_anchor_sig` ~130ms behind the boundary so incipient fade-ins aren't swallowed.
fn retain_idle_ring_overlap(
    ring: &mut [RoiSlot],
    ring_len: &mut usize,
    idle_anchor_sig: &mut RoiSignature,
    last_idle_time: &mut f64,
    curr_sig: RoiSignature,
    frame_time: f64,
) {
    let n = *ring_len;
    if n > IDLE_OVERLAP_SLOTS {
        let anchor_idx = n - IDLE_OVERLAP_SLOTS;
        *idle_anchor_sig = ring[anchor_idx].ensure_signature().clone();
        *last_idle_time = ring[anchor_idx].time;
        let keep = IDLE_OVERLAP_SLOTS - 1;
        let start = anchor_idx + 1;
        for i in 0..keep {
            ring.swap(i, start + i);
        }
        *ring_len = keep;
    } else {
        *idle_anchor_sig = curr_sig;
        *last_idle_time = frame_time;
        *ring_len = 0;
    }
}

fn stream_nominal_frame_duration(stream: &ffmpeg::Stream<'_>) -> f64 {
    for r in [stream.avg_frame_rate(), stream.rate()] {
        let num = f64::from(r.numerator());
        let den = f64::from(r.denominator());
        if num > 1.0 && den > 0.0 {
            let dur = den / num;
            if (0.005..=0.125).contains(&dur) {
                return dur;
            }
        }
    }
    1.0 / 24.0
}

fn open_capped_video_decoder(
    demuxer: &demux::Demuxer,
    video_stream_index: i32,
) -> Result<
    (
        demux::StreamInfo,
        codec::decoder::Video,
        Option<accel::HardwareDecoder>,
        f64,
    ),
    String,
> {
    let index_opt = (video_stream_index >= 0).then_some(video_stream_index as usize);
    let (stream_info, stream) = match index_opt {
        Some(i) => demuxer.get_stream_from_index(i),
        None => demuxer.get_stream_from_kind(demux::StreamKind::Video),
    }
    .map_err(|e| format!("未找到可用的视频轨道：{e}"))?;
    let nominal_frame_dur = stream_nominal_frame_duration(&stream);

    let codec = decoder::find(stream.parameters().id())
        .ok_or_else(|| format!("不支持的视频编码格式：{:?}", stream.parameters().id()))?;

    let mut decoder_ctx = codec::Context::new_with_codec(codec).decoder();
    let accel_name = if cfg!(windows) {
        "d3d11va"
    } else if cfg!(target_os = "macos") {
        "videotoolbox"
    } else {
        ""
    };

    let hw_accel = if !accel_name.is_empty()
        && accel::HardwareDecoder::available_types()
            .iter()
            .any(|x| x == accel_name)
    {
        accel::HardwareDecoder::create(accel_name, &mut decoder_ctx).ok()
    } else {
        None
    };

    let capped_threads = if hw_accel.is_some() {
        num_cpus::get().clamp(1, 3)
    } else {
        (num_cpus::get() * 3 / 4).clamp(2, 8)
    };
    decoder_ctx.set_threading(codec::threading::Config {
        kind: codec::threading::Type::Frame,
        count: capped_threads,
    });

    decoder_ctx
        .set_parameters(stream.parameters())
        .map_err(|e| format!("配置视频解码参数失败：{e}"))?;
    let video_dec = decoder_ctx
        .video()
        .map_err(|e| format!("打开视频解码器失败：{e}"))?;

    debug!(
        "hardsub::open_capped_video_decoder: stream={}, size={}x{}, threads={}, hwaccel={}",
        stream_info.index(),
        video_dec.width(),
        video_dec.height(),
        capped_threads,
        hw_accel.is_some()
    );

    Ok((stream_info, video_dec, hw_accel, nominal_frame_dur))
}

/// Combines consolidated cues from 1 or 2 vertical `OcrAnchor` tracks (e.g. bilingual top + bottom lines).
fn combine_multi_anchor_cues(mut per_anchor: Vec<Vec<FinalSrtCue>>) -> Vec<FinalSrtCue> {
    if per_anchor.is_empty() {
        return Vec::new();
    }
    if per_anchor.len() == 1 {
        return per_anchor.pop().unwrap();
    }

    let top_track = std::mem::take(&mut per_anchor[0]);
    let bot_track = std::mem::take(&mut per_anchor[1]);
    let mut used_bot = vec![false; bot_track.len()];
    let mut combined: Vec<FinalSrtCue> = Vec::with_capacity(top_track.len() + bot_track.len());

    for top in top_track {
        let top_dur = (top.end - top.start).max(0.04);
        let mut matched_bi: Option<usize> = None;
        for (bi, bot) in bot_track.iter().enumerate() {
            if used_bot[bi] {
                continue;
            }
            let overlap = (top.end.min(bot.end) - top.start.max(bot.start)).max(0.0);
            let bot_dur = (bot.end - bot.start).max(0.04);
            let min_dur = top_dur.min(bot_dur);
            if overlap >= min_dur * 0.55
                && (top.start - bot.start).abs() <= 0.65
                && (top.end - bot.end).abs() <= 0.65
            {
                matched_bi = Some(bi);
                break;
            }
        }

        if let Some(bi) = matched_bi {
            used_bot[bi] = true;
            let bot = &bot_track[bi];
            let text = if top.text == bot.text {
                top.text
            } else {
                format!("{}\n{}", top.text, bot.text)
            };
            combined.push(FinalSrtCue {
                start: top.start.min(bot.start),
                end: top.end.max(bot.end),
                text,
            });
        } else {
            combined.push(top);
        }
    }

    for (bi, bot) in bot_track.into_iter().enumerate() {
        if !used_bot[bi] {
            combined.push(bot);
        }
    }

    combined.sort_by(|a, b| a.start.total_cmp(&b.start));

    // Resolve any minor timestamp overlaps after merging tracks
    let mut clean: Vec<FinalSrtCue> = Vec::with_capacity(combined.len());
    for item in combined {
        let mut start = item.start;
        if let Some(prev) = clean.last_mut()
            && start < prev.end
        {
            let mid = 0.5 * (prev.end + start);
            if mid > prev.start + 0.04 && item.end > mid + 0.04 {
                prev.end = mid;
                start = mid;
            } else {
                start = prev.end;
            }
        }
        if item.end > start + 0.03 {
            clean.push(FinalSrtCue {
                start,
                end: item.end,
                text: item.text,
            });
        }
    }
    clean
}

/// Stage 2 (`pipeline` — SubtitleOCR-style Anchor-Locked Batched Recognition):
/// Tracks 1–2 tight single-line `OcrAnchor` strips, skips 75% of redundant GPU->CPU frame transfers,
/// auto-trims horizontal empty margins in 0.02 ms, and feeds up to 8 tight line crops per batched
/// CoreML / DirectML / CPU recognition call (completely bypassing per-frame 2D DBNet detection!).
#[allow(clippy::too_many_lines)]
#[allow(clippy::too_many_arguments)]
fn run_anchor_fast_pipeline(
    path: &Path,
    video_stream_index: i32,
    anchors: &[OcrAnchor],
    window: ScanWindow,
    sample_fps: f64,
    high_contrast: bool,
    similarity_threshold: f64,
    ocr_session: &mut OcrSession,
    cancel_flag: &Arc<AtomicBool>,
    channel: &Channel<OcrEvent>,
) -> Result<Option<(String, usize)>, String> {
    let mut demuxer =
        demux::Demuxer::open(path).map_err(|e| format!("无法打开媒体文件：{e}"))?;
    let (stream_info, mut video_dec, hw_accel, nominal_frame_dur) =
        open_capped_video_decoder(&demuxer, video_stream_index)?;

    let frame_w = video_dec.width();
    let frame_h = video_dec.height();
    if frame_w == 0 || frame_h == 0 {
        return Err("视频帧尺寸无效 (0x0)".to_string());
    }

    let total_duration = demuxer.duration().0.max(0.0);
    let total_bytes = (demuxer.byte_size() as f64).max(1.0);
    let timebase = stream_info.timebase();
    let target_stream_idx = stream_info.index();
    let coarse_interval = 1.0 / sample_fps.clamp(1.0, 8.0);
    let ring_slot_interval = MIN_RING_SLOT_INTERVAL_SEC.min(coarse_interval * 0.5);

    // Jump straight to the user-selected start point (skipping OP / earlier content entirely)
    let hit_end = std::cell::Cell::new(false);
    if window.t_start > 0.5 {
        let _ = demuxer.seek_stream(units::Seconds(window.t_start), &stream_info);
        video_dec.flush();
    }

    struct CandidateSeg {
        anchor_idx: usize,
        start: f64,
        end: f64,
        text: Option<String>,
        confidence: f32,
    }

    struct ActiveLineState {
        seg_id: usize,
        start: f64,
        confirmed_sig: RoiSignature,
        bbox: GridBBox,
        slice_started_time: f64,
    }

    struct AnchorTracker {
        px_roi: (u32, u32, u32, u32),
        ring: Vec<RoiSlot>,
        ring_len: usize,
        idle_anchor_sig: RoiSignature,
        last_idle_time: f64,
        last_active_time: f64,
        prev_seg_end: f64,
        has_anchor: bool,
        active: Option<ActiveLineState>,
    }

    let mut trackers: Vec<AnchorTracker> = anchors
        .iter()
        .map(|a| {
            let roi = OcrRoi {
                x: a.x,
                y: a.y,
                width: a.width,
                height: a.height,
            };
            let px = compute_pixel_roi(frame_w, frame_h, &roi);
            let bytes = (px.2 as usize) * (px.3 as usize);
            AnchorTracker {
                px_roi: px,
                ring: (0..RING_CAP)
                    .map(|_| RoiSlot {
                        time: 0.0,
                        gray: GrayBuffer::with_capacity(bytes),
                        sig: RoiSignature::default(),
                        has_sig: false,
                    })
                    .collect(),
                ring_len: 0,
                idle_anchor_sig: RoiSignature::default(),
                last_idle_time: f64::NEG_INFINITY,
                last_active_time: f64::NEG_INFINITY,
                prev_seg_end: window.t_start,
                has_anchor: false,
                active: None,
            }
        })
        .collect();

    let mut roi_extractor = RoiExtractor::new();
    let mut segments: Vec<CandidateSeg> = Vec::new();
    let mut batch_seg_ids: Vec<usize> = Vec::with_capacity(REC_BATCH_SIZE);
    let mut batch_crops: Vec<image::RgbImage> = Vec::with_capacity(REC_BATCH_SIZE);
    let mut recognized_valid_slices = 0usize;

    let mut last_buffered_time = f64::NEG_INFINITY;
    let mut last_coarse_time = f64::NEG_INFINITY;
    let mut last_seen_frame_time = 0.0f64;
    let mut has_seen_frame = false;
    let mut live_frame_dur = nominal_frame_dur;

    let mut decoded_frame = ffmpeg::frame::Video::empty();
    let mut sw_frame = ffmpeg::frame::Video::empty();
    let pipeline_start = Instant::now();
    let mut last_report = Instant::now();
    let mut last_batch_flush = Instant::now();

    let flush_batch = |ocr_session: &mut OcrSession,
                       batch_seg_ids: &mut Vec<usize>,
                       batch_crops: &mut Vec<image::RgbImage>,
                       segments: &mut [CandidateSeg],
                       recognized_valid_slices: &mut usize,
                       last_batch_flush: &mut Instant|
     -> Result<(), String> {
        if batch_crops.is_empty() {
            return Ok(());
        }
        let results = ocr_session.recognize_line_batch(batch_crops, cancel_flag)?;
        for (&seg_id, out) in batch_seg_ids.iter().zip(results) {
            if postprocess::is_meaningful_subtitle(&out.text, out.confidence, MIN_HARDSUB_CONF) {
                segments[seg_id].text = Some(out.text);
                segments[seg_id].confidence = out.confidence;
                *recognized_valid_slices += 1;
            }
        }
        batch_seg_ids.clear();
        batch_crops.clear();
        *last_batch_flush = Instant::now();
        Ok(())
    };

    let mut step_frame = |decoded_raw: &ffmpeg::frame::Video,
                          pkt_pos: isize|
     -> Result<bool, String> {
        if cancel_flag.load(Ordering::Relaxed) {
            return Ok(false);
        }

        // Read PTS BEFORE transferring hardware GPU surface to CPU RAM!
        let raw_ts = decoded_raw.pts().unwrap_or(decoded_raw.packet().dts);
        let frame_time = units::Timestamp(raw_ts).to_seconds(timebase).0;
        if !frame_time.is_finite() || frame_time < -0.5 {
            return Ok(true);
        }
        let frame_time = frame_time.max(0.0);
        if frame_time + 0.02 < window.t_start {
            return Ok(true);
        }
        if window.is_past_end(frame_time) {
            hit_end.set(true);
            return Ok(true);
        }
        if frame_time + 0.000_5 < last_seen_frame_time && last_buffered_time.is_finite() {
            return Ok(true);
        }
        if has_seen_frame {
            let dt = frame_time - last_seen_frame_time;
            if (0.008..=0.090).contains(&dt) {
                live_frame_dur = 0.85 * live_frame_dur + 0.15 * dt;
            }
        }
        has_seen_frame = true;
        last_seen_frame_time = frame_time;

        let is_coarse_due = (frame_time - last_coarse_time) >= coarse_interval;
        if !is_coarse_due && (frame_time - last_buffered_time) < ring_slot_interval {
            return Ok(true);
        }

        let frame: &ffmpeg::frame::Video =
            if hw_accel.is_some() && accel::HardwareDecoder::is_hw_frame(decoded_raw) {
                if let Err(e) = accel::HardwareDecoder::transfer_frame(decoded_raw, &mut sw_frame) {
                    warn!("hardsub::run_anchor_fast_pipeline: hw frame transfer failed: {e}");
                    return Ok(true);
                }
                &sw_frame
            } else {
                decoded_raw
            };
        last_buffered_time = frame_time;

        for tr in &mut trackers {
            if tr.ring_len == RING_CAP {
                let mut keep = 0usize;
                for src_i in (1..RING_CAP).step_by(2) {
                    tr.ring.swap(keep, src_i);
                    keep += 1;
                }
                tr.ring_len = keep;
            }
            let slot = &mut tr.ring[tr.ring_len];
            roi_extractor.extract(frame, tr.px_roi, &mut slot.gray)?;
            slot.time = frame_time;
            slot.has_sig = false;
            tr.ring_len += 1;
        }

        if !is_coarse_due {
            return Ok(true);
        }
        last_coarse_time = frame_time;

        for (a_idx, tr) in trackers.iter_mut().enumerate() {
            let curr_idx = tr.ring_len - 1;
            let curr_sig = tr.ring[curr_idx].ensure_signature().clone();
            let (rx, ry, rw, rh) = tr.px_roi;
            let trimmed = trim_anchor_line_horizontal_span(&curr_sig, rw, rh);

            if !tr.has_anchor {
                tr.has_anchor = true;
                if let Some((tx, tw, bbox)) = trimmed {
                    let crop =
                        roi_extractor.extract_line_crop_rgb(frame, (rx + tx, ry, tw, rh), high_contrast)?;
                    let dur = (coarse_interval * 0.5).min(0.20);
                    let seg_id = segments.len();
                    segments.push(CandidateSeg {
                        anchor_idx: a_idx,
                        start: frame_time,
                        end: frame_time + dur,
                        text: None,
                        confidence: 0.0,
                    });
                    batch_seg_ids.push(seg_id);
                    batch_crops.push(crop);
                    tr.last_active_time = frame_time;
                    tr.active = Some(ActiveLineState {
                        seg_id,
                        start: frame_time,
                        confirmed_sig: curr_sig,
                        bbox,
                        slice_started_time: frame_time,
                    });
                } else {
                    tr.idle_anchor_sig = curr_sig;
                    tr.last_idle_time = frame_time;
                }
                tr.ring_len = 0;
                continue;
            }

            if tr.active.is_some() {
                let (presence, slice_span_exceeded, confirmed_clone, prev_bbox) = {
                    let act = tr.active.as_ref().unwrap();
                    let pres =
                        check_active_subtitle_presence(&act.confirmed_sig, act.bbox, &curr_sig);
                    let exceeded =
                        (frame_time - act.slice_started_time) >= MAX_UNVERIFIED_SPAN_SEC;
                    (pres, exceeded, act.confirmed_sig.clone(), act.bbox)
                };

                if presence.unchanged && !slice_span_exceeded {
                    let act = tr.active.as_ref().unwrap();
                    segments[act.seg_id].end = frame_time;
                    tr.last_active_time = frame_time;
                    tr.ring_len = 0;
                } else if presence.unchanged && slice_span_exceeded {
                    // Seamless periodic verification slice (`gap = 0.0s`): prevents any possible long tail
                    // while unifying automatically in `postprocess` if text is still identical!
                    let prev_act = tr.active.take().unwrap();
                    let slice_end = frame_time.max(prev_act.start + 0.04);
                    segments[prev_act.seg_id].end = slice_end;
                    tr.prev_seg_end = slice_end;

                    if let Some((tx, tw, new_bbox)) = trimmed {
                        let crop = roi_extractor.extract_line_crop_rgb(
                            frame,
                            (rx + tx, ry, tw, rh),
                            high_contrast,
                        )?;
                        let seg_id = segments.len();
                        segments.push(CandidateSeg {
                            anchor_idx: a_idx,
                            start: frame_time,
                            end: frame_time + 0.04,
                            text: None,
                            confidence: 0.0,
                        });
                        batch_seg_ids.push(seg_id);
                        batch_crops.push(crop);
                        tr.last_active_time = frame_time;
                        tr.active = Some(ActiveLineState {
                            seg_id,
                            start: frame_time,
                            confirmed_sig: curr_sig,
                            bbox: new_bbox,
                            slice_started_time: frame_time,
                        });
                    } else {
                        tr.idle_anchor_sig = curr_sig;
                        tr.last_idle_time = frame_time;
                    }
                    tr.ring_len = 0;
                } else {
                    // Subtitle disappeared or changed -> locate compensated offset, and if a new
                    // subtitle appeared later in the same window, independently locate its onset!
                    let prev_act = tr.active.take().unwrap();
                    let (off_idx, off_time) = locate_compensated_offset(
                        &mut tr.ring,
                        tr.ring_len,
                        &confirmed_clone,
                        tr.last_active_time,
                        prev_bbox,
                        live_frame_dur,
                        prev_act.start + 0.04,
                    );
                    segments[prev_act.seg_id].end = off_time;
                    tr.prev_seg_end = off_time;

                    if let Some((tx, tw, new_bbox)) = trimmed {
                        let onset_time = if off_idx + 1 < tr.ring_len {
                            let post_off_idle = tr.ring[off_idx].ensure_signature().clone();
                            let post_off_idle_t = tr.ring[off_idx].time;
                            let (_, new_start) = locate_compensated_onset(
                                &mut tr.ring[off_idx..],
                                tr.ring_len - off_idx,
                                &post_off_idle,
                                post_off_idle_t,
                                Some(new_bbox),
                                live_frame_dur,
                                off_time,
                            );
                            new_start
                        } else {
                            off_time
                        };

                        let crop = roi_extractor.extract_line_crop_rgb(
                            frame,
                            (rx + tx, ry, tw, rh),
                            high_contrast,
                        )?;
                        let seg_id = segments.len();
                        segments.push(CandidateSeg {
                            anchor_idx: a_idx,
                            start: onset_time,
                            end: frame_time.max(onset_time + 0.04),
                            text: None,
                            confidence: 0.0,
                        });
                        batch_seg_ids.push(seg_id);
                        batch_crops.push(crop);
                        tr.last_active_time = frame_time;
                        tr.active = Some(ActiveLineState {
                            seg_id,
                            start: onset_time,
                            confirmed_sig: curr_sig,
                            bbox: new_bbox,
                            slice_started_time: frame_time,
                        });
                    } else {
                        tr.idle_anchor_sig = curr_sig;
                        tr.last_idle_time = frame_time;
                    }
                    tr.ring_len = 0;
                }
            } else {
                // Idle mode: check if new subtitle glyphs emerged inside this anchor strip
                let diff = diff_signatures(&tr.idle_anchor_sig, &curr_sig);
                let emerged = count_emerged_glyph_cells(&tr.idle_anchor_sig, &curr_sig);
                let onset = trimmed.is_some()
                    && (emerged >= 8
                        || diff.is_significant_change(IDLE_MAD_THRESH, IDLE_XOR_THRESH));

                if !onset {
                    retain_idle_ring_overlap(
                        &mut tr.ring,
                        &mut tr.ring_len,
                        &mut tr.idle_anchor_sig,
                        &mut tr.last_idle_time,
                        curr_sig,
                        frame_time,
                    );
                } else {
                    let (tx, tw, new_bbox) = trimmed.unwrap();
                    let min_start = tr.prev_seg_end.max(window.t_start);
                    let (_, onset_time) = locate_compensated_onset(
                        &mut tr.ring,
                        tr.ring_len,
                        &tr.idle_anchor_sig,
                        tr.last_idle_time,
                        Some(new_bbox),
                        live_frame_dur,
                        min_start,
                    );
                    let crop = roi_extractor.extract_line_crop_rgb(
                        frame,
                        (rx + tx, ry, tw, rh),
                        high_contrast,
                    )?;
                    let seg_id = segments.len();
                    segments.push(CandidateSeg {
                        anchor_idx: a_idx,
                        start: onset_time,
                        end: frame_time.max(onset_time + 0.04),
                        text: None,
                        confidence: 0.0,
                    });
                    batch_seg_ids.push(seg_id);
                    batch_crops.push(crop);
                    tr.last_active_time = frame_time;
                    tr.active = Some(ActiveLineState {
                        seg_id,
                        start: onset_time,
                        confirmed_sig: curr_sig,
                        bbox: new_bbox,
                        slice_started_time: frame_time,
                    });
                    tr.ring_len = 0;
                }
            }
        }

        if batch_crops.len() >= REC_BATCH_SIZE
            || (!batch_crops.is_empty() && last_batch_flush.elapsed() >= Duration::from_millis(450))
        {
            flush_batch(
                ocr_session,
                &mut batch_seg_ids,
                &mut batch_crops,
                &mut segments,
                &mut recognized_valid_slices,
                &mut last_batch_flush,
            )?;
        }

        if last_report.elapsed() >= Duration::from_millis(100) {
            let prog = if total_duration > 0.0 || window.t_end.is_some() {
                window.progress(frame_time, total_duration)
            } else if pkt_pos > 0 {
                ((pkt_pos as f64) / total_bytes).clamp(0.0, 0.99)
            } else {
                0.0
            };
            let wall = pipeline_start.elapsed().as_secs_f64().max(0.001);
            let processed = (frame_time - window.t_start).max(0.0);
            let _ = channel.send(OcrEvent::Progress {
                progress: prog,
                current_time: frame_time,
                recognized_count: recognized_valid_slices,
                speed_up: processed / wall,
            });
            last_report = Instant::now();
        }

        Ok(true)
    };

    while let Some((pkt_stream_idx, packet)) = demuxer.next_packet() {
        if cancel_flag.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if hit_end.get() {
            break;
        }
        if pkt_stream_idx != target_stream_idx {
            continue;
        }
        let pkt_pos = packet.position();
        match video_dec.send_packet(&packet) {
            Ok(()) | Err(ffmpeg::Error::Other { errno: EAGAIN }) => {}
            Err(_) => continue,
        }
        loop {
            match video_dec.receive_frame(&mut decoded_frame) {
                Ok(()) => {
                    if !step_frame(&decoded_frame, pkt_pos)? {
                        return Ok(None);
                    }
                    if hit_end.get() {
                        break;
                    }
                }
                Err(ffmpeg::Error::Other { errno: EAGAIN }) | Err(ffmpeg::Error::Eof) => break,
                Err(_) => break,
            }
        }
    }

    let _ = video_dec.send_eof();
    while !hit_end.get() && video_dec.receive_frame(&mut decoded_frame).is_ok() {
        if !step_frame(&decoded_frame, -1)? {
            return Ok(None);
        }
    }

    let end_cap = window.t_end.unwrap_or(f64::INFINITY);
    for tr in &mut trackers {
        if let Some(trailing) = tr.active.take() {
            segments[trailing.seg_id].end =
                last_seen_frame_time.min(end_cap).max(trailing.start + 0.08);
        }
    }

    flush_batch(
        ocr_session,
        &mut batch_seg_ids,
        &mut batch_crops,
        &mut segments,
        &mut recognized_valid_slices,
        &mut last_batch_flush,
    )?;

    if cancel_flag.load(Ordering::Relaxed) {
        return Ok(None);
    }

    let mut per_anchor_raw: Vec<Vec<RawOcrCue>> = vec![Vec::new(); anchors.len()];
    for seg in segments {
        if let Some(text) = seg.text {
            per_anchor_raw[seg.anchor_idx].push(RawOcrCue {
                start: seg.start,
                end: seg.end,
                text,
                confidence: seg.confidence,
                lines: Vec::new(),
            });
        }
    }

    let per_anchor_final: Vec<Vec<FinalSrtCue>> = per_anchor_raw
        .into_iter()
        .map(|raw| postprocess::merge_and_filter_cues(raw, similarity_threshold, 0.16, 0.38, false))
        .collect();

    let final_cues = combine_multi_anchor_cues(per_anchor_final);
    let count = final_cues.len();
    let srt = postprocess::format_srt(&final_cues);
    Ok(Some((srt, count)))
}

/// Fallback manual arbitrary-ROI pipeline (used only when user explicitly unchecks `autoDetectRoi`).
#[allow(clippy::too_many_lines)]
#[allow(clippy::too_many_arguments)]
fn run_manual_roi_pipeline(
    path: &Path,
    video_stream_index: i32,
    roi: &OcrRoi,
    window: ScanWindow,
    sample_fps: f64,
    high_contrast: bool,
    similarity_threshold: f64,
    ocr_session: &mut OcrSession,
    cancel_flag: &Arc<AtomicBool>,
    channel: &Channel<OcrEvent>,
) -> Result<Option<(String, usize)>, String> {
    let mut demuxer =
        demux::Demuxer::open(path).map_err(|e| format!("无法打开媒体文件：{e}"))?;
    let (stream_info, mut video_dec, hw_accel, nominal_frame_dur) =
        open_capped_video_decoder(&demuxer, video_stream_index)?;

    let frame_w = video_dec.width();
    let frame_h = video_dec.height();
    if frame_w == 0 || frame_h == 0 {
        return Err("视频帧尺寸无效 (0x0)".to_string());
    }

    let px_roi = compute_pixel_roi(frame_w, frame_h, roi);
    let roi_bytes = (px_roi.2 as usize) * (px_roi.3 as usize);
    let total_duration = demuxer.duration().0.max(0.0);
    let total_bytes = (demuxer.byte_size() as f64).max(1.0);
    let timebase = stream_info.timebase();
    let target_stream_idx = stream_info.index();
    let coarse_interval = 1.0 / sample_fps.clamp(1.0, 8.0);
    let ring_slot_interval = MIN_RING_SLOT_INTERVAL_SEC.min(coarse_interval * 0.5);

    // Jump straight to the user-selected start point (skipping OP / earlier content entirely)
    let hit_end = std::cell::Cell::new(false);
    if window.t_start > 0.5 {
        let _ = demuxer.seek_stream(units::Seconds(window.t_start), &stream_info);
        video_dec.flush();
    }

    struct ManualActiveSeg {
        start: f64,
        end: f64,
        text: String,
        confidence: f32,
        best_score: f64,
        lines: Vec<OcrLineMetric>,
        confirmed_sig: RoiSignature,
        bbox: GridBBox,
        last_verified_time: f64,
    }

    let mut roi_extractor = RoiExtractor::new();
    let mut ring: Vec<RoiSlot> = (0..RING_CAP)
        .map(|_| RoiSlot {
            time: 0.0,
            gray: GrayBuffer::with_capacity(roi_bytes),
            sig: RoiSignature::default(),
            has_sig: false,
        })
        .collect();
    let mut ring_len = 0usize;

    let mut idle_anchor_sig = RoiSignature::default();
    let mut last_idle_time = f64::NEG_INFINITY;
    let mut last_active_time = f64::NEG_INFINITY;
    let mut prev_seg_end = window.t_start;
    let mut has_anchor = false;
    let mut last_buffered_time = f64::NEG_INFINITY;
    let mut last_coarse_time = f64::NEG_INFINITY;
    let mut last_seen_frame_time = 0.0f64;
    let mut has_seen_frame = false;
    let mut live_frame_dur = nominal_frame_dur;

    let mut upscale_scratch = GrayBuffer::with_capacity(roi_bytes * 4);
    let mut ocr_gray_buf =
        GrayBuffer::with_capacity((px_roi.2 as usize * 2 + 64) * (px_roi.3 as usize * 2 + 64));
    let mut ocr_rgb_buf = image::RgbImage::new(1, 1);

    let mut active_seg: Option<ManualActiveSeg> = None;
    let mut raw_cues: Vec<RawOcrCue> = Vec::new();
    let mut decoded_frame = ffmpeg::frame::Video::empty();
    let mut sw_frame = ffmpeg::frame::Video::empty();
    let pipeline_start = Instant::now();
    let mut last_report = Instant::now();

    let commit_seg = |seg: ManualActiveSeg, raw_cues: &mut Vec<RawOcrCue>| {
        raw_cues.push(RawOcrCue {
            start: seg.start,
            end: seg.end.max(seg.start + 0.04),
            text: seg.text,
            confidence: seg.confidence,
            lines: seg.lines,
        });
    };

    let mut step_frame = |decoded_raw: &ffmpeg::frame::Video,
                          pkt_pos: isize|
     -> Result<bool, String> {
        if cancel_flag.load(Ordering::Relaxed) {
            return Ok(false);
        }

        let raw_ts = decoded_raw.pts().unwrap_or(decoded_raw.packet().dts);
        let frame_time = units::Timestamp(raw_ts).to_seconds(timebase).0;
        if !frame_time.is_finite() || frame_time < -0.5 {
            return Ok(true);
        }
        let frame_time = frame_time.max(0.0);
        if frame_time + 0.02 < window.t_start {
            return Ok(true);
        }
        if window.is_past_end(frame_time) {
            hit_end.set(true);
            return Ok(true);
        }
        if frame_time + 0.000_5 < last_seen_frame_time && has_anchor {
            return Ok(true);
        }
        if has_seen_frame {
            let dt = frame_time - last_seen_frame_time;
            if (0.008..=0.090).contains(&dt) {
                live_frame_dur = 0.85 * live_frame_dur + 0.15 * dt;
            }
        }
        has_seen_frame = true;
        last_seen_frame_time = frame_time;

        let is_coarse_due = !has_anchor || (frame_time - last_coarse_time) >= coarse_interval;
        if !is_coarse_due && (frame_time - last_buffered_time) < ring_slot_interval {
            return Ok(true);
        }

        let frame: &ffmpeg::frame::Video =
            if hw_accel.is_some() && accel::HardwareDecoder::is_hw_frame(decoded_raw) {
                if accel::HardwareDecoder::transfer_frame(decoded_raw, &mut sw_frame).is_err() {
                    return Ok(true);
                }
                &sw_frame
            } else {
                decoded_raw
            };
        last_buffered_time = frame_time;

        if ring_len == RING_CAP {
            let mut keep = 0usize;
            for src_i in (1..RING_CAP).step_by(2) {
                ring.swap(keep, src_i);
                keep += 1;
            }
            ring_len = keep;
        }

        let slot = &mut ring[ring_len];
        roi_extractor.extract(frame, px_roi, &mut slot.gray)?;
        slot.time = frame_time;
        slot.has_sig = false;
        ring_len += 1;

        if !is_coarse_due {
            return Ok(true);
        }
        last_coarse_time = frame_time;

        let curr_idx = ring_len - 1;
        let curr_sig = ring[curr_idx].ensure_signature().clone();
        let curr_has_text =
            curr_sig.stroke_density >= MIN_STROKE_DENSITY || curr_sig.glyph_count >= 8;

        if !has_anchor {
            has_anchor = true;
            if curr_has_text {
                roi_extractor.extract_rgb_for_ocr(frame, px_roi, high_contrast, &mut ocr_rgb_buf)?;
                let ocr_res = ocr_session.recognize_rgb(&ocr_rgb_buf, cancel_flag)?;
                if postprocess::is_meaningful_subtitle(
                    &ocr_res.text,
                    ocr_res.confidence,
                    MIN_HARDSUB_CONF,
                ) {
                    let dur = (coarse_interval * 0.5).min(0.20);
                    let score = postprocess::candidate_quality_score(
                        &ocr_res.text,
                        ocr_res.confidence,
                        dur,
                    );
                    let bbox = lines_to_grid_bbox(
                        &ocr_res.lines,
                        (ocr_rgb_buf.width(), ocr_rgb_buf.height()),
                        curr_sig.grid_w,
                        curr_sig.grid_h,
                    );
                    active_seg = Some(ManualActiveSeg {
                        start: frame_time,
                        end: frame_time + dur,
                        text: ocr_res.text,
                        confidence: ocr_res.confidence,
                        best_score: score,
                        lines: ocr_res.lines,
                        confirmed_sig: curr_sig,
                        bbox,
                        last_verified_time: frame_time,
                    });
                    last_active_time = frame_time;
                } else {
                    idle_anchor_sig = curr_sig;
                    last_idle_time = frame_time;
                }
            } else {
                idle_anchor_sig = curr_sig;
                last_idle_time = frame_time;
            }
            ring_len = 0;
        } else if active_seg.is_some() {
            let (presence, heartbeat_due, confirmed_clone, bbox, seg_start) = {
                let seg = active_seg.as_ref().unwrap();
                let pres = check_active_subtitle_presence(&seg.confirmed_sig, seg.bbox, &curr_sig);
                let hb = (frame_time - seg.last_verified_time) >= MAX_UNVERIFIED_SPAN_SEC;
                (pres, hb, seg.confirmed_sig.clone(), seg.bbox, seg.start)
            };

            if presence.unchanged && !heartbeat_due {
                let seg = active_seg.as_mut().unwrap();
                seg.end = frame_time;
                seg.best_score = postprocess::candidate_quality_score(
                    &seg.text,
                    seg.confidence,
                    seg.end - seg.start,
                );
                last_active_time = frame_time;
                ring_len = 0;
            } else {
                let (split_idx, transition_time) = locate_compensated_offset(
                    &mut ring,
                    ring_len,
                    &confirmed_clone,
                    last_active_time,
                    bbox,
                    live_frame_dur,
                    seg_start + 0.04,
                );

                if !curr_has_text {
                    if let Some(mut finished) = active_seg.take() {
                        finished.end = transition_time.max(finished.start + 0.04);
                        prev_seg_end = finished.end;
                        commit_seg(finished, &mut raw_cues);
                    }
                    idle_anchor_sig = curr_sig;
                    last_idle_time = frame_time;
                } else {
                    roi_extractor.extract_rgb_for_ocr(
                        frame,
                        px_roi,
                        high_contrast,
                        &mut ocr_rgb_buf,
                    )?;
                    let mut ocr_dims = (ocr_rgb_buf.width(), ocr_rgb_buf.height());
                    let mut ocr_res = ocr_session.recognize_rgb(&ocr_rgb_buf, cancel_flag)?;
                    if !postprocess::is_meaningful_subtitle(
                        &ocr_res.text,
                        ocr_res.confidence,
                        MIN_HARDSUB_CONF,
                    ) && !heartbeat_due
                        && split_idx + 1 < curr_idx
                    {
                        prepare_hardsub_for_ocr(
                            &ring[split_idx + 1].gray,
                            high_contrast,
                            &mut upscale_scratch,
                            &mut ocr_gray_buf,
                        );
                        let fb = ocr_session.recognize_gray(&ocr_gray_buf, cancel_flag)?;
                        if postprocess::is_meaningful_subtitle(
                            &fb.text,
                            fb.confidence,
                            MIN_HARDSUB_CONF,
                        ) {
                            ocr_dims = (ocr_gray_buf.width, ocr_gray_buf.height);
                            ocr_res = fb;
                        }
                    }

                    if postprocess::is_meaningful_subtitle(
                        &ocr_res.text,
                        ocr_res.confidence,
                        MIN_HARDSUB_CONF,
                    ) {
                        let new_bbox = lines_to_grid_bbox(
                            &ocr_res.lines,
                            ocr_dims,
                            curr_sig.grid_w,
                            curr_sig.grid_h,
                        );
                        let same_cue = {
                            let seg = active_seg.as_ref().unwrap();
                            postprocess::are_same_subtitle_cue(
                                &seg.text,
                                (transition_time - seg.start).max(0.08),
                                &ocr_res.text,
                                (frame_time - transition_time).max(0.08),
                                0.0,
                                similarity_threshold,
                            )
                        };

                        if same_cue {
                            let seg = active_seg.as_mut().unwrap();
                            seg.end = frame_time.max(seg.end);
                            seg.last_verified_time = frame_time;
                            seg.confirmed_sig = curr_sig;
                            seg.bbox = new_bbox;
                            let new_score = postprocess::candidate_quality_score(
                                &ocr_res.text,
                                ocr_res.confidence,
                                (frame_time - transition_time).max(0.08),
                            );
                            if new_score > seg.best_score {
                                seg.text = ocr_res.text;
                                seg.confidence = ocr_res.confidence;
                                seg.lines = ocr_res.lines;
                            }
                            seg.best_score = postprocess::candidate_quality_score(
                                &seg.text,
                                seg.confidence,
                                seg.end - seg.start,
                            );
                            last_active_time = frame_time;
                        } else {
                            let mut min_next = transition_time;
                            if let Some(mut finished) = active_seg.take() {
                                finished.end = transition_time.max(finished.start + 0.04);
                                prev_seg_end = finished.end;
                                min_next = finished.end;
                                commit_seg(finished, &mut raw_cues);
                            }
                            let next_start = if split_idx + 1 < ring_len {
                                let post_idle = ring[split_idx].ensure_signature().clone();
                                let post_idle_t = ring[split_idx].time;
                                let (_, st) = locate_compensated_onset(
                                    &mut ring[split_idx..],
                                    ring_len - split_idx,
                                    &post_idle,
                                    post_idle_t,
                                    Some(new_bbox),
                                    live_frame_dur,
                                    min_next,
                                );
                                st
                            } else {
                                min_next
                            };
                            let new_dur = (frame_time - next_start).max(0.08);
                            let new_score = postprocess::candidate_quality_score(
                                &ocr_res.text,
                                ocr_res.confidence,
                                new_dur,
                            );
                            active_seg = Some(ManualActiveSeg {
                                start: next_start,
                                end: frame_time.max(next_start + 0.04),
                                text: ocr_res.text,
                                confidence: ocr_res.confidence,
                                best_score: new_score,
                                lines: ocr_res.lines,
                                confirmed_sig: curr_sig,
                                bbox: new_bbox,
                                last_verified_time: frame_time,
                            });
                            last_active_time = frame_time;
                        }
                    } else {
                        if let Some(mut finished) = active_seg.take() {
                            finished.end = transition_time.max(finished.start + 0.04);
                            prev_seg_end = finished.end;
                            commit_seg(finished, &mut raw_cues);
                        }
                        idle_anchor_sig = curr_sig;
                        last_idle_time = frame_time;
                    }
                }
                ring_len = 0;
            }
        } else {
            let diff = diff_signatures(&idle_anchor_sig, &curr_sig);
            let emerged = count_emerged_glyph_cells(&idle_anchor_sig, &curr_sig);
            if !(curr_has_text
                && (emerged >= 10 || diff.is_significant_change(IDLE_MAD_THRESH, IDLE_XOR_THRESH)))
            {
                retain_idle_ring_overlap(
                    &mut ring,
                    &mut ring_len,
                    &mut idle_anchor_sig,
                    &mut last_idle_time,
                    curr_sig,
                    frame_time,
                );
            } else {
                roi_extractor.extract_rgb_for_ocr(frame, px_roi, high_contrast, &mut ocr_rgb_buf)?;
                let ocr_dims = (ocr_rgb_buf.width(), ocr_rgb_buf.height());
                let ocr_res = ocr_session.recognize_rgb(&ocr_rgb_buf, cancel_flag)?;
                if postprocess::is_meaningful_subtitle(
                    &ocr_res.text,
                    ocr_res.confidence,
                    MIN_HARDSUB_CONF,
                ) {
                    let bbox = lines_to_grid_bbox(
                        &ocr_res.lines,
                        ocr_dims,
                        curr_sig.grid_w,
                        curr_sig.grid_h,
                    );
                    let min_start = prev_seg_end.max(window.t_start);
                    let (_, onset_time) = locate_compensated_onset(
                        &mut ring,
                        ring_len,
                        &idle_anchor_sig,
                        last_idle_time,
                        Some(bbox),
                        live_frame_dur,
                        min_start,
                    );
                    let dur = (frame_time - onset_time).max(0.08);
                    let score = postprocess::candidate_quality_score(
                        &ocr_res.text,
                        ocr_res.confidence,
                        dur,
                    );
                    active_seg = Some(ManualActiveSeg {
                        start: onset_time,
                        end: frame_time.max(onset_time + 0.04),
                        text: ocr_res.text,
                        confidence: ocr_res.confidence,
                        best_score: score,
                        lines: ocr_res.lines,
                        confirmed_sig: curr_sig,
                        bbox,
                        last_verified_time: frame_time,
                    });
                    last_active_time = frame_time;
                    ring_len = 0;
                } else {
                    retain_idle_ring_overlap(
                        &mut ring,
                        &mut ring_len,
                        &mut idle_anchor_sig,
                        &mut last_idle_time,
                        curr_sig,
                        frame_time,
                    );
                }
            }
        }

        if last_report.elapsed() >= Duration::from_millis(100) {
            let prog = if total_duration > 0.0 || window.t_end.is_some() {
                window.progress(frame_time, total_duration)
            } else if pkt_pos > 0 {
                ((pkt_pos as f64) / total_bytes).clamp(0.0, 0.99)
            } else {
                0.0
            };
            let wall = pipeline_start.elapsed().as_secs_f64().max(0.001);
            let processed = (frame_time - window.t_start).max(0.0);
            let _ = channel.send(OcrEvent::Progress {
                progress: prog,
                current_time: frame_time,
                recognized_count: raw_cues.len() + usize::from(active_seg.is_some()),
                speed_up: processed / wall,
            });
            last_report = Instant::now();
        }
        Ok(true)
    };

    while let Some((pkt_stream_idx, packet)) = demuxer.next_packet() {
        if cancel_flag.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if hit_end.get() {
            break;
        }
        if pkt_stream_idx != target_stream_idx {
            continue;
        }
        let pkt_pos = packet.position();
        match video_dec.send_packet(&packet) {
            Ok(()) | Err(ffmpeg::Error::Other { errno: EAGAIN }) => {}
            Err(_) => continue,
        }
        loop {
            match video_dec.receive_frame(&mut decoded_frame) {
                Ok(()) => {
                    if !step_frame(&decoded_frame, pkt_pos)? {
                        return Ok(None);
                    }
                    if hit_end.get() {
                        break;
                    }
                }
                Err(ffmpeg::Error::Other { errno: EAGAIN }) | Err(ffmpeg::Error::Eof) => break,
                Err(_) => break,
            }
        }
    }

    let _ = video_dec.send_eof();
    while !hit_end.get() && video_dec.receive_frame(&mut decoded_frame).is_ok() {
        if !step_frame(&decoded_frame, -1)? {
            return Ok(None);
        }
    }

    if let Some(mut trailing) = active_seg.take() {
        let end_cap = window.t_end.unwrap_or(f64::INFINITY);
        trailing.end = last_seen_frame_time.min(end_cap).max(trailing.start + 0.08);
        commit_seg(trailing, &mut raw_cues);
    }

    if cancel_flag.load(Ordering::Relaxed) {
        return Ok(None);
    }

    let (srt, count) =
        postprocess::finalize_cues_to_srt(raw_cues, similarity_threshold, 0.16, 0.38, true);
    Ok(Some((srt, count)))
}

/// Top-level entry point for burned-in subtitle extraction:
/// - When `auto_detect_roi` is enabled (default), automatically probes ~26 keyframes across the
///   video to lock onto 1–2 tight single-line `OcrAnchor` bands (zero manual ROI selection required)
///   and runs the DBNet-free batched line recognition pipeline!
/// - Falls back cleanly to manual ROI scanning if `auto_detect_roi` is disabled or 0 anchors were probed.
#[allow(clippy::too_many_arguments)]
pub fn run_hardsub_ocr(
    path: &Path,
    video_stream_index: i32,
    roi: &OcrRoi,
    auto_detect_roi: bool,
    preset_anchors: &[OcrAnchor],
    sample_fps: f64,
    high_contrast: bool,
    language: &str,
    similarity_threshold: f64,
    start_time: Option<f64>,
    end_time: Option<f64>,
    cancel_flag: &Arc<AtomicBool>,
    channel: &Channel<OcrEvent>,
) -> Result<Option<(String, usize)>, String> {
    let total_duration = demux::Demuxer::open(path)
        .map(|d| d.duration().0.max(0.0))
        .map_err(|e| format!("无法打开媒体文件：{e}"))?;
    let (t_start, t_end) = resolve_time_range(total_duration, start_time, end_time)?;
    let window = ScanWindow { t_start, t_end };

    let mut ocr_session = OcrSession::create(language, |msg| {
        let _ = channel.send(OcrEvent::Notice { message: msg });
    })?;

    if auto_detect_roi {
        let anchors = if !preset_anchors.is_empty() {
            preset_anchors.to_vec()
        } else {
            let _ = channel.send(OcrEvent::Notice {
                message: "正在抽帧自动探测字幕行范围…".to_string(),
            });
            probe_subtitle_anchors(
                path,
                video_stream_index,
                start_time,
                end_time,
                &mut ocr_session,
                cancel_flag,
            )?
        };

        if cancel_flag.load(Ordering::Relaxed) {
            return Ok(None);
        }

        if !anchors.is_empty() {
            let _ = channel.send(OcrEvent::AnchorsDetected {
                anchors: anchors.clone(),
            });
            let _ = channel.send(OcrEvent::Notice {
                message: format!(
                    "已自动锁定 {} 条字幕行锚点范围，正在执行免检测高速批量识别…",
                    anchors.len()
                ),
            });
            return run_anchor_fast_pipeline(
                path,
                video_stream_index,
                &anchors,
                window,
                sample_fps,
                high_contrast,
                similarity_threshold,
                &mut ocr_session,
                cancel_flag,
                channel,
            );
        }

        let _ = channel.send(OcrEvent::Notice {
            message: "预抽帧未检出固定字幕行，自动回退至底部选区扫描模式…".to_string(),
        });
    }

    run_manual_roi_pipeline(
        path,
        video_stream_index,
        roi,
        window,
        sample_fps,
        high_contrast,
        similarity_threshold,
        &mut ocr_session,
        cancel_flag,
        channel,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_textured_slot(time: f64, with_short_sub: bool) -> RoiSlot {
        let mut gray = GrayBuffer::default();
        gray.resize_fill(320, 96, 55);
        for y in 10..86 {
            for x in (8..72).chain(248..312) {
                gray.data[y * 320 + x] = if (x / 4 + y / 4) % 2 == 0 { 225 } else { 22 };
            }
        }
        if with_short_sub {
            for y in 36..62 {
                for x in 132..188 {
                    let gx = (x - 132) % 18;
                    if (2..15).contains(&gx) {
                        let outline = y <= 37 || y >= 60 || gx <= 3 || gx >= 13;
                        gray.data[y * 320 + x] = if outline { 12 } else { 245 };
                    }
                }
            }
        }
        RoiSlot {
            time,
            gray,
            sig: RoiSignature::default(),
            has_sig: false,
        }
    }

    #[test]
    fn binary_search_pinpoints_exact_millisecond_onset_and_offset_even_on_textured_background() {
        let mut onset_slots: Vec<RoiSlot> = (0..10)
            .map(|i| make_textured_slot(1.0 + f64::from(i) * 0.040, i >= 6))
            .collect();

        let mut idle_anchor = RoiSignature::default();
        compute_signature(&make_textured_slot(0.960, false).gray, &mut idle_anchor);

        let mut confirmed_sig = RoiSignature::default();
        compute_signature(&make_textured_slot(1.960, true).gray, &mut confirmed_sig);
        let bbox = lines_to_grid_bbox(
            &[OcrLineMetric {
                text: "我知道".to_string(),
                x: 132.0 + 16.0,
                y: 36.0 + 16.0,
                width: 56.0,
                height: 26.0,
                word_count: 1,
            }],
            (352, 128),
            confirmed_sig.grid_w,
            confirmed_sig.grid_h,
        );

        let onset_idx =
            binary_search_idle_onset_slot(&mut onset_slots, 10, &idle_anchor, Some(bbox));
        assert_eq!(onset_idx, 6);
        assert!((onset_slots[onset_idx].time - 1.240).abs() < 1e-6);

        let mut offset_slots: Vec<RoiSlot> = (0..10)
            .map(|i| make_textured_slot(2.0 + f64::from(i) * 0.040, i < 4))
            .collect();
        let offset_idx =
            binary_search_active_change_slot(&mut offset_slots, 10, &confirmed_sig, bbox);
        assert_eq!(offset_idx, 4);
        assert!((offset_slots[offset_idx].time - 2.160).abs() < 1e-6);
    }

    #[test]
    fn onset_delay_compensation_eliminates_sampling_and_fade_lag_without_leaking_to_empty_frame() {
        fn make_moving_bg_fade_slot(time: f64, phase: usize, alpha: f32) -> RoiSlot {
            let mut gray = GrayBuffer::default();
            gray.resize_fill(320, 96, 55);
            // Rapidly moving high-contrast clutter on left & right sides (outside center subtitle bbox)
            for y in 10..86 {
                for x in (8..96).chain(224..312) {
                    let moving = ((x + phase * 7) / 5 + (y + phase * 3) / 5) % 2 == 0;
                    gray.data[y * 320 + x] = if moving { 230 } else { 20 };
                }
            }
            if alpha > 0.01 {
                let a = alpha.clamp(0.0, 1.0);
                for y in 36..62 {
                    for x in 132..188 {
                        let gx = (x - 132) % 18;
                        if (2..15).contains(&gx) {
                            let outline = y <= 37 || y >= 60 || gx <= 3 || gx >= 13;
                            let target = if outline { 12.0 } else { 245.0 };
                            let blended = 55.0 * (1.0 - a) + target * a;
                            gray.data[y * 320 + x] = blended.round() as u8;
                        }
                    }
                }
            }
            RoiSlot {
                time,
                gray,
                sig: RoiSignature::default(),
                has_sig: false,
            }
        }

        let mut full_sig = RoiSignature::default();
        compute_signature(&make_moving_bg_fade_slot(0.0, 0, 1.0).gray, &mut full_sig);
        let bbox = lines_to_grid_bbox(
            &[OcrLineMetric {
                text: "我知道".to_string(),
                x: 132.0 + 16.0,
                y: 36.0 + 16.0,
                width: 56.0,
                height: 26.0,
                word_count: 1,
            }],
            (352, 128),
            full_sig.grid_w,
            full_sig.grid_h,
        );

        let mut idle_anchor = RoiSignature::default();
        compute_signature(&make_moving_bg_fade_slot(0.920, 0, 0.0).gray, &mut idle_anchor);

        // 1. Hard-cut subtitle with 80ms skipped-frame ring interval on a 25fps (40ms) video:
        //    Absent at t=1.160 (slot 2), skipped frame at t=1.200, first buffered at t=1.240 (slot 3).
        let mut hard_slots: Vec<RoiSlot> = (0..6)
            .map(|i| {
                let t = 1.000 + (i as f64) * 0.080;
                let alpha = if i >= 3 { 1.0 } else { 0.0 };
                make_moving_bg_fade_slot(t, i + 1, alpha)
            })
            .collect();
        let hard_len = hard_slots.len();
        let (idx_hard, comp_hard) = locate_compensated_onset(
            &mut hard_slots,
            hard_len,
            &idle_anchor,
            0.920,
            Some(bbox),
            0.040,
            0.0,
        );
        assert_eq!(idx_hard, 3, "moving background must not push onset past slot 3");
        // Compensated start must pull back from raw 1.240s into (1.160s, 1.205s] without leaking <= 1.160s!
        assert!(
            comp_hard > 1.160 && comp_hard <= 1.205,
            "expected unbiased hard-cut start in (1.160, 1.205], got {comp_hard:.4}"
        );

        // 2. Multi-frame fade-in subtitle on 25fps (40ms):
        //    True 0% fade start at 1.080s; 1.120s has faint 10% (sub-threshold),
        //    1.160s reaches 40% (first detected!), 1.200s reaches 78%, 1.240s reaches 100%.
        let alphas = [0.0f32, 0.0, 0.0, 0.10, 0.40, 0.78, 1.0, 1.0];
        let mut fade_slots: Vec<RoiSlot> = alphas
            .iter()
            .enumerate()
            .map(|(i, &a)| make_moving_bg_fade_slot(1.000 + (i as f64) * 0.040, i + 1, a))
            .collect();
        let fade_len = fade_slots.len();
        let (_, comp_fade) = locate_compensated_onset(
            &mut fade_slots,
            fade_len,
            &idle_anchor,
            0.960,
            Some(bbox),
            0.040,
            0.0,
        );
        // Raw threshold hit was >= 1.160s (+80ms late relative to 1.080s fade start);
        // slope back-extrapolation must pull start back near 1.080s..1.125s!
        assert!(
            comp_fade >= 1.060 && comp_fade <= 1.135,
            "expected fade-in ramp compensation near true 1.080s start, got {comp_fade:.4}"
        );
    }

    #[test]
    fn clusters_bilingual_subtitle_anchors_and_rejects_static_corner_watermark() {
        let mut probed = Vec::new();
        for p in 0..12 {
            // Static bottom-right corner TV watermark on 10 of 12 keyframes
            if p < 10 {
                probed.push(ProbedBox {
                    probe_idx: p,
                    x: 0.86,
                    y: 0.54,
                    width: 0.09,
                    height: 0.032,
                });
            }
            // Primary Chinese subtitle band around y=0.84..0.89 (varying sentence widths!)
            if p % 2 == 0 {
                let w = 0.28 + (p as f64) * 0.03;
                probed.push(ProbedBox {
                    probe_idx: p,
                    x: 0.5 - w * 0.5,
                    y: 0.845,
                    width: w,
                    height: 0.046,
                });
                // Secondary English bilingual subtitle band around y=0.905..0.94
                let ew = 0.34 + (p as f64) * 0.025;
                probed.push(ProbedBox {
                    probe_idx: p,
                    x: 0.5 - ew * 0.5,
                    y: 0.908,
                    width: ew,
                    height: 0.032,
                });
            }
        }

        let anchors = cluster_boxes_into_anchors(&probed, 12);
        assert_eq!(anchors.len(), 2, "expected 2 bilingual anchors, got {anchors:?}");
        // Top anchor = Chinese line, bottom anchor = English line, non-overlapping!
        assert!(anchors[0].y < anchors[1].y);
        assert!(anchors[0].y + anchors[0].height <= anchors[1].y + 1e-6);
        assert!(anchors[0].width >= 0.80);
    }

    #[test]
    fn detects_sparse_wrapped_second_line_and_splits_merged_two_line_boxes() {
        let mut probed = Vec::new();
        // 60 probes: primary bottom line on 40 keyframes
        for p in 0..40 {
            probed.push(ProbedBox {
                probe_idx: p,
                x: 0.30,
                y: 0.880,
                width: 0.40,
                height: 0.045,
            });
        }
        // Wrapped upper line seen separately on only 2 keyframes (far below best_hits / 4 = 10)
        for p in [41, 47] {
            probed.push(ProbedBox {
                probe_idx: p,
                x: 0.28,
                y: 0.820,
                width: 0.44,
                height: 0.044,
            });
            probed.push(ProbedBox {
                probe_idx: p,
                x: 0.30,
                y: 0.880,
                width: 0.40,
                height: 0.045,
            });
        }
        // DBNet merged both lines into one tall box on 1 keyframe
        probed.push(ProbedBox {
            probe_idx: 52,
            x: 0.27,
            y: 0.820,
            width: 0.46,
            height: 0.105,
        });

        let anchors = cluster_boxes_into_anchors(&probed, 60);
        assert_eq!(anchors.len(), 2, "expected wrapped 2-line anchors, got {anchors:?}");
        assert!(anchors[0].y < anchors[1].y);
        assert!(anchors[0].hit_count >= 3, "merged box should add a hit to line 1");
        assert!(anchors[0].y + anchors[0].height <= anchors[1].y + 1e-6);
    }

    #[test]
    fn resolves_and_validates_time_range() {
        assert_eq!(resolve_time_range(100.0, None, None).unwrap(), (0.0, None));
        assert_eq!(
            resolve_time_range(100.0, Some(10.0), Some(80.0)).unwrap(),
            (10.0, Some(80.0))
        );
        // End at/after media end collapses to `None` (scan to EOF)
        assert_eq!(
            resolve_time_range(100.0, Some(5.0), Some(120.0)).unwrap(),
            (5.0, None)
        );
        assert!(resolve_time_range(100.0, Some(50.0), Some(50.05)).is_err());

        let w = ScanWindow {
            t_start: 10.0,
            t_end: Some(30.0),
        };
        assert!((w.progress(20.0, 100.0) - 0.5).abs() < 1e-9);
        assert!(w.is_past_end(30.5));
        assert!(!w.is_past_end(29.9));
    }
}
