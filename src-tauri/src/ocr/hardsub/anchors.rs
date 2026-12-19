use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use log::info;
use tauri::ipc::Channel;

use crate::media::{demux, units, video};
use crate::ocr::{
    OcrAnchor, OcrEvent, OcrRoi,
    engine::OcrSession,
    preprocess::{RoiExtractor, compute_pixel_roi},
    resolve_time_range,
};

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
pub(super) fn probe_count_for_span(span: f64) -> usize {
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
pub(super) fn cluster_boxes_into_anchors(boxes: &[ProbedBox], probed_frames: usize) -> Vec<OcrAnchor> {
    if boxes.is_empty() || probed_frames == 0 {
        return Vec::new();
    }
    let filtered = filter_probe_boxes(boxes, probed_frames);
    let single_line_boxes = split_merged_two_line_boxes(filtered);
    let mut bands = cluster_vertical_bands(single_line_boxes);
    if bands.is_empty() {
        return Vec::new();
    }
    bands.sort_by_key(|band| std::cmp::Reverse(band.probe_hits.len()));
    let chosen = select_anchor_bands(&bands, probed_frames)
        .into_iter()
        .map(|idx| build_anchor_candidate(&bands[idx]))
        .collect();
    finalize_anchors(chosen)
}

fn filter_probe_boxes(boxes: &[ProbedBox], probed_frames: usize) -> Vec<ProbedBox> {
    let mut filtered = Vec::with_capacity(boxes.len());
    for (i, box_) in boxes.iter().enumerate() {
        if box_.height < 0.016 || box_.height > 0.30 || box_.width < 0.025 || box_.width < box_.height * 0.5 {
            continue;
        }
        let center_x = box_.x + box_.width * 0.5;
        let is_off_center_short = (center_x - 0.5).abs() > 0.22 && box_.width < 0.24;
        if is_off_center_short && probed_frames >= 6 {
            let mut same_spot_hits = 0usize;
            for (j, other) in boxes.iter().enumerate() {
                if i != j
                    && other.probe_idx != box_.probe_idx
                    && (other.x - box_.x).abs() < 0.012
                    && (other.y - box_.y).abs() < 0.010
                    && (other.width - box_.width).abs() < 0.015
                {
                    same_spot_hits += 1;
                }
            }
            if (same_spot_hits + 1) * 100 >= probed_frames * 45 {
                continue;
            }
        }
        filtered.push(*box_);
    }
    filtered
}

fn split_merged_two_line_boxes(filtered: Vec<ProbedBox>) -> Vec<ProbedBox> {
    let mut heights: Vec<f64> = filtered
        .iter()
        .map(|box_| box_.height)
        .filter(|&height| height <= 0.145)
        .collect();
    if heights.is_empty() {
        return Vec::new();
    }
    heights.sort_by(f64::total_cmp);
    let base_height = heights[(heights.len() - 1) * 2 / 5].max(1e-4);

    let mut line_boxes = Vec::with_capacity(filtered.len() + 8);
    for box_ in filtered {
        let ratio = box_.height / base_height;
        if (1.70..=2.75).contains(&ratio) {
            let half = box_.height * 0.5;
            line_boxes.push(ProbedBox { height: half, ..box_ });
            line_boxes.push(ProbedBox {
                y: box_.y + half,
                height: half,
                ..box_
            });
        } else if ratio < 1.70 && box_.height <= 0.145 {
            line_boxes.push(box_);
        }
    }
    line_boxes
}

struct BandCluster {
    center_y_sum: f64,
    heights: Vec<f64>,
    min_x: f64,
    max_x: f64,
    probe_hits: Vec<usize>,
}

impl BandCluster {
    fn center_y(&self) -> f64 {
        self.center_y_sum / (self.heights.len() as f64)
    }

    fn median_height(&self) -> f64 {
        let mut heights = self.heights.clone();
        heights.sort_by(f64::total_cmp);
        heights[heights.len() / 2]
    }

    fn center_x(&self) -> f64 {
        0.5 * (self.min_x + self.max_x)
    }
}

fn cluster_vertical_bands(line_boxes: Vec<ProbedBox>) -> Vec<BandCluster> {
    let mut bands: Vec<BandCluster> = Vec::new();
    for box_ in line_boxes {
        let center_y = box_.y + box_.height * 0.5;
        let mut best_band: Option<usize> = None;
        let mut best_dist = f64::INFINITY;
        for (idx, band) in bands.iter().enumerate() {
            let avg_center_y = band.center_y();
            let avg_height = band.heights.iter().sum::<f64>() / (band.heights.len() as f64);
            let height_ratio = box_.height.max(avg_height) / box_.height.min(avg_height).max(1e-4);
            let dy = (center_y - avg_center_y).abs();
            if dy <= 0.55 * box_.height.min(avg_height) && height_ratio <= 1.70 && dy < best_dist {
                best_dist = dy;
                best_band = Some(idx);
            }
        }
        if let Some(idx) = best_band {
            let band = &mut bands[idx];
            band.center_y_sum += center_y;
            band.heights.push(box_.height);
            band.min_x = band.min_x.min(box_.x);
            band.max_x = band.max_x.max(box_.x + box_.width);
            if !band.probe_hits.contains(&box_.probe_idx) {
                band.probe_hits.push(box_.probe_idx);
            }
        } else {
            bands.push(BandCluster {
                center_y_sum: center_y,
                heights: vec![box_.height],
                min_x: box_.x,
                max_x: box_.x + box_.width,
                probe_hits: vec![box_.probe_idx],
            });
        }
    }
    bands
}

fn select_anchor_bands(bands: &[BandCluster], probed_frames: usize) -> Vec<usize> {
    let best_hits = bands[0].probe_hits.len();
    let generic_min_hits = if probed_frames <= 4 {
        1
    } else {
        (best_hits / 4).max(2)
    };
    let companion_min_hits = if probed_frames <= 4 { 1 } else { 2 };
    let primary_center_y = bands[0].center_y();
    let primary_height = bands[0].median_height().max(1e-4);

    let companion = bands
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, band)| {
            let dist = (band.center_y() - primary_center_y).abs();
            let height_ratio = band.median_height() / primary_height;
            band.probe_hits.len() >= companion_min_hits
                && (0.75 * primary_height..=2.35 * primary_height).contains(&dist)
                && (0.55..=1.50).contains(&height_ratio)
                && (band.center_x() - 0.5).abs() <= 0.22
        })
        .max_by_key(|(_, band)| band.probe_hits.len())
        .map(|(idx, _)| idx);

    let secondary = companion.or_else(|| {
        bands
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, band)| band.probe_hits.len() >= generic_min_hits)
            .map(|(idx, _)| idx)
    });

    let mut chosen = vec![0usize];
    if let Some(idx) = secondary {
        chosen.push(idx);
    }
    chosen
}

struct AnchorCandidate {
    center_y: f64,
    height: f64,
    raw_height: f64,
    x0: f64,
    x1: f64,
    hits: usize,
}

fn build_anchor_candidate(band: &BandCluster) -> AnchorCandidate {
    let mut heights = band.heights.clone();
    heights.sort_by(f64::total_cmp);
    let raw_height = heights[((heights.len() - 1) * 3) / 4];
    let height = (raw_height * 1.48).clamp(0.038, 0.135);
    let x0 = band.min_x.min(0.08).clamp(0.02, 0.45);
    let x1 = band.max_x.max(0.92).clamp(0.55, 0.98);
    AnchorCandidate {
        center_y: band.center_y(),
        height,
        raw_height,
        x0,
        x1,
        hits: band.probe_hits.len(),
    }
}

fn finalize_anchors(mut candidates: Vec<AnchorCandidate>) -> Vec<OcrAnchor> {
    candidates.sort_by(|a, b| a.center_y.total_cmp(&b.center_y));
    if candidates.len() == 2 {
        let bottom_of_top = candidates[0].center_y + candidates[0].height * 0.5;
        let top_of_bottom = candidates[1].center_y - candidates[1].height * 0.5;
        if bottom_of_top > top_of_bottom {
            let raw_bottom_of_top = candidates[0].center_y + candidates[0].raw_height * 0.5;
            let raw_top_of_bottom = candidates[1].center_y - candidates[1].raw_height * 0.5;
            let seam = 0.5 * (raw_bottom_of_top + raw_top_of_bottom);
            let top_y0 = (candidates[0].center_y - candidates[0].height * 0.5)
                .clamp(0.0, seam - 0.02);
            let bottom_y1 = (candidates[1].center_y + candidates[1].height * 0.5)
                .clamp(seam + 0.02, 1.0);
            candidates[0].center_y = 0.5 * (top_y0 + seam);
            candidates[0].height = (seam - top_y0).max(0.03);
            candidates[1].center_y = 0.5 * (seam + bottom_y1);
            candidates[1].height = (bottom_y1 - seam).max(0.03);
        }
    }
    candidates
        .into_iter()
        .map(|candidate| {
            let y0 = (candidate.center_y - candidate.height * 0.5)
                .clamp(0.0, (1.0 - candidate.height).max(0.0));
            let clamped_height = candidate.height.min(1.0 - y0).max(0.03);
            OcrAnchor {
                x: candidate.x0,
                y: y0,
                width: (candidate.x1 - candidate.x0).clamp(0.10, 1.0 - candidate.x0),
                height: clamped_height,
                hit_count: candidate.hits,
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
    progress_channel: Option<&Channel<OcrEvent>>,
) -> Result<Vec<OcrAnchor>, String> {
    let mut demuxer = demux::Demuxer::open(path).map_err(|e| format!("无法打开媒体文件：{e}"))?;
    let index_opt = (video_stream_index >= 0).then_some(video_stream_index as usize);
    let mut decoder = video::Decoder::create(&demuxer, index_opt, false)
        .map_err(|e| format!("初始化探测视频解码器失败：{e}"))?;

    let (fw, fh) = decoder.original_size();
    if fw == 0 || fh == 0 {
        return Err("视频帧尺寸无效 (0x0)".to_string());
    }
    let probe_started = Instant::now();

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
    info!(
        "hardsub: anchor probe start path={} video_stream={} frame={}x{} range={:.2}..{:.2} probes={} search_roi={:?}",
        path.display(),
        video_stream_index,
        fw,
        fh,
        t_start,
        t_end,
        num_probes,
        px_search
    );

    let mut extractor = RoiExtractor::new();
    let mut probe_rgb = image::RgbImage::new(1, 1);
    let mut all_boxes: Vec<ProbedBox> = Vec::new();
    let mut actual_frames = 0usize;
    let mut last_grab_time = f64::NEG_INFINITY;
    let mut last_decoded_time = f64::NEG_INFINITY;

    // Sequential probes within the same GOP share a decode pass when the next target is close,
    // while far-apart probes seek again to avoid decoding the whole movie.
    const MAX_FORWARD_JUMP_SEC: f64 = 4.0;
    // Safety bound for a single probe when timestamps are malformed or the target is unreachable.
    const MAX_PROBE_PACKETS: usize = 1800;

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

        let can_continue = last_decoded_time.is_finite()
            && target_t >= last_decoded_time - 0.05
            && target_t - last_decoded_time <= MAX_FORWARD_JUMP_SEC;
        if duration > 0.5 && !can_continue {
            let _ = demuxer.seek_stream(units::Seconds(target_t), &stream_info);
            decoder.flush();
            last_decoded_time = f64::NEG_INFINITY;
        }

        // Decode forward from the preceding keyframe (or the previous probe) towards `target_t`.
        let mut grabbed: Option<crate::media::frame::Video> = None;
        let mut pkts_tried = 0usize;
        let mut reached = false;
        while !reached {
            while let Ok(Some(vf)) = decoder.try_receive() {
                last_decoded_time = vf.meta.time.0;
                reached = vf.meta.time.0 + 0.05 >= target_t;
                grabbed = Some(vf);
                if reached {
                    break;
                }
            }
            if reached {
                break;
            }
            let Some((s_idx, pkt)) = demuxer.next_packet() else {
                break;
            };
            if s_idx != target_idx {
                continue;
            }
            pkts_tried += 1;
            if pkts_tried > MAX_PROBE_PACKETS {
                break;
            }
            let _ = decoder.feed(&pkt);
        }

        let current_t = grabbed.as_ref().map_or(target_t, |f| f.meta.time.0);
        if let Some(vf) = grabbed {
            let grab_t = vf.meta.time.0;
            if (grab_t - last_grab_time).abs() >= 0.04 {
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
        }

        if let Some(channel) = progress_channel {
            let elapsed = probe_started.elapsed().as_secs_f64().max(0.001);
            let processed = (current_t - t_start).max(0.0);
            let _ = channel.send(OcrEvent::Progress {
                progress: ((p_idx + 1) as f64 / num_probes as f64).clamp(0.0, 0.99),
                current_time: current_t,
                recognized_count: actual_frames,
                speed_up: processed / elapsed,
            });
        }
    }

    let anchors = cluster_boxes_into_anchors(&all_boxes, actual_frames);
    if let Some(channel) = progress_channel {
        let elapsed = probe_started.elapsed().as_secs_f64().max(0.001);
        let _ = channel.send(OcrEvent::Progress {
            progress: 1.0,
            current_time: t_end,
            recognized_count: actual_frames,
            speed_up: (t_end - t_start).max(0.0) / elapsed,
        });
    }
    info!(
        "hardsub: anchor probe finished frames={}/{} boxes={} anchors={} elapsed={:.2}s",
        actual_frames,
        num_probes,
        all_boxes.len(),
        anchors.len(),
        probe_started.elapsed().as_secs_f64()
    );
    Ok(anchors)
}
