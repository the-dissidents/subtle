mod session;
mod types;
#[cfg(test)]
mod tests;

pub use session::OcrSession;
pub use types::{OcrFrameOutput, OcrLineBox};

/// Self-contained multilingual presets (50+ languages, zero OS language pack dependency).
pub const PRESET_LANGUAGES: &[(&str, &str)] = &[
    ("auto", "自动 / 多语种通用 (PP-OCRv6 50+ Languages)"),
    ("multi", "多语言混合 (中日韩 + 英法德意西)"),
    ("zh-Hans", "简体中文 (Simplified Chinese)"),
    ("zh-Hant", "繁體中文 (Traditional Chinese)"),
    ("ja", "日本語 (Japanese)"),
    ("en", "English"),
    ("fr", "Français (French)"),
    ("de", "Deutsch (German)"),
    ("it", "Italiano (Italian)"),
    ("es", "Español (Spanish)"),
];

pub fn query_available_languages() -> Result<Vec<crate::ocr::OcrLanguageInfo>, String> {
    Ok(PRESET_LANGUAGES
        .iter()
        .map(|&(tag, name)| crate::ocr::OcrLanguageInfo {
            tag: tag.to_string(),
            display_name: name.to_string(),
            installed: true,
        })
        .collect())
}
