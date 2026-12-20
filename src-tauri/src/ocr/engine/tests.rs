use std::sync::atomic::AtomicBool;

use subtle_ocr_core::missing_model_count;

use super::session::{OcrSession, resolve_model_cache_dir};
use super::*;

#[test]
fn lists_all_presets_as_self_contained_without_os_language_packs() {
    let langs = query_available_languages().expect("query_available_languages failed");
    assert!(langs.len() >= 9);
    assert!(langs.iter().all(|l| l.installed));
}

#[test]
fn session_handles_blank_frame_when_cache_present() {
    let cache_dir = resolve_model_cache_dir();
    if missing_model_count(&cache_dir) != 0 {
        return;
    }
    let cancel = AtomicBool::new(false);
    let mut session = OcrSession::create("multi", |_| {}).expect("OcrSession init failed");
    let blank = image::RgbImage::from_pixel(640, 120, image::Rgb([16, 16, 16]));
    let out = session
        .recognize_rgb(&blank, &cancel)
        .expect("recognize_rgb failed");
    assert!(out.blocks.is_empty());
}
