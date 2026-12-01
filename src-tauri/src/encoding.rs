use std::{fs, io::Read};
use serde::Serialize;

#[derive(Clone, Serialize, Debug, ts_rs::TS)]
#[serde(rename_all = "camelCase", tag = "type", content = "data")]
#[ts(export)]
pub enum DecodeResult {
    Ok(String),
    Error(String)
}

#[derive(Clone, Serialize, Debug, ts_rs::TS)]
#[serde(rename_all = "camelCase", tag = "type", content = "data")]
#[ts(export)]
pub enum DetectResult {
    Normal(String),
    Strange(()),
    Error(String)
}

#[derive(Clone, Serialize, Debug, ts_rs::TS)]
#[serde(rename_all = "camelCase", tag = "type", content = "data")]
#[ts(export)]
pub enum EncodeResult {
    Ok,
    /// The characters that the target encoding cannot represent, in the order of their
    /// first occurrence. Nothing is written when this is returned.
    Unmappable(Vec<String>),
    Error(String)
}

#[derive(Clone, Copy)]
enum TargetEncoding {
    /// Strict GB2312. WHATWG (and therefore `encoding_rs`) maps the `gb2312` label to GBK,
    /// which also contains characters outside the original GB2312 repertoire, so GBK cannot
    /// be used directly for compatibility checking.
    Gb2312,
    Standard(&'static encoding_rs::Encoding),
}

/// Characters that GBK places inside the GB2312 byte ranges but that the GB2312 standard
/// does not define. `encoding_rs` follows the WHATWG index (which follows Windows code page
/// 936 and also assigns private-use code points to unassigned slots), so these have to be
/// excluded explicitly when targeting strict GB2312. The private-use area is excluded
/// separately in `encode_gb2312`.
const GBK_ONLY_IN_GB2312_ROWS: [u32; 47] = [
    0x00B7, 0x0144, 0x0148, 0x01F9, 0x0251, 0x0261, 0x1E3F, 0x2014,
    0x2170, 0x2171, 0x2172, 0x2173, 0x2174, 0x2175, 0x2176, 0x2177, 0x2178, 0x2179,
    0xFE10, 0xFE11, 0xFE12, 0xFE13, 0xFE14, 0xFE15, 0xFE16, 0xFE17, 0xFE18, 0xFE19,
    0xFE31, 0xFE33, 0xFE34, 0xFE35, 0xFE36, 0xFE37, 0xFE38, 0xFE39, 0xFE3A, 0xFE3B,
    0xFE3C, 0xFE3D, 0xFE3E, 0xFE3F, 0xFE40, 0xFE41, 0xFE42, 0xFE43, 0xFE44,
];

/// Characters that GB2312 defines but whose GBK encoding differs or is missing. GBK moved
/// these to other code points (or dropped them) when it superseded GB2312.
const GB2312_OVERRIDES: [(char, [u8; 2]); 2] = [
    ('\u{2015}', [0xA1, 0xAA]), // horizontal bar
    ('\u{30FB}', [0xA1, 0xA4]), // katakana middle dot
];

fn resolve_encoding(label: &str) -> Option<TargetEncoding> {
    if label.eq_ignore_ascii_case("gb2312") {
        Some(TargetEncoding::Gb2312)
    } else {
        encoding_rs::Encoding::for_label(label.as_bytes()).map(TargetEncoding::Standard)
    }
}

fn encode_gb2312(ch: char) -> Option<[u8; 2]> {
    for (override_char, bytes) in GB2312_OVERRIDES {
        if ch == override_char {
            return Some(bytes);
        }
    }

    let mut utf8 = [0u8; 4];
    let (bytes, _, had_errors) = encoding_rs::GBK.encode(ch.encode_utf8(&mut utf8));
    if had_errors || (0xE000..=0xF8FF).contains(&(ch as u32)) {
        return None;
    }

    match *bytes {
        [lead, trail] if (0xA1..=0xF7).contains(&lead)
            && (0xA1..=0xFE).contains(&trail)
            && !GBK_ONLY_IN_GB2312_ROWS.contains(&(ch as u32)) =>
        {
            Some([lead, trail])
        }
        _ => None,
    }
}

/// Appends the target-encoding bytes for `ch`, returning `false` if the character cannot be
/// represented. `out` is left untouched in that case.
fn push_encoded(ch: char, encoding: TargetEncoding, out: &mut Vec<u8>) -> bool {
    match encoding {
        TargetEncoding::Gb2312 => {
            if ch.is_ascii() {
                out.push(ch as u8);
                return true;
            }
            match encode_gb2312(ch) {
                Some(bytes) => {
                    out.extend_from_slice(&bytes);
                    true
                }
                None => false,
            }
        }
        TargetEncoding::Standard(encoding) => {
            let mut utf8 = [0u8; 4];
            let (bytes, _, had_errors) = encoding.encode(ch.encode_utf8(&mut utf8));
            if had_errors {
                false
            } else {
                out.extend_from_slice(&bytes);
                true
            }
        }
    }
}

fn encode_text(text: &str, encoding: TargetEncoding) -> Result<Vec<u8>, Vec<String>> {
    let mut out = Vec::with_capacity(text.len());
    let mut unmappable: Vec<char> = Vec::new();
    for ch in text.chars() {
        if !push_encoded(ch, encoding, &mut out) && !unmappable.contains(&ch) {
            unmappable.push(ch);
        }
    }

    if unmappable.is_empty() {
        Ok(out)
    } else {
        Err(unmappable.into_iter().map(String::from).collect())
    }
}

fn is_unrestricted(encoding: TargetEncoding) -> bool {
    match encoding {
        // GB18030 and UTF-8 can represent every Unicode scalar value. UTF-16 is not supported
        // by `encoding_rs` at all (it only implements ASCII-compatible encodings).
        TargetEncoding::Standard(x) =>
            x == encoding_rs::GB18030 || x == encoding_rs::UTF_8,
        TargetEncoding::Gb2312 => false,
    }
}

#[tauri::command]
pub fn decode_file_as(path: String, encoding: Option<String>) -> DecodeResult {
    let mut file = match fs::OpenOptions::new().read(true).open(path) {
        Ok(x) => x,
        Err(e) => return DecodeResult::Error(e.to_string())
    };
    let mut buf = Vec::<u8>::new();
    if let Err(e) = file.read_to_end(&mut buf) {
        return DecodeResult::Error(e.to_string());
    }
    let encoding = match encoding {
        Some(e) => match encoding_rs::Encoding::for_label(e.as_bytes()) {
            Some(x) => x,
            None => return DecodeResult::Error("invalid encoding".to_string())
        },
        None => encoding_rs::UTF_8
    };
    let (cow, _, _) = encoding.decode(buf.as_slice());
    DecodeResult::Ok(cow.to_string())
}

#[tauri::command]
pub fn decode_or_detect_file(path: String) -> DetectResult {
    let mut file = match fs::OpenOptions::new().read(true).open(path) {
        Ok(x) => x,
        Err(e) => return DetectResult::Error(e.to_string())
    };
    let mut buf = Vec::<u8>::new();
    if let Err(e) = file.read_to_end(&mut buf) {
        return DetectResult::Error(e.to_string());
    }
    // chardetng doesn't detect UTF-16, do it here by looking at BOM
    if buf.len() > 2 && (buf[0] == 0xff && buf[1] == 0xfe // UTF-16LE
                      || buf[0] == 0xfe && buf[1] == 0xff) // UTF-16BE
    {
        log::debug!("detected utf-16");
        return DetectResult::Strange(());
    }
    // use chardetng
    let mut det = chardetng::EncodingDetector::new();
    if det.feed(buf.as_slice(), true) {
        let guess = det.guess(None, true);
        if guess != encoding_rs::UTF_8 {
            log::debug!("detected {}", guess.name());
            return DetectResult::Strange(());
        }
    }
    let (cow, _, _) = encoding_rs::UTF_8.decode(buf.as_slice());
    DetectResult::Normal(cow.to_string())
}

/// Returns the Unicode scalar values that the given encoding can represent, or `None` when
/// the encoding can represent every scalar value (e.g. GB18030 or UTF-8). The frontend uses
/// this to lint text without a round trip to the backend for every character.
#[tauri::command]
pub fn encodable_codepoints(encoding: String) -> Result<Option<Vec<u32>>, String> {
    let target = resolve_encoding(&encoding)
        .ok_or_else(|| format!("invalid encoding: {encoding}"))?;
    if is_unrestricted(target) {
        return Ok(None);
    }

    // None of the restricted encodings can represent characters outside the BMP.
    let mut scratch = Vec::new();
    let mut result = Vec::new();
    for cp in 0u32..0x10000 {
        let Some(ch) = char::from_u32(cp) else { continue };
        scratch.clear();
        if push_encoded(ch, target, &mut scratch) {
            result.push(cp);
        }
    }
    Ok(Some(result))
}

/// Checks whether `text` can be fully represented in `encoding`, without writing anything.
#[tauri::command]
pub fn check_text_encoding(text: String, encoding: String) -> EncodeResult {
    let Some(target) = resolve_encoding(&encoding) else {
        return EncodeResult::Error(format!("invalid encoding: {encoding}"));
    };
    match encode_text(&text, target) {
        Ok(_) => EncodeResult::Ok,
        Err(unmappable) => EncodeResult::Unmappable(unmappable),
    }
}

/// Writes `text` to `path` using `encoding`. On failure, no file is written, so callers can
/// retry after fixing the reported characters.
#[tauri::command]
pub fn write_file_encoded(path: String, text: String, encoding: String) -> EncodeResult {
    let Some(target) = resolve_encoding(&encoding) else {
        return EncodeResult::Error(format!("invalid encoding: {encoding}"));
    };
    match encode_text(&text, target) {
        Ok(bytes) => match fs::write(path, bytes) {
            Ok(()) => EncodeResult::Ok,
            Err(e) => EncodeResult::Error(e.to_string()),
        },
        Err(unmappable) => EncodeResult::Unmappable(unmappable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encodable(ch: char, encoding: TargetEncoding) -> bool {
        let mut out = Vec::new();
        push_encoded(ch, encoding, &mut out)
    }

    #[test]
    fn gb2312_is_strict() {
        let gb2312 = TargetEncoding::Gb2312;
        assert!(encodable('A', gb2312));
        assert!(encodable('\n', gb2312));
        assert!(encodable('中', gb2312));
        assert!(encodable('，', gb2312));
        assert!(encodable('\u{2015}', gb2312)); // horizontal bar, in GB2312
        assert!(encodable('\u{30FB}', gb2312)); // katakana middle dot, in GB2312

        // GBK additions inside the GB2312 byte ranges must not pass.
        assert!(!encodable('\u{2014}', gb2312)); // em dash
        assert!(!encodable('\u{00B7}', gb2312)); // middle dot
        assert!(!encodable('\u{2170}', gb2312)); // small roman numeral one
        assert!(!encodable('\u{FE10}', gb2312)); // vertical comma
        assert!(!encodable('\u{E000}', gb2312)); // private use

        // Characters outside GB2312 entirely.
        assert!(!encodable('镕', gb2312));
        assert!(!encodable('𠀀', gb2312));
    }

    #[test]
    fn gb2312_charset_size() {
        let codepoints = encodable_codepoints("gb2312".to_string()).unwrap().unwrap();
        // 7445 two-byte characters plus the 128 ASCII characters.
        assert_eq!(codepoints.len(), 7445 + 128);
        assert!(codepoints.binary_search(&0x4E2D).is_ok());
        assert!(codepoints.binary_search(&0xE000).is_err());
    }

    #[test]
    fn unrestricted_encodings_have_no_charset() {
        assert!(encodable_codepoints("gb18030".to_string()).unwrap().is_none());
        assert!(encodable_codepoints("utf-8".to_string()).unwrap().is_none());
        assert!(encodable_codepoints("not-an-encoding".to_string()).is_err());
    }

    #[test]
    fn gb2312_uses_standard_bytes() {
        let gb2312 = TargetEncoding::Gb2312;
        assert_eq!(encode_text("\u{2015}", gb2312).unwrap(), [0xA1, 0xAA]);
        assert_eq!(encode_text("\u{30FB}", gb2312).unwrap(), [0xA1, 0xA4]);
        assert_eq!(encode_text("中", gb2312).unwrap(), [0xD6, 0xD0]);
    }

    #[test]
    fn gbk_remains_a_superset() {
        let gbk = TargetEncoding::Standard(encoding_rs::GBK);
        assert!(encodable('\u{2014}', gbk));
        assert!(encodable('镕', gbk));
        assert!(!encodable('𠀀', gbk));
    }

    #[test]
    fn reports_unmappable_characters_once() {
        let gb2312 = TargetEncoding::Gb2312;
        let result = encode_text("中𠀀中𠀀", gb2312).unwrap_err();
        assert_eq!(result, vec!["𠀀".to_string()]);
    }

    #[test]
    fn unrestricted_encodings() {
        assert!(is_unrestricted(TargetEncoding::Standard(encoding_rs::GB18030)));
        assert!(is_unrestricted(TargetEncoding::Standard(encoding_rs::UTF_8)));
        assert!(!is_unrestricted(TargetEncoding::Standard(encoding_rs::GBK)));
        assert!(!is_unrestricted(TargetEncoding::Gb2312));
    }
}
