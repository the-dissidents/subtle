#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use std::path::Path;

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use crate::media::{demux, pixel, units, video};

use tauri::ipc;

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
pub(super) fn grab_preview_frame_sync(
    path: &Path,
    video_id: i32,
    time: f64,
    max_width: u32,
) -> Result<ipc::Response, String> {
    let mut demuxer = demux::Demuxer::open(path).map_err(|e| format!("打开视频预览失败：{e}"))?;
    let index_opt = (video_id >= 0).then_some(video_id as usize);
    let mut decoder = video::Decoder::create(&demuxer, index_opt, false)
        .map_err(|e| format!("初始化视频预览解码器失败：{e}"))?;

    let (raw_w, raw_h) = decoder.original_size();
    if raw_w == 0 || raw_h == 0 {
        return Err("无效的视频画面尺寸".to_string());
    }

    let sar = decoder.sample_aspect_ratio();
    let disp_w = video::display_width(raw_w, sar);
    let disp_h = raw_h.max(1);

    let cap_w = max_width.clamp(160, 1920);
    let (out_w, out_h) = if disp_w > cap_w {
        let oh = ((u64::from(disp_h) * u64::from(cap_w) + u64::from(disp_w) / 2)
            / u64::from(disp_w))
        .max(1) as u32;
        (cap_w, oh)
    } else {
        (disp_w, disp_h)
    };

    let duration = demuxer.duration().0;
    let target_t = if duration > 0.1 {
        time.clamp(0.0, (duration - 0.05).max(0.0))
    } else {
        time.max(0.0)
    };

    let stream_info = *decoder.stream_info();
    if target_t > 0.0 {
        let _ = demuxer.seek_stream(units::Seconds(target_t), &stream_info);
        decoder.flush();
    }

    let target_idx = stream_info.index();
    let mut best_frame: Option<crate::media::frame::Video> = None;

    while let Some((s_idx, pkt)) = demuxer.next_packet() {
        if s_idx != target_idx {
            continue;
        }
        let _ = decoder.feed(&pkt);
        while let Ok(Some(vf)) = decoder.try_receive() {
            let ft = vf.meta.time.0;
            best_frame = Some(vf);
            if ft + 0.005 >= target_t {
                break;
            }
        }
        if let Some(ref f) = best_frame
            && f.meta.time.0 + 0.005 >= target_t
        {
            break;
        }
    }

    // Fallback: if seek near EOF landed past all packets, grab first frame from start
    if best_frame.is_none() && target_t > 0.0 {
        let _ = demuxer.seek(units::Seconds(0.0));
        decoder.flush();
        while let Some((s_idx, pkt)) = demuxer.next_packet() {
            if s_idx != target_idx {
                continue;
            }
            let _ = decoder.feed(&pkt);
            if let Ok(Some(vf)) = decoder.try_receive() {
                best_frame = Some(vf);
                break;
            }
        }
    }

    let chosen = best_frame.ok_or_else(|| "无法从视频流解码预览画面".to_string())?;
    let rgba = pixel::scale_to_rgba(&chosen, out_w, out_h).map_err(|e| e.to_string())?;

    let mut buf = Vec::with_capacity(24 + rgba.len());
    buf.extend_from_slice(&out_w.to_le_bytes());
    buf.extend_from_slice(&out_h.to_le_bytes());
    buf.extend_from_slice(&disp_w.to_le_bytes());
    buf.extend_from_slice(&disp_h.to_le_bytes());
    buf.extend_from_slice(&chosen.meta.time.0.to_le_bytes());
    buf.extend_from_slice(&rgba);

    Ok(ipc::Response::new(buf))
}
