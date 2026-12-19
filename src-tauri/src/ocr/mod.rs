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

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use std::path::Path;
use std::sync::{Arc, Mutex};
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
use log::{info, warn};
use tauri::ipc::Channel;
use tauri::{State, ipc};

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
mod preview;
#[cfg(all(debug_assertions, not(all(target_os = "macos", target_arch = "x86_64"))))]
mod cli;
mod registry;
mod types;

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const OCR_UNAVAILABLE_MESSAGE: &str = "OCR is not available on Intel Macs";

#[cfg(all(debug_assertions, not(all(target_os = "macos", target_arch = "x86_64"))))]
pub use cli::try_run as run_debug_cli;
pub use registry::OcrTaskRegistry;
pub use types::{OcrAnchor, OcrDetectedBox, OcrEvent, OcrLanguageInfo, OcrTaskConfig};
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
pub use types::{OcrRoi, OcrSourceConfig, resolve_time_range};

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
    channel: Channel<OcrEvent>,
) -> Result<Vec<OcrAnchor>, String> {
    info!(
        "ocr: detect_anchors request path={path} video_stream={video_id} lang={language} range={start_time:?}..{end_time:?}"
    );
    tauri::async_runtime::spawn_blocking(move || {
        let cancel = AtomicBool::new(false);
        let mut session = engine::OcrSession::create(&language, |message| {
            let _ = channel.send(OcrEvent::Notice { message });
        })?;
        hardsub::probe_subtitle_anchors(
            Path::new(&path),
            video_id,
            start_time,
            end_time,
            &mut session,
            &cancel,
            Some(&channel),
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
    _channel: Channel<OcrEvent>,
) -> Result<Vec<OcrAnchor>, String> {
    Err(OCR_UNAVAILABLE_MESSAGE.to_string())
}

#[tauri::command]
pub fn ocr_cancel_task(task_id: u32, state: State<'_, Arc<Mutex<OcrTaskRegistry>>>) -> bool {
    let cancelled = state.lock().is_ok_and(|mut reg| reg.cancel(task_id));
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    info!("ocr: cancel request task={task_id} cancelled={cancelled}");
    cancelled
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
#[tauri::command]
pub fn ocr_start_task(
    config: OcrTaskConfig,
    state: State<'_, Arc<Mutex<OcrTaskRegistry>>>,
    channel: Channel<OcrEvent>,
) -> Result<(), String> {
    info!(
        "ocr: start task={} path={} lang={} similarity={:.2} confidence={:.2} range={:?}..{:?} source={}",
        config.task_id,
        config.path,
        config.language,
        config.similarity_threshold,
        config.confidence_threshold,
        config.start_time,
        config.end_time,
        match &config.source {
            OcrSourceConfig::VobSub { subtitle_stream_index } => format!("vobsub[{subtitle_stream_index}]"),
            OcrSourceConfig::HardSub { auto_detect_roi, anchors, .. } => {
                format!("hardsub(auto_anchor={auto_detect_roi}, preset_anchors={})", anchors.len())
            }
        }
    );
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
                    config.confidence_threshold,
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
                    config.confidence_threshold,
                    config.start_time,
                    config.end_time,
                    &cancel_flag,
                    &channel,
                ),
            };

            match outcome {
                Ok(Some((srt, cue_count))) if cancel_flag.load(Ordering::Relaxed) => {
                    info!(
                        "ocr: task={} cancelled, retaining cues={} srt_bytes={}",
                        _guard.task_id,
                        cue_count,
                        srt.len()
                    );
                    let _ = channel.send(OcrEvent::Cancelled { srt, cue_count });
                }
                Ok(Some((srt, cue_count))) => {
                    info!(
                        "ocr: task={} completed cues={} srt_bytes={}",
                        _guard.task_id,
                        cue_count,
                        srt.len()
                    );
                    let _ = channel.send(OcrEvent::Completed { srt, cue_count });
                }
                Ok(None) => {
                    info!("ocr: task={} cancelled", _guard.task_id);
                    let _ = channel.send(OcrEvent::Cancelled {
                        srt: String::new(),
                        cue_count: 0,
                    });
                }
                Err(err) => {
                    if cancel_flag.load(Ordering::Relaxed) {
                        info!("ocr: task={} cancelled during error: {err}", _guard.task_id);
                        let _ = channel.send(OcrEvent::Cancelled {
                            srt: String::new(),
                            cue_count: 0,
                        });
                    } else {
                        warn!("ocr: task={} failed: {err}", _guard.task_id);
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
        preview::grab_preview_frame_sync(std::path::Path::new(&path), video_id, time, max_width)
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

