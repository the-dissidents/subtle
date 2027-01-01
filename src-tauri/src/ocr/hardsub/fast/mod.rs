use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use log::info;
use tauri::ipc::Channel;

use crate::media::{demux, frame, units, video};
use crate::ocr::{
    OcrAnchor, OcrCue, OcrEvent, OcrRoi, OcrTaskState,
    engine::OcrSession,
    preprocess::{
        GrayBuffer, RoiExtractor, RoiSignature, compute_pixel_roi, detect_subtitle_line,
    },
};

use super::{MIN_RING_SLOT_INTERVAL_SEC, RING_CAP, RoiSlot, ScanWindow};
mod roi_ocr;
mod state;
use roi_ocr::CachedOcrOutput;
use state::{AnchorTracker, CandidateSegment, TickContext, process_anchor_tick};

/// Approximate memory budget for decoded frames queued ahead of the tracking/OCR consumer.
/// Larger buffers let the decode thread hide decode work during OCR bursts while keeping memory
/// bounded on high-resolution videos.
const DECODE_BUFFER_BUDGET_BYTES: usize = 96 * 1024 * 1024;
const DECODE_QUEUE_MIN: usize = 2;
const DECODE_QUEUE_MAX: usize = 32;

/// Hardware decoding defaults to enabled on Windows (`D3D11VA`) and disabled elsewhere
/// (`VideoToolbox` frame mapping is slower than software for the serial OCR path).
/// `SUBTLE_OCR_HWACCEL=0` disables it; any other non-empty value enables it.
fn ocr_hwaccel_enabled_from_value(value: Option<&str>) -> bool {
    match value {
        Some(value) => value != "0",
        None => cfg!(windows),
    }
}

fn ocr_hwaccel_enabled() -> bool {
    ocr_hwaccel_enabled_from_value(std::env::var("SUBTLE_OCR_HWACCEL").ok().as_deref())
}

fn decode_queue_depth(frame_w: u32, frame_h: u32) -> usize {
    let bytes_per_frame = (frame_w as usize)
        .saturating_mul(frame_h as usize)
        .saturating_mul(3)
        / 2;
    let bytes_per_frame = bytes_per_frame.max(1);
    (DECODE_BUFFER_BUDGET_BYTES / bytes_per_frame).clamp(DECODE_QUEUE_MIN, DECODE_QUEUE_MAX)
}

struct DecodeInit {
    target_stream_idx: usize,
    frame_w: u32,
    frame_h: u32,
    nominal_frame_dur: f64,
    total_duration: f64,
    total_bytes: f64,
}

struct DecodeFrame {
    pkt_pos: isize,
    frame: frame::Video,
}

type DecodeSetup = Result<(DecodeInit, mpsc::Receiver<DecodeFrame>), String>;

/// Minimal anchor-locked pipeline:
/// Keeps the existing frame-interest tracking and timing logic (coarse sampling, signature
/// change detection, ring-buffer onset/offset search), but replaces the specialized line-crop
/// pipeline with one simple operation: on each new/continuing segment trigger, run full
/// DBNet detection + CTC recognition on the anchor ROI crop of that frame.
///
/// Decoding runs on a producer thread ahead of the tracking/OCR consumer so video decode overlaps
/// with model inference.
#[allow(clippy::too_many_lines)]
#[allow(clippy::too_many_arguments)]
pub(super) fn run_anchor_fast_pipeline(
    path: &Path,
    video_stream_index: i32,
    anchors: &[OcrAnchor],
    window: ScanWindow,
    sample_fps: f64,
    confidence_threshold: f32,
    ocr_session: &mut OcrSession,
    task_state: &Arc<OcrTaskState>,
    channel: &Channel<OcrEvent>,
) -> Result<Option<Vec<OcrCue>>, String> {
    let (setup_tx, setup_rx) = mpsc::channel::<DecodeSetup>();
    let decode_task_state = Arc::clone(task_state);
    let decode_path = path.to_path_buf();
    let decode_handle = std::thread::Builder::new()
        .name("subtle-ocr-decode".to_string())
        .spawn(move || {
            let opened = (|| {
                let demuxer = demux::Demuxer::open(&decode_path)
                    .map_err(|e| format!("无法打开媒体文件：{e}"))?;
                let index_opt = (video_stream_index >= 0).then_some(video_stream_index as usize);
                let software_thread_count = (num_cpus::get() * 3 / 4).clamp(2, 8);
                let video_dec = video::Decoder::create_with_options(
                    &demuxer,
                    index_opt,
                    video::DecoderOptions {
                        accel: ocr_hwaccel_enabled(),
                        software_thread_count: Some(software_thread_count),
                        map_hardware_frames: true,
                    },
                )
                .map_err(|e| format!("打开视频解码器失败：{e}"))?;
                Ok::<_, String>((demuxer, video_dec))
            })();
            let (mut demuxer, mut video_dec) = match opened {
                Ok(opened) => opened,
                Err(err) => {
                    let _ = setup_tx.send(Err(err));
                    return;
                }
            };
            let (frame_w, frame_h) = video_dec.original_size();
            if frame_w == 0 || frame_h == 0 {
                let _ = setup_tx.send(Err("视频帧尺寸无效 (0x0)".to_string()));
                return;
            }
            let nominal_frame_dur = video_dec.nominal_frame_duration();
            let stream_info = *video_dec.stream_info();
            let target_stream_idx = stream_info.index();
            info!(
                "hardsub: opened video decoder stream={} size={}x{} hwaccel={} fps={:.3}",
                target_stream_idx,
                frame_w,
                frame_h,
                video_dec.hardware_accelerated(),
                1.0 / nominal_frame_dur.max(0.001)
            );

            let total_duration = demuxer.duration().0.max(0.0);
            let total_bytes = (demuxer.byte_size() as f64).max(1.0);

            // Jump straight to the user-selected start point (skipping OP / earlier content).
            if window.t_start > 0.5 {
                let _ = demuxer.seek_stream(units::Seconds(window.t_start), &stream_info);
                video_dec.flush();
            }

            let init = DecodeInit {
                target_stream_idx,
                frame_w,
                frame_h,
                nominal_frame_dur,
                total_duration,
                total_bytes,
            };
            let queue_depth = decode_queue_depth(frame_w, frame_h);
            let (item_tx, item_rx) = mpsc::sync_channel::<DecodeFrame>(queue_depth);
            if setup_tx.send(Ok((init, item_rx))).is_err() {
                return;
            }

            let send_decoded = |vf: frame::Video, pkt_pos: isize| -> bool {
                if decode_task_state.is_cancelled() {
                    return false;
                }
                let frame_time = vf.meta.time.0;
                if !frame_time.is_finite() || frame_time < -0.5 {
                    return true;
                }
                let frame_time = frame_time.max(0.0);
                if frame_time + 0.02 < window.t_start {
                    return true;
                }
                if window.is_past_end(frame_time) {
                    return false;
                }
                item_tx
                    .send(DecodeFrame {
                        pkt_pos,
                        frame: vf,
                    })
                    .is_ok()
            };

            let mut stopped = false;
            'scan: while let Some((pkt_stream_idx, packet)) = demuxer.next_packet() {
                if decode_task_state.is_cancelled() {
                    stopped = true;
                    break;
                }
                if pkt_stream_idx != target_stream_idx {
                    continue;
                }
                let pkt_pos = packet.position();
                if video_dec.feed(&packet).is_err() {
                    continue;
                }
                while let Ok(Some(vf)) = video_dec.try_receive() {
                    if !send_decoded(vf, pkt_pos) {
                        stopped = true;
                        break 'scan;
                    }
                }
            }

            if !stopped {
                video_dec.send_eof();
                while let Ok(Some(vf)) = video_dec.try_receive() {
                    if !send_decoded(vf, -1) {
                        break;
                    }
                }
            }
        })
        .map_err(|e| format!("启动解码线程失败：{e}"))?;

    let (init, item_rx) = match setup_rx.recv() {
        Ok(Ok(setup)) => setup,
        Ok(Err(err)) => {
            let _ = decode_handle.join();
            return Err(err);
        }
        Err(_) => {
            let _ = decode_handle.join();
            return Err("解码线程意外退出".to_string());
        }
    };
    let DecodeInit {
        target_stream_idx,
        frame_w,
        frame_h,
        nominal_frame_dur,
        total_duration,
        total_bytes,
    } = init;

    let consumer = (move || -> Result<Option<Vec<OcrCue>>, String> {
        let coarse_interval = 1.0 / sample_fps.clamp(1.0, 8.0);
        let ring_slot_interval = MIN_RING_SLOT_INTERVAL_SEC.min(coarse_interval * 0.5);
        info!(
            "hardsub: fast pipeline start stream={} frame={}x{} anchors={} sample_fps={:.2} coarse_interval={:.3}s ring_interval={:.3}s confidence={:.2} range={:.2}..{}",
            target_stream_idx,
            frame_w,
            frame_h,
            anchors.len(),
            sample_fps,
            coarse_interval,
            ring_slot_interval,
            confidence_threshold,
            window.t_start,
            window.t_end.map_or_else(|| "end".to_string(), |end| format!("{end:.2}"))
        );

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
                    prev_seg_end: window.t_start,
                    has_anchor: false,
                    active: None,
                    last_idle_fail_time: f64::NEG_INFINITY,
                    last_idle_fail_energy: 0.0,
                    idle_fail_streak: 0,
                }
            })
            .collect();

        let mut roi_extractor = RoiExtractor::new();
        let mut segments: Vec<CandidateSegment> = Vec::new();
        let mut recognized_valid_slices = 0usize;
        let mut ocr_rgb_buf = image::RgbImage::new(1, 1);
        let mut impression_rgb_buf = image::RgbImage::new(1, 1);

        let mut last_buffered_time = f64::NEG_INFINITY;
        let mut last_coarse_time = f64::NEG_INFINITY;
        let mut last_seen_frame_time = 0.0f64;
        let mut has_seen_frame = false;
        let mut live_frame_dur = nominal_frame_dur;

        let pipeline_start = Instant::now();
        let mut last_report = Instant::now();
        let mut last_detection_report: Option<Instant> = None;
        let mut ocr_cache: Option<CachedOcrOutput> = None;
        let hit_end = std::cell::Cell::new(false);

        let mut step_frame = |frame: &frame::Video, frame_time: f64, pkt_pos: isize| -> Result<bool, String> {
            if !task_state.wait_if_paused() {
                return Ok(false);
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

            last_buffered_time = frame_time;

            for tr in &mut trackers {
                if tr.ring_len == RING_CAP {
                    // Keep the newest half so long idle stretches cannot stretch the ring window
                    // across seconds of stale background motion.
                    let keep = RING_CAP / 2;
                    for dst in 0..keep {
                        tr.ring.swap(dst, RING_CAP - keep + dst);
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
                let line_bbox = detect_subtitle_line(&curr_sig);
                let mut ctx = TickContext {
                    frame_time,
                    frame,
                    frame_size: (frame_w, frame_h),
                    anchors,
                    anchor_idx: a_idx,
                    window,
                    coarse_interval,
                    live_frame_dur,
                    confidence_threshold,
                    ocr_session,
                    roi_extractor: &mut roi_extractor,
                    ocr_rgb_buf: &mut ocr_rgb_buf,
                    impression_rgb_buf: &mut impression_rgb_buf,
                    task_state: task_state.as_ref(),
                    ocr_cache: &mut ocr_cache,
                    channel,
                    last_detection_report: &mut last_detection_report,
                    recognized_valid_slices: &mut recognized_valid_slices,
                };
                process_anchor_tick(a_idx, tr, &mut segments, curr_sig, line_bbox, &mut ctx)?;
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

        loop {
            let Ok(decoded) = item_rx.recv() else {
                break;
            };
            let frame_time = decoded.frame.meta.time.0;
            if !step_frame(&decoded.frame, frame_time, decoded.pkt_pos)? {
                break;
            }
            if hit_end.get() {
                break;
            }
        }

        let end_cap = window.t_end.unwrap_or(f64::INFINITY);
        for tr in &mut trackers {
            if let Some(trailing) = tr.active.take() {
                segments[trailing.seg_id].end =
                    last_seen_frame_time.min(end_cap).max(trailing.start + 0.08);
            }
        }

        let total_segments = segments.len();
        let mut cues: Vec<OcrCue> = Vec::new();
        for seg in segments {
            if let Some(recognized) = seg.text
                && !recognized.rects.is_empty()
            {
                cues.push(OcrCue {
                    start: seg.start,
                    end: seg.end,
                    track: seg.anchor_idx,
                    rects: recognized.rects,
                });
            }
        }
        info!(
            "hardsub: fast pipeline summary segments={} valid_slices={} cues={} elapsed={:.2}s",
            total_segments,
            recognized_valid_slices,
            cues.len(),
            pipeline_start.elapsed().as_secs_f64()
        );
        Ok(Some(cues))
    })();

    let join_result = decode_handle.join();
    if consumer.is_ok() && join_result.is_err() {
        return Err("解码线程异常退出".to_string());
    }
    consumer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hwaccel_env_override_and_platform_default() {
        assert!(!ocr_hwaccel_enabled_from_value(Some("0")));
        assert!(ocr_hwaccel_enabled_from_value(Some("1")));
        assert!(ocr_hwaccel_enabled_from_value(Some("auto")));
        assert_eq!(ocr_hwaccel_enabled_from_value(None), cfg!(windows));
    }

    #[test]
    fn decode_queue_depth_scales_with_resolution_and_bounds_memory() {
        assert_eq!(decode_queue_depth(1920, 1080), DECODE_QUEUE_MAX);
        let uhd_depth = decode_queue_depth(3840, 2160);
        assert!((DECODE_QUEUE_MIN..DECODE_QUEUE_MAX).contains(&uhd_depth));
        assert!(uhd_depth * (3840usize * 2160 * 3 / 2) <= DECODE_BUFFER_BUDGET_BYTES);
        assert_eq!(decode_queue_depth(1, 1), DECODE_QUEUE_MAX);
        assert_eq!(decode_queue_depth(u32::MAX, u32::MAX), DECODE_QUEUE_MIN);
    }
}
