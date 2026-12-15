use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use ffmpeg::error::EAGAIN;
use log::{debug, info};
use tauri::ipc::Channel;

use crate::media::{accel, demux, units};
use crate::ocr::{
    OcrEvent, OcrRoi,
    engine::{OcrLineMetric, OcrSession},
    postprocess::{self, RawOcrCue},
    preprocess::{
        GrayBuffer, GridBBox, RoiExtractor, RoiSignature, check_active_subtitle_presence,
        compute_pixel_roi, count_emerged_glyph_cells, diff_signatures, lines_to_grid_bbox,
        prepare_hardsub_for_ocr,
    },
};

use super::tracking::{
    locate_compensated_offset, locate_compensated_onset, open_capped_video_decoder,
    retain_idle_ring_overlap,
};
use super::{
    IDLE_MAD_THRESH, IDLE_XOR_THRESH, MAX_UNVERIFIED_SPAN_SEC, MIN_HARDSUB_CONF,
    MIN_RING_SLOT_INTERVAL_SEC, MIN_STROKE_DENSITY, RING_CAP, RoiSlot, ScanWindow,
};

/// Fallback manual arbitrary-ROI pipeline (used only when user explicitly unchecks `autoDetectRoi`).
#[allow(clippy::too_many_lines)]
#[allow(clippy::too_many_arguments)]
pub(super) fn run_manual_roi_pipeline(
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
    let mut demuxer = demux::Demuxer::open(path).map_err(|e| format!("无法打开媒体文件：{e}"))?;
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
    info!(
        "hardsub: manual ROI pipeline start stream={} frame={}x{} roi={}x{} at ({},{}) sample_fps={:.2} coarse_interval={:.3}s high_contrast={} similarity={:.2} range={:.2}..{}",
        target_stream_idx,
        frame_w,
        frame_h,
        px_roi.2,
        px_roi.3,
        px_roi.0,
        px_roi.1,
        sample_fps,
        coarse_interval,
        high_contrast,
        similarity_threshold,
        window.t_start,
        window.t_end.map_or_else(|| "end".to_string(), |end| format!("{end:.2}"))
    );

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
        debug!(
            "hardsub: manual cue committed time={:.2}..{:.2}s confidence={:.2}",
            seg.start,
            seg.end.max(seg.start + 0.04),
            seg.confidence
        );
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
                roi_extractor.extract_rgb_for_ocr(
                    frame,
                    px_roi,
                    high_contrast,
                    &mut ocr_rgb_buf,
                )?;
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
                roi_extractor.extract_rgb_for_ocr(
                    frame,
                    px_roi,
                    high_contrast,
                    &mut ocr_rgb_buf,
                )?;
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
        while video_dec.receive_frame(&mut decoded_frame).is_ok() {
            if !step_frame(&decoded_frame, pkt_pos)? {
                return Ok(None);
            }
            if hit_end.get() {
                break;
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

    let raw_cue_count = raw_cues.len();
    let (srt, count) =
        postprocess::finalize_cues_to_srt(raw_cues, similarity_threshold, 0.16, 0.38, true);
    info!(
        "hardsub: manual ROI pipeline summary raw_cues={} final_cues={} elapsed={:.2}s",
        raw_cue_count,
        count,
        pipeline_start.elapsed().as_secs_f64()
    );
    Ok(Some((srt, count)))
}
