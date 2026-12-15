#[inline]
pub fn is_cjk_or_fullwidth(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2E80..=0x2FFF
        | 0x3000..=0x303F
        | 0x3040..=0x309F
        | 0x30A0..=0x30FF
        | 0x3100..=0x312F
        | 0x31F0..=0x31FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xAC00..=0xD7AF
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF01..=0xFF60
        | 0x20000..=0x2FA1F
    )
}

#[inline]
fn is_cjk_punct(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x303F
        | 0xFE30..=0xFE4F
        | 0xFF01..=0xFF0F
        | 0xFF1A..=0xFF20
        | 0xFF3B..=0xFF40
        | 0xFF5B..=0xFF65
    )
}

#[inline]
pub fn is_true_letter_or_cjk(ch: char) -> bool {
    ch.is_alphabetic() || (is_cjk_or_fullwidth(ch) && !is_cjk_punct(ch) && !ch.is_whitespace())
}

#[inline]
pub fn is_core_script_char(ch: char) -> bool {
    ch.is_alphanumeric() || (is_cjk_or_fullwidth(ch) && !is_cjk_punct(ch) && !ch.is_whitespace())
}

/// Characters that visually consist of a single horizontal, vertical, or diagonal bar/dash stroke
/// (frequently hallucinated by CTC recognizers on basketball net cords, court lines, or borders).
#[inline]
pub fn is_pure_dash_or_bar_char(ch: char) -> bool {
    matches!(
        ch,
        '-' | '－'
            | '—'
            | '―'
            | '–'
            | '−'
            | '‒'
            | '_'
            | '＿'
            | '='
            | '＝'
            | '~'
            | '～'
            | '￣'
            | '¯'
            | '─'
            | '━'
            | '│'
            | '┃'
            | '一'
            | 'ー'
            | 'ㅡ'
            | '丨'
            | '|'
            | '｜'
            | '¦'
            | '/'
            | '／'
            | '\\'
            | '＼'
            | '丿'
            | '乀'
            | '乁'
    )
}

/// Simple multi-stroke geometric characters commonly hallucinated from crossed mesh cords,
/// parallel bars, or chain-link fences (e.g. basketball nets -> "一", "二", "三", "十", "川", "乂").
#[inline]
pub fn is_geometric_mesh_lookalike(ch: char) -> bool {
    is_pure_dash_or_bar_char(ch)
        || matches!(
            ch,
            '二' | '三'
                | '亖'
                | '十'
                | '廾'
                | '艹'
                | '川'
                | '彡'
                | '彳'
                | '乂'
                | 'メ'
                | '+'
                | '＋'
                | '×'
                | '#'
                | '＃'
                | '*'
                | '＊'
        )
}

/// Characters frequently repeated in periodic fence/net/grille texture hallucinations
/// (deliberately excludes normal conversational reduplications like "哈哈", "妈妈", "谢谢").
#[inline]
fn is_repetitive_fence_char(ch: char) -> bool {
    matches!(
        ch,
        'I' | 'l'
            | '1'
            | 'i'
            | '!'
            | 'V'
            | 'v'
            | 'W'
            | 'w'
            | 'X'
            | 'x'
            | 'T'
            | 'Y'
            | '人'
            | '入'
            | '八'
            | '口'
            | '日'
            | '目'
            | '田'
            | '工'
            | '干'
            | '王'
            | '丰'
    )
}

/// Returns `true` when an entire line contains only horizontal/vertical bar strokes and punctuation
/// without any real lexical characters (e.g. `"一"`, `"一一"`, `"ー"`, `"---"`, `"——"`, `"-一-"`).
#[inline]
pub fn is_pure_bar_or_dash_line(line: &str) -> bool {
    let mut has_any = false;
    for ch in line.chars() {
        if ch.is_whitespace() {
            continue;
        }
        has_any = true;
        let is_bar_or_minor_punct = is_pure_dash_or_bar_char(ch)
            || matches!(
                ch,
                '.' | '·'
                    | '•'
                    | ','
                    | '，'
                    | '。'
                    | '、'
                    | ':'
                    | '：'
                    | ';'
                    | '；'
                    | '\''
                    | '"'
                    | '`'
            );
        if !is_bar_or_minor_punct {
            return false;
        }
    }
    has_any
}

/// Cleans raw OCR output:
/// - Strips control/zero-width characters
/// - Removes artificial spaces between adjacent CJK characters while keeping Latin word spacing
/// - Collapses duplicate spaces and trims stray edge artifacts
pub fn clean_ocr_text(raw: &str) -> String {
    let mut cleaned_lines = Vec::new();

    for raw_line in raw.lines() {
        let chars: Vec<char> = raw_line
            .chars()
            .filter(|&c| {
                !c.is_control()
                    && !matches!(
                        c,
                        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{FFFD}'
                    )
            })
            .collect();

        let mut buf = String::with_capacity(raw_line.len());
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if c.is_whitespace() {
                let prev_non_space = buf.chars().next_back();
                let mut j = i + 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                let next_non_space = chars.get(j).copied();

                if let (Some(p), Some(n)) = (prev_non_space, next_non_space) {
                    let drop_space = (is_cjk_or_fullwidth(p) && is_cjk_or_fullwidth(n))
                        || matches!(
                            p,
                            '，' | '。'
                                | '！'
                                | '？'
                                | '、'
                                | '：'
                                | '；'
                                | '“'
                                | '‘'
                                | '「'
                                | '『'
                                | '（'
                                | '《'
                                | '【'
                        )
                        || matches!(
                            n,
                            '，' | '。'
                                | '！'
                                | '？'
                                | '、'
                                | '：'
                                | '；'
                                | '”'
                                | '’'
                                | '」'
                                | '』'
                                | '）'
                                | '》'
                                | '】'
                        );
                    if !drop_space {
                        buf.push(' ');
                    }
                }
                i = j;
            } else {
                buf.push(c);
                i += 1;
            }
        }

        let trimmed = buf
            .trim()
            .trim_matches(|c: char| matches!(c, '|' | '_' | '¦'));
        let trimmed = trimmed.trim();
        if !trimmed.is_empty() && !is_pure_bar_or_dash_line(trimmed) {
            cleaned_lines.push(trimmed.to_string());
        }
    }

    cleaned_lines.join("\n")
}

/// Evaluates whether an OCR text result represents meaningful subtitle text rather than
/// compression noise, stray border lines, isolated digits, or question-mark gibberish.
pub fn is_meaningful_subtitle(text: &str, confidence: f32, min_conf: f32) -> bool {
    if confidence < min_conf {
        return false;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }

    let mut total_non_space = 0usize;
    let mut letters_or_cjk = 0usize;
    let mut digits = 0usize;
    let mut question_or_noise = 0usize;
    let mut ascii_symbols = 0usize;

    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            continue;
        }
        total_non_space += 1;
        if is_true_letter_or_cjk(ch) {
            letters_or_cjk += 1;
        } else if ch.is_ascii_digit() || ch.is_numeric() {
            digits += 1;
        } else {
            if ch.is_ascii_punctuation() {
                ascii_symbols += 1;
            }
            if matches!(
                ch,
                '?' | '？' | '|' | '¦' | '/' | '\\' | '~' | '^' | '`' | '*' | '_' | '#' | '%'
            ) {
                question_or_noise += 1;
            }
        }
    }

    let readable = letters_or_cjk + digits;
    if readable == 0 || total_non_space == 0 {
        return false;
    }

    // Pure digits / digits + punctuation (no real letters or CJK characters):
    // reject low/medium-confidence numeric/question-mark hallucinations ("1", "7?", "?2", "11")
    if letters_or_cjk == 0 {
        if question_or_noise > 0 {
            return confidence >= 0.92 && digits >= 2;
        }
        if digits <= 2 {
            return confidence >= 0.90;
        }
        return confidence >= 0.82;
    }

    if total_non_space == 1 {
        let only = trimmed.chars().find(|c| !c.is_whitespace()).unwrap();
        if only.is_ascii() && confidence < 0.85 {
            return false;
        }
    }

    // Short 2-3 char strings polluted with question marks or noise symbols ("a?", "?x", "1a?")
    if total_non_space <= 3 && question_or_noise >= 1 && confidence < 0.84 {
        return false;
    }

    if question_or_noise * 2 >= total_non_space && confidence < 0.88 {
        return false;
    }

    if total_non_space >= 3 && ascii_symbols * 2 > total_non_space && letters_or_cjk <= 1 {
        return false;
    }

    // Reject geometric mesh / net / horizontal-bar texture hallucinations
    // (e.g. basketball net cords decoded as "一", "一一", "ー", "二", "三", "十", "川", "乂", "III", "人人人")
    let core: Vec<char> = trimmed
        .chars()
        .filter(|&c| is_core_script_char(c))
        .collect();
    if core.is_empty() {
        return false;
    }

    if core.iter().all(|&c| is_pure_dash_or_bar_char(c)) {
        return false;
    }

    if core.iter().all(|&c| is_geometric_mesh_lookalike(c)) {
        let mut distinct: Vec<char> = Vec::with_capacity(core.len());
        for &c in &core {
            if !distinct.contains(&c) {
                distinct.push(c);
            }
        }
        // Reject 1-2 distinct geometric mesh characters ("二", "三", "十", "川", "十十", "一十", "乂");
        // still permits explicit 3+ numeral sequences like "一、二、三" at high confidence.
        if distinct.len() <= 2 || confidence < 0.90 {
            return false;
        }
    }

    if core.iter().all(|&c| is_repetitive_fence_char(c)) {
        if core.len() == 1 {
            // Single isolated "I", "l", "V", "X", "人", "八", "口", "工" without surrounding words
            if confidence < 0.93 {
                return false;
            }
        } else {
            // Periodic fence/net runs like "III", "llll", "VVV", "XXX", "人人人", "八八", "口口"
            let mut max_freq = 0usize;
            for &target in &core {
                let target_low = target.to_ascii_lowercase();
                let freq = core
                    .iter()
                    .filter(|&&c| c.to_ascii_lowercase() == target_low)
                    .count();
                max_freq = max_freq.max(freq);
            }
            if max_freq * 4 >= core.len() * 3 {
                return false;
            }
        }
    }

    true
}
