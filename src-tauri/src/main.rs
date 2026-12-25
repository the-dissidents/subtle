// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(clippy::needless_pass_by_value)]
#![allow(clippy::used_underscore_binding)]

extern crate ffmpeg_next as ffmpeg;
mod encoding;
mod media;
mod media_api;
mod redirect_log;
mod font;
mod subset;
mod history;
mod diff;
mod subz;
mod ocr;

use std::panic;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};
use tauri_plugin_log::TimezoneStrategy;
use time::macros::format_description;

#[derive(Default)]
struct PendingFiles {
    files: Vec<String>,
}

#[allow(clippy::too_many_lines)]
fn main() {
    ffmpeg::init().unwrap();
    #[cfg(all(debug_assertions, not(all(target_os = "macos", target_arch = "x86_64"))))]
    if ocr::run_debug_cli() {
        return;
    }
    redirect_log::init_ffmpeg_logging();

    panic::set_hook(Box::new(|info| {
        let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<no message>".to_string()
        };
        let location = if let Some(loc) = info.location() {
            format!("{loc}")
        } else {
            "unknown location".to_string()
        };
        log::error!("!! FATAL !! backend panicked ({message}) at {location}");
    }));

    let time_format = format_description!(version = 3,
        "[year]-[month]-[day]@[hour]:[minute]:[second].[subsecond digits:3]");

    let ctx = tauri::generate_context!();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_window_state::Builder::new().build())
        .plugin(tauri_plugin_http::init())
        .plugin(
            tauri_plugin_log::Builder::new()
                .format(move |out, message, record| {
                    out.finish(format_args!(
                        "{}[{}][{}] {}",
                        TimezoneStrategy::UseLocal.get_now().format(&time_format).unwrap(),
                        record.level(),
                        record.target(),
                        message
                    ));
                })
                .level(log::LevelFilter::Trace)
                .filter(|metadata| {
                    metadata.level() <= *redirect_log::LOG_LEVEL.read().unwrap()
                        && !metadata.target().starts_with("tao::")
                })
                .clear_targets()
                .target(tauri_plugin_log::Target::new(
                    tauri_plugin_log::TargetKind::Stderr,
                ))
                .target(tauri_plugin_log::Target::new(
                    tauri_plugin_log::TargetKind::Webview,
                ))
                .target(tauri_plugin_log::Target::new(
                    tauri_plugin_log::TargetKind::LogDir {
                        file_name: Some("subtle".to_string()),
                    },
                ))
                .max_file_size(5_000_000)
                .build(),
        )
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_os::init())
        .manage(Arc::new(Mutex::new(media_api::PlaybackRegistry::new())))
        .manage(Arc::new(Mutex::new(ocr::OcrTaskRegistry::new())))
        .manage(Mutex::new(history::HistoryState { undo: vec![], redo: vec![] }))
        .manage(Mutex::new(PendingFiles::default()))
        .invoke_handler(tauri::generate_handler![
            media_api::media_version,
            media_api::media_status,
            media_api::open_media,
            media_api::close_media,
            media_api::open_audio,
            media_api::open_video,
            media_api::open_audio_sampler,
            media_api::open_video_sampler,
            media_api::extract_subtitles,
            media_api::seek_media,
            media_api::seek_media_byte,
            media_api::seek_audio,
            media_api::seek_video,
            media_api::skip_until,
            media_api::sample_automatic,
            media_api::get_frames_automatic,
            media_api::video_set_size,
            media_api::get_keyframe_before,
            media_api::get_frame_before,
            media_api::test_performance,
            media_api::media_config,
            redirect_log::set_log_filter_level,
            encoding::decode_file_as,
            encoding::decode_or_detect_file,
            encoding::encodable_codepoints,
            encoding::check_text_encoding,
            encoding::write_file_encoded,
            font::resolve_family,
            font::get_all_font_families,
            subset::subset_encode,
            history::push_history,
            history::clear_history,
            history::read_undo,
            history::read_redo,
            diff::diff_entries,
            subz::read_subz,
            subz::write_subz,
            ocr::ocr_get_languages,
            ocr::ocr_detect_anchors,
            ocr::ocr_grab_preview_frame,
            ocr::ocr_start_task,
            ocr::ocr_cancel_task,
            ocr::ocr_set_task_paused,
            ocr::ocr_grab_debug_crop,
            ocr::ocr_grab_debug_recognizer_crops,
            open_devtools,
            make_panic,
            take_pending_files,
            get_webview_version,
        ])
        .build(ctx)
        .expect("error while building tauri application");

    app.run(|app, event| {
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
        if let RunEvent::Opened { urls } = event {
            for url in urls {
                if let Ok(path) = url.to_file_path() {
                    let path = path.to_string_lossy().into_owned();
                    if let Some(state) = app.try_state::<Mutex<PendingFiles>>() {
                        state.lock().unwrap().files.push(path.clone());
                    }
                    let _ = app.emit("opened-file", path);
                }
            }
        }

        #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
        let _ = (app, event);
    });
}

#[tauri::command]
fn get_webview_version() -> Result<String, String> {
    tauri::webview_version().map_err(|e| e.to_string())
}

#[tauri::command]
fn take_pending_files(state: State<Mutex<PendingFiles>>) -> Vec<String> {
    std::mem::take(&mut state.lock().unwrap().files)
}

#[tauri::command]
fn open_devtools(app: AppHandle) {
    // #[cfg(debug_assertions)]
    app.get_webview_window("main").unwrap().open_devtools();
}

#[tauri::command]
fn make_panic() {
    panic!("`make_panic` called");
}
