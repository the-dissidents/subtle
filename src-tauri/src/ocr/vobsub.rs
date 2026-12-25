use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ffmpeg::codec::{self, subtitle};
use ffmpeg::error::EAGAIN;
use log::{info, warn};
use tauri::ipc::Channel;

use crate::media::{demux, units};

use super::{
    OcrCue, OcrDebugRecognizedLine, OcrDebugRecognizerCrops, OcrEvent, OcrRect, OcrTaskState,
    engine::OcrSession,
    preprocess::{
        GrayBuffer, RawBitmapRect, debug_crop_from_gray, debug_rgba_from_rgb,
        prepare_bitmap_rects,
    },
    resolve_time_range,
};

fn is_bitmap_subtitle_codec(id: codec::Id) -> bool {
    matches!(
        id,
        codec::Id::DVD_SUBTITLE
            | codec::Id::HDMV_PGS_SUBTITLE
            | codec::Id::DVB_SUBTITLE
            | codec::Id::XSUB
            | codec::Id::DVB_TELETEXT
    )
}

/// Extracts bitmap frames + exact timestamps directly from an embedded VobSub / bitmap
/// subtitle stream without decoding any video or audio packets, preprocesses each bitmap
/// (palette outline/fill separation, auto-crop, 2x upscale, white padding) and runs self-contained
/// ONNX OCR, returning raw timed cues with text and confidence for the frontend to post-process.
#[allow(clippy::too_many_arguments)]
pub fn run_vobsub_ocr(
    path: &Path,
    subtitle_stream_index: usize,
    language: &str,
    confidence_threshold: f32,
    start_time: Option<f64>,
    end_time: Option<f64>,
    task_state: &Arc<OcrTaskState>,
    channel: &Channel<OcrEvent>,
) -> Result<Option<Vec<OcrCue>>, String> {
    let mut demuxer = demux::Demuxer::open(path).map_err(|e| format!("无法打开媒体文件：{e}"))?;

    let (stream_info, stream) = demuxer
        .get_stream_from_index(subtitle_stream_index)
        .map_err(|e| format!("无效的字幕轨道索引 [{subtitle_stream_index}]：{e}"))?;

    if stream.parameters().medium() != demux::StreamKind::Subtitle {
        return Err(format!("轨道 [{subtitle_stream_index}] 不是字幕流"));
    }

    let codec_id = stream.parameters().id();
    if !is_bitmap_subtitle_codec(codec_id) {
        return Err(format!(
            "轨道 [{subtitle_stream_index}] ({}) 不是 VobSub/位图图形字幕，请使用“提取内嵌软字幕”功能",
            codec_id.name()
        ));
    }

    let total_duration = demuxer.duration().0.max(0.0);
    let (t_start, t_end_opt) = resolve_time_range(total_duration, start_time, end_time)?;
    let effective_end = t_end_opt.unwrap_or(total_duration);
    info!(
        "vobsub: starting OCR path={} stream={} codec={} range={:.2}..{:.2} lang={} confidence={:.2}",
        path.display(),
        subtitle_stream_index,
        codec_id.name(),
        t_start,
        effective_end,
        language,
        confidence_threshold
    );
    let effective_span = (effective_end - t_start).max(0.1);
    let total_bytes = (demuxer.byte_size() as f64).max(1.0);
    let timebase = stream_info.timebase();
    let stream_info_copy = stream_info;

    let codec_ctx = codec::Context::from_parameters(stream.parameters())
        .map_err(|e| format!("初始化位图字幕解码上下文失败：{e}"))?;
    let mut sub_dec_builder = codec_ctx.decoder();
    sub_dec_builder.set_packet_time_base(timebase);
    let mut sub_decoder = sub_dec_builder
        .subtitle()
        .map_err(|e| format!("打开位图字幕解码器 ({}) 失败：{e}", codec_id.name()))?;

    if t_start > 1.0 {
        let _ = demuxer.seek_stream(units::Seconds((t_start - 0.5).max(0.0)), &stream_info_copy);
        sub_decoder.flush();
    }

    let mut ocr_session = OcrSession::create(language, |msg| {
        let _ = channel.send(OcrEvent::Notice { message: msg });
    })?;

    let mut prepared_buf = GrayBuffer::with_capacity(512 * 160);
    let mut cues: Vec<OcrCue> = Vec::new();
    let mut open_ended_cue_idx: Option<usize> = None;
    let task_start = Instant::now();
    let mut last_report = Instant::now();

    while let Some((pkt_stream_idx, packet)) = demuxer.next_packet() {
        if !task_state.wait_if_paused() {
            break;
        }

        if last_report.elapsed() >= Duration::from_millis(90) {
            let pkt_pos = packet.position();
            let byte_prog = if pkt_pos > 0 {
                ((pkt_pos as f64) / total_bytes).clamp(0.0, 0.99)
            } else {
                0.0
            };
            let current_t = cues.last().map_or(t_start, |c| c.end);
            let processed = (current_t - t_start).max(0.0);
            let prog = if effective_end > t_start && current_t > t_start {
                (processed / effective_span).clamp(0.0, 0.99)
            } else {
                byte_prog
            };
            let wall = task_start.elapsed().as_secs_f64().max(0.001);
            let speed_up = if processed > 0.0 {
                processed / wall
            } else {
                0.0
            };
            let _ = channel.send(OcrEvent::Progress {
                progress: prog,
                current_time: current_t,
                recognized_count: cues.len(),
                speed_up,
            });
            last_report = Instant::now();
        }

        if pkt_stream_idx != subtitle_stream_index {
            continue;
        }

        let mut decoded = subtitle::Subtitle::new();
        let got = match sub_decoder.decode(&packet, &mut decoded) {
            Ok(g) => g,
            Err(ffmpeg::Error::Other { errno: EAGAIN }) => false,
            Err(ffmpeg::Error::InvalidData) => {
                warn!("vobsub::run_vobsub_ocr: invalid subtitle packet, flushing decoder");
                sub_decoder.flush();
                false
            }
            Err(e) => {
                warn!("vobsub::run_vobsub_ocr: decode warning: {e}");
                false
            }
        };

        if !got {
            continue;
        }

        let (pts, base) = decoded
            .pts()
            .filter(|&p| p > 0 || packet.pts().unwrap_or(0) <= 0)
            .map(|p| (p, units::DEFAULT_TIMEBASE))
            .or_else(|| packet.pts().map(|p| (p, timebase)))
            .or_else(|| packet.dts().map(|d| (d, timebase)))
            .unwrap_or((0, units::DEFAULT_TIMEBASE));

        let pts_sec = units::Timestamp(pts).to_seconds(base).0.max(0.0);
        let pkt_dur_sec = if packet.duration() > 0 {
            units::Timestamp(packet.duration())
                .to_seconds(timebase)
                .0
                .max(0.0)
        } else {
            0.0
        };

        let start_sec = pts_sec + f64::from(decoded.start()) / 1000.0;
        let has_explicit_end = decoded.end() > decoded.start() && decoded.end() < u32::MAX / 2;
        let mut end_sec = if has_explicit_end {
            pts_sec + f64::from(decoded.end()) / 1000.0
        } else if pkt_dur_sec > 0.0 {
            start_sec + pkt_dur_sec
        } else {
            start_sec
        };

        if let Some(prev_idx) = open_ended_cue_idx.take()
            && let Some(prev_cue) = cues.get_mut(prev_idx)
        {
            if start_sec > prev_cue.start {
                prev_cue.end = start_sec.min(prev_cue.start + 8.0);
            } else {
                prev_cue.end = prev_cue.start + 3.0;
            }
            if let Some(t_end) = t_end_opt {
                prev_cue.end = prev_cue.end.min(t_end);
            }
        }

        if let Some(t_end) = t_end_opt
            && start_sec > t_end
        {
            break;
        }
        if has_explicit_end && end_sec <= t_start {
            continue;
        }

        let has_image = unsafe {
            let bitmap_ptrs: Vec<*const ffmpeg_sys_next::AVSubtitleRect> = decoded
                .rects()
                .filter_map(|rect| match rect {
                    subtitle::Rect::Bitmap(b) => {
                        let ptr = b.as_ptr();
                        if !ptr.is_null()
                            && (*ptr).w > 0
                            && (*ptr).h > 0
                            && (*ptr).linesize[0] > 0
                            && !(*ptr).data[0].is_null()
                        {
                            Some(ptr)
                        } else {
                            None
                        }
                    }
                    _ => None,
                })
                .collect();

            if bitmap_ptrs.is_empty() {
                false
            } else {
                let mut palettes_storage: Vec<[u32; 256]> = Vec::with_capacity(bitmap_ptrs.len());
                for &r_ptr in &bitmap_ptrs {
                    let r = &*r_ptr;
                    let mut pal = [0u32; 256];
                    if !r.data[1].is_null() {
                        let n_col = (r.nb_colors.max(0) as usize).clamp(1, 256);
                        let pal_slice = std::slice::from_raw_parts(r.data[1].cast::<u32>(), n_col);
                        pal[..n_col].copy_from_slice(pal_slice);
                    }
                    palettes_storage.push(pal);
                }

                let mut raw_rects: Vec<RawBitmapRect<'_>> = Vec::with_capacity(bitmap_ptrs.len());
                for (pal_i, &r_ptr) in bitmap_ptrs.iter().enumerate() {
                    let r = &*r_ptr;
                    let stride = r.linesize[0] as usize;
                    let total_plane_bytes = stride * (r.h as usize);
                    let indices = std::slice::from_raw_parts(r.data[0], total_plane_bytes);
                    raw_rects.push(RawBitmapRect {
                        x: r.x,
                        y: r.y,
                        w: r.w as u32,
                        h: r.h as u32,
                        indices,
                        linesize: stride,
                        palette_argb: &palettes_storage[pal_i],
                    });
                }

                prepare_bitmap_rects(&raw_rects, &mut prepared_buf)
            }
        };

        if !has_image {
            continue;
        }

        if task_state.is_cancelled() {
            break;
        }

        task_state.set_debug_crop(debug_crop_from_gray(&prepared_buf, start_sec, 0));
        let ocr_out = ocr_session.recognize_gray_with_debug(
            &prepared_buf,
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
                    time: start_sec,
                    anchor_idx: 0,
                    lines,
                });
            },
        )?;
        let image_w = f64::from(prepared_buf.width.max(1));
        let image_h = f64::from(prepared_buf.height.max(1));
        let mut rects = Vec::new();
        for block in &ocr_out.blocks {
            let text = block.text.trim();
            if text.is_empty() {
                continue;
            }
            let x = (f64::from(block.bbox.x) / image_w).clamp(0.0, 1.0);
            let y = (f64::from(block.bbox.y) / image_h).clamp(0.0, 1.0);
            let width = (f64::from(block.bbox.width) / image_w).clamp(0.0, 1.0 - x);
            let height = (f64::from(block.bbox.height) / image_h).clamp(0.0, 1.0 - y);
            rects.push(OcrRect {
                x,
                y,
                width,
                height,
                text: text.to_string(),
                confidence: block.confidence,
                impression: None,
            });
        }
        if rects.is_empty() {
            continue;
        }

        let is_open_ended = end_sec <= start_sec + 0.01;
        if is_open_ended {
            end_sec = start_sec + 3.5;
        }
        let clamped_start = start_sec.max(t_start);
        if let Some(t_end) = t_end_opt {
            end_sec = end_sec.min(t_end);
        }
        if end_sec <= clamped_start + 0.02 {
            continue;
        }
        let start_sec = clamped_start;

        let idx = cues.len();
        cues.push(OcrCue {
            start: start_sec,
            end: end_sec,
            track: 0,
            rects,
        });

        if is_open_ended {
            open_ended_cue_idx = Some(idx);
        }

        let processed = (start_sec - t_start).max(0.0);
        let prog = if effective_end > t_start {
            (processed / effective_span).clamp(0.0, 0.99)
        } else {
            ((packet.position().max(0) as f64) / total_bytes).clamp(0.0, 0.99)
        };
        let wall = task_start.elapsed().as_secs_f64().max(0.001);
        let _ = channel.send(OcrEvent::Progress {
            progress: prog,
            current_time: start_sec,
            recognized_count: cues.len(),
            speed_up: processed / wall,
        });
        last_report = Instant::now();
    }

    if let Some(last_idx) = open_ended_cue_idx
        && let Some(cue) = cues.get_mut(last_idx)
    {
        let fallback_end = cue.start + 3.5;
        let max_bound = t_end_opt.unwrap_or(total_duration);
        cue.end = if max_bound > cue.start {
            fallback_end.min(max_bound)
        } else {
            fallback_end
        };
    }

    cues.retain(|c| c.end > t_start + 0.03);

    info!(
        "vobsub: finished cues={} elapsed={:.2}s",
        cues.len(),
        task_start.elapsed().as_secs_f64()
    );
    Ok(Some(cues))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap_codec_names_match_frontend_filter_set() {
        assert!(is_bitmap_subtitle_codec(codec::Id::DVD_SUBTITLE));
        assert_eq!(codec::Id::DVD_SUBTITLE.name(), "dvd_subtitle");
        assert!(is_bitmap_subtitle_codec(codec::Id::HDMV_PGS_SUBTITLE));
        assert_eq!(codec::Id::HDMV_PGS_SUBTITLE.name(), "hdmv_pgs_subtitle");
        assert!(is_bitmap_subtitle_codec(codec::Id::DVB_SUBTITLE));
        assert_eq!(codec::Id::DVB_SUBTITLE.name(), "dvb_subtitle");
        assert!(!is_bitmap_subtitle_codec(codec::Id::SUBRIP));
        assert!(!is_bitmap_subtitle_codec(codec::Id::ASS));
    }
}
