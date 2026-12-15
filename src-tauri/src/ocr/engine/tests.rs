use std::sync::atomic::AtomicBool;

use subtle_ocr_core::missing_model_count;

use super::quality::is_plausible_text_box;
use super::session::{OcrSession, resolve_model_cache_dir};
use super::*;

#[test]
fn lists_all_presets_as_self_contained_without_os_language_packs() {
    let langs = query_available_languages().expect("query_available_languages failed");
    assert!(langs.len() >= 9);
    assert!(langs.iter().all(|l| l.installed));
}

#[test]
fn rejects_digit_and_question_mark_gibberish_while_keeping_valid_dialogue() {
    assert!(!is_plausible_text_box("?", 0.85, 0.80, "auto"));
    assert!(!is_plausible_text_box("1?", 0.78, 0.75, "auto"));
    assert!(!is_plausible_text_box("?7", 0.82, 0.79, "zh-Hans"));
    assert!(!is_plausible_text_box("12", 0.74, 0.70, "zh-Hans"));
    assert!(!is_plausible_text_box("I", 0.68, 0.70, "en"));
    assert!(!is_plausible_text_box("一", 0.95, 0.90, "zh-Hans"));
    assert!(!is_plausible_text_box("一一", 0.94, 0.90, "auto"));
    assert!(!is_plausible_text_box("ー", 0.94, 0.90, "ja"));
    assert!(!is_plausible_text_box("十", 0.92, 0.88, "zh-Hans"));
    assert!(!is_plausible_text_box("川", 0.92, 0.88, "zh-Hans"));
    assert!(!is_plausible_text_box("llll", 0.91, 0.88, "en"));

    assert!(is_plausible_text_box("真的吗？", 0.88, 0.82, "zh-Hans"));
    assert!(is_plausible_text_box("Wait 5 minutes?", 0.90, 0.85, "en"));
    assert!(is_plausible_text_box("第1集", 0.91, 0.84, "zh-Hans"));
}

#[test]
fn session_handles_blank_and_batched_line_crops_when_cache_present() {
    let cache_dir = resolve_model_cache_dir();
    if missing_model_count(&cache_dir) != 0 {
        return;
    }
    let cancel = AtomicBool::new(false);
    let mut session = OcrSession::create("multi", |_| {}).expect("OcrSession init failed");
    let blank1 = image::RgbImage::from_pixel(240, 48, image::Rgb([0, 0, 0]));
    let blank2 = image::RgbImage::from_pixel(360, 48, image::Rgb([16, 16, 16]));
    // Synthetic horizontal bars / criss-cross basketball net cords without text
    let mut net_crop = image::RgbImage::from_pixel(280, 52, image::Rgb([28, 30, 34]));
    for y in 0..52u32 {
        for x in 40..240u32 {
            if (x + y) % 14 <= 1 || (x + 52 - y) % 14 <= 1 || y == 25 || y == 26 {
                net_crop.put_pixel(x, y, image::Rgb([232, 235, 238]));
            }
        }
    }
    let batch_out = session
        .recognize_line_batch(&[blank1, blank2, net_crop], &cancel)
        .expect("recognize_line_batch failed");
    assert_eq!(batch_out.len(), 3);
    assert!(
        batch_out.iter().all(|o| o.text.is_empty()),
        "expected blanks and net cord pattern to produce empty text, got {batch_out:?}"
    );
}

