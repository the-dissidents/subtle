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
    clusters.sort_by_key(|cluster| std::cmp::Reverse(cluster.seen_probes.len()));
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
