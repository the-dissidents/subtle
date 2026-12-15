#![allow(
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_ptr_alignment,
    clippy::cast_sign_loss,
    clippy::doc_markdown,
    clippy::if_not_else,
    clippy::items_after_statements,
    clippy::many_single_char_names,
    clippy::manual_midpoint,
    clippy::nonminimal_bool,
    clippy::similar_names,
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::unnecessary_wraps
)]

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
pub mod engine;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
pub mod hardsub;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
pub mod postprocess;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
pub mod preprocess;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
pub mod vobsub;

use std::collections::HashMap;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use ffmpeg::{Rescale, format, software::scaling};
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tauri::{State, ipc};

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use crate::media::{demux, units, video};

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const OCR_UNAVAILABLE_MESSAGE: &str = "OCR is not available on Intel Macs";

/// Normalized `[0.0, 1.0]` rectangular Region of Interest relative to the video frame.
#[derive(Copy, Clone, Debug, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OcrRoi {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Automatically discovered single-line subtitle anchor band (normalized `[0.0, 1.0]` coordinates).
#[derive(Copy, Clone, Debug, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OcrAnchor {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub hit_count: usize,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OcrLanguageInfo {
    pub tag: String,
    pub display_name: String,
    pub installed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase", tag = "mode")]
#[ts(export)]
pub enum OcrSourceConfig {
    #[serde(rename_all = "camelCase")]
    HardSub {
        video_stream_index: i32,
        roi: OcrRoi,
        sample_fps: f64,
        high_contrast: bool,
        #[serde(default = "default_true")]
        auto_detect_roi: bool,
        #[serde(default)]
        anchors: Vec<OcrAnchor>,
    },
    #[serde(rename_all = "camelCase")]
    VobSub { subtitle_stream_index: usize },
}

#[derive(Clone, Debug, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct OcrTaskConfig {
    pub task_id: u32,
    pub path: String,
    pub language: String,
    pub similarity_threshold: f64,
    #[serde(default)]
    pub start_time: Option<f64>,
    #[serde(default)]
    pub end_time: Option<f64>,
    pub source: OcrSourceConfig,
}

/// Validates and normalizes optional `[start_time, end_time]` bounds against `total_duration`.
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
pub fn resolve_time_range(
    total_duration: f64,
    start_time: Option<f64>,
    end_time: Option<f64>,
) -> Result<(f64, Option<f64>), String> {
    let raw_start = start_time
        .filter(|t| t.is_finite() && *t > 0.0)
        .unwrap_or(0.0);
    let t_start = if total_duration > 0.2 {
        raw_start.min((total_duration - 0.1).max(0.0))
    } else {
        raw_start
    };

    let t_end_opt = match end_time.filter(|t| t.is_finite() && *t > 0.0) {
        Some(raw_end) => {
            let clamped_end = if total_duration > 0.0 {
                raw_end.min(total_duration)
            } else {
                raw_end
            };
            if clamped_end <= t_start + 0.1 {
                return Err("识别结束时间必须大于起始时间（至少相差 0.1 秒）".to_string());
            }
            if total_duration > 0.0 && (total_duration - clamped_end) <= 0.05 {
                None
            } else {
                Some(clamped_end)
            }
        }
        None => None,
    };

    Ok((t_start, t_end_opt))
}

#[derive(Clone, Debug, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase", tag = "event", content = "data")]
#[ts(export)]
#[cfg_attr(all(target_os = "macos", target_arch = "x86_64"), allow(dead_code))]
pub enum OcrEvent {
    #[serde(rename_all = "camelCase")]
    Progress {
        progress: f64,
        current_time: f64,
        recognized_count: usize,
        speed_up: f64,
    },
    #[serde(rename_all = "camelCase")]
    AnchorsDetected { anchors: Vec<OcrAnchor> },
    #[serde(rename_all = "camelCase")]
    Notice { message: String },
    #[serde(rename_all = "camelCase")]
    Completed { srt: String, cue_count: usize },
    #[serde(rename_all = "camelCase")]
    Cancelled {},
    #[serde(rename_all = "camelCase")]
    Error { message: String },
}

/// Thread-safe registry of running OCR tasks supporting instant cancellation and RAII cleanup.
#[derive(Default)]
pub struct OcrTaskRegistry {
    tasks: HashMap<u32, Arc<AtomicBool>>,
}

impl OcrTaskRegistry {
    pub fn new() -> Self {
        Self {
            tasks: HashMap::new(),
        }
    }

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    fn register(&mut self, task_id: u32) -> Arc<AtomicBool> {
        if let Some(existing) = self.tasks.remove(&task_id) {
            existing.store(true, Ordering::SeqCst);
        }
        let flag = Arc::new(AtomicBool::new(false));
        self.tasks.insert(task_id, Arc::clone(&flag));
        flag
    }

    fn cancel(&mut self, task_id: u32) -> bool {
        if let Some(flag) = self.tasks.get(&task_id) {
            flag.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    fn remove(&mut self, task_id: u32) {
        self.tasks.remove(&task_id);
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
struct TaskCleanupGuard {
    task_id: u32,
    registry: Arc<Mutex<OcrTaskRegistry>>,
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
impl Drop for TaskCleanupGuard {
    fn drop(&mut self) {
        if let Ok(mut reg) = self.registry.lock() {
            reg.remove(self.task_id);
        }
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
#[tauri::command]
pub fn ocr_get_languages() -> Result<Vec<OcrLanguageInfo>, String> {
    engine::query_available_languages()
}

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
#[tauri::command]
pub fn ocr_get_languages() -> Result<Vec<OcrLanguageInfo>, String> {
    Ok(Vec::new())
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
#[tauri::command]
pub async fn ocr_detect_anchors(
    path: String,
    video_id: i32,
    language: String,
    start_time: Option<f64>,
    end_time: Option<f64>,
) -> Result<Vec<OcrAnchor>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cancel = AtomicBool::new(false);
        let mut session = engine::OcrSession::create(&language, |_| {})?;
        hardsub::probe_subtitle_anchors(
            Path::new(&path),
            video_id,
            start_time,
            end_time,
            &mut session,
            &cancel,
        )
    })
    .await
    .map_err(|e| format!("自动探测字幕范围异常：{e}"))?
}

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
#[tauri::command]
pub async fn ocr_detect_anchors(
    _path: String,
    _video_id: i32,
    _language: String,
    _start_time: Option<f64>,
    _end_time: Option<f64>,
) -> Result<Vec<OcrAnchor>, String> {
    Err(OCR_UNAVAILABLE_MESSAGE.to_string())
}

#[tauri::command]
pub fn ocr_cancel_task(task_id: u32, state: State<'_, Arc<Mutex<OcrTaskRegistry>>>) -> bool {
    state.lock().is_ok_and(|mut reg| reg.cancel(task_id))
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
#[tauri::command]
pub fn ocr_start_task(
    config: OcrTaskConfig,
    state: State<'_, Arc<Mutex<OcrTaskRegistry>>>,
    channel: Channel<OcrEvent>,
) -> Result<(), String> {
    let registry = Arc::clone(&state);
    let cancel_flag = registry
        .lock()
        .map_err(|_| "OCR registry lock poisoned".to_string())?
        .register(config.task_id);

    std::thread::Builder::new()
        .name(format!("subtle-ocr-{}", config.task_id))
        .spawn(move || {
            let _guard = TaskCleanupGuard {
                task_id: config.task_id,
                registry,
            };

            let media_path = Path::new(&config.path);
            if !media_path.exists() {
                let _ = channel.send(OcrEvent::Error {
                    message: format!("媒体文件不存在：{}", config.path),
                });
                return;
            }

            let outcome = match &config.source {
                OcrSourceConfig::VobSub {
                    subtitle_stream_index,
                } => vobsub::run_vobsub_ocr(
                    media_path,
                    *subtitle_stream_index,
                    &config.language,
                    config.similarity_threshold,
                    config.start_time,
                    config.end_time,
                    &cancel_flag,
                    &channel,
                ),
                OcrSourceConfig::HardSub {
                    video_stream_index,
                    roi,
                    sample_fps,
                    high_contrast,
                    auto_detect_roi,
                    anchors,
                } => hardsub::run_hardsub_ocr(
                    media_path,
                    *video_stream_index,
                    roi,
                    *auto_detect_roi,
                    anchors,
                    *sample_fps,
                    *high_contrast,
                    &config.language,
                    config.similarity_threshold,
                    config.start_time,
                    config.end_time,
                    &cancel_flag,
                    &channel,
                ),
            };

            match outcome {
                Ok(Some((srt, cue_count))) => {
                    let _ = channel.send(OcrEvent::Completed { srt, cue_count });
                }
                Ok(None) => {
                    let _ = channel.send(OcrEvent::Cancelled {});
                }
                Err(err) => {
                    if cancel_flag.load(Ordering::Relaxed) {
                        let _ = channel.send(OcrEvent::Cancelled {});
                    } else {
                        let _ = channel.send(OcrEvent::Error { message: err });
                    }
                }
            }
        })
        .map_err(|e| format!("无法启动后台 OCR 工作线程：{e}"))?;

    Ok(())
}

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
#[tauri::command]
pub fn ocr_start_task(
    _config: OcrTaskConfig,
    _state: State<'_, Arc<Mutex<OcrTaskRegistry>>>,
    _channel: Channel<OcrEvent>,
) -> Result<(), String> {
    Err(OCR_UNAVAILABLE_MESSAGE.to_string())
}

/// Decodes a single preview video frame near `time` (in seconds) in-memory and returns
/// compact scaled RGBA pixels for interactive ROI selection in the dialog.
///
/// Binary layout:
/// - `out_width`      : `u32` (little-endian)
/// - `out_height`     : `u32` (little-endian)
/// - `orig_width`     : `u32` (little-endian, SAR-adjusted display width)
/// - `orig_height`    : `u32` (little-endian)
/// - `actual_time`    : `f64` (little-endian, seconds)
/// - `rgba_pixels`    : `[u8; out_width * out_height * 4]`
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
#[tauri::command]
pub async fn ocr_grab_preview_frame(
    path: String,
    video_id: i32,
    time: f64,
    max_width: u32,
) -> Result<ipc::Response, String> {
    tauri::async_runtime::spawn_blocking(move || {
        grab_preview_frame_sync(Path::new(&path), video_id, time, max_width)
    })
    .await
    .map_err(|e| format!("预览帧任务异常：{e}"))?
}

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
#[tauri::command]
pub async fn ocr_grab_preview_frame(
    _path: String,
    _video_id: i32,
    _time: f64,
    _max_width: u32,
) -> Result<ipc::Response, String> {
    Err(OCR_UNAVAILABLE_MESSAGE.to_string())
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
fn grab_preview_frame_sync(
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
    let disp_w: u32 = i64::from(raw_w)
        .rescale(units::Rational(1, 1), sar)
        .try_into()
        .unwrap_or(raw_w)
        .max(1);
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
    let mut scaler = scaling::Context::get(
        chosen.decoded.format(),
        chosen.decoded.width(),
        chosen.decoded.height(),
        format::Pixel::RGBA,
        out_w,
        out_h,
        scaling::Flags::BILINEAR,
    )
    .map_err(|e| format!("缩放预览画面失败：{e}"))?;

    let mut rgba_frame = ffmpeg::frame::Video::empty();
    scaler
        .run(&chosen.decoded, &mut rgba_frame)
        .map_err(|e| format!("转换预览画面像素格式失败：{e}"))?;

    let stride = rgba_frame.stride(0);
    let src_plane = rgba_frame.data(0);
    let row_bytes = (out_w as usize) * 4;
    let total_rgba = row_bytes * (out_h as usize);

    let mut buf = Vec::with_capacity(24 + total_rgba);
    buf.extend_from_slice(&out_w.to_le_bytes());
    buf.extend_from_slice(&out_h.to_le_bytes());
    buf.extend_from_slice(&disp_w.to_le_bytes());
    buf.extend_from_slice(&disp_h.to_le_bytes());
    buf.extend_from_slice(&chosen.meta.time.0.to_le_bytes());

    for y in 0..out_h as usize {
        let start = y * stride;
        buf.extend_from_slice(&src_plane[start..start + row_bytes]);
    }

    Ok(ipc::Response::new(buf))
}
