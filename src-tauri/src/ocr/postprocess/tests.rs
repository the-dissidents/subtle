use super::*;
use crate::ocr::engine::OcrLineMetric;

#[test]
fn cleans_cjk_inter_character_spaces_while_preserving_english_words() {
    let raw = "你 好 ， 世 界 ！\nHello   world  123";
    assert_eq!(clean_ocr_text(raw), "你好，世界！\nHello world 123");

    let mixed = "这 是 OpenAI 和 Google 的 OCR 测 试";
    assert_eq!(clean_ocr_text(mixed), "这是 OpenAI 和 Google 的 OCR 测试");
}

#[test]
fn unifies_split_slices_fade_in_fragments_and_bridges_noise_glitches() {
    let cues = vec![
        // 0.25s partial fade-in fragment
        RawOcrCue {
            start: 1.000,
            end: 1.250,
            text: "今晚月色".to_string(),
            confidence: 0.76,
            lines: vec![],
        },
        // Main slice 1
        RawOcrCue {
            start: 1.250,
            end: 2.100,
            text: "今晚月色真美,".to_string(),
            confidence: 0.88,
            lines: vec![],
        },
        // Single-frame 50ms background glitch interrupting the same subtitle!
        RawOcrCue {
            start: 2.110,
            end: 2.160,
            text: "|_.".to_string(),
            confidence: 0.42,
            lines: vec![],
        },
        // Main slice 2 with 1-char jitter / punctuation difference after the glitch
        RawOcrCue {
            start: 2.200,
            end: 3.600,
            text: "今晚月色真美。".to_string(),
            confidence: 0.96,
            lines: vec![],
        },
        // Short 4-char subtitle split into two slices with 1-char OCR jitter ("了" vs "子")
        RawOcrCue {
            start: 4.200,
            end: 5.400,
            text: "我知道了".to_string(),
            confidence: 0.94,
            lines: vec![],
        },
        RawOcrCue {
            start: 5.400,
            end: 6.100,
            text: "我知道子".to_string(),
            confidence: 0.70,
            lines: vec![],
        },
    ];

    let (srt, count) = finalize_cues_to_srt(cues, 0.85, 0.14, 0.45, false);
    assert_eq!(count, 2, "expected 2 unified cues, got SRT:\n{srt}");
    assert!(srt.contains("1\n00:00:01,000 --> 00:00:03,600\n今晚月色真美。"));
    assert!(srt.contains("2\n00:00:04,200 --> 00:00:06,100\n我知道了"));
}

#[test]
fn strips_stationary_corner_watermark_across_cues() {
    let mut cues = Vec::new();
    for i in 0..10 {
        cues.push(RawOcrCue {
            start: f64::from(i) * 2.0,
            end: f64::from(i) * 2.0 + 1.5,
            text: format!("CCTV-1\n第 {} 句完全不同的台词内容", i + 1),
            confidence: 0.9,
            lines: vec![
                OcrLineMetric {
                    text: "CCTV-1".to_string(),
                    x: 720.0,
                    y: 12.0,
                    width: 80.0,
                    height: 18.0,
                    word_count: 1,
                },
                OcrLineMetric {
                    text: format!("第 {} 句完全不同的台词内容", i + 1),
                    x: 240.0,
                    y: 64.0,
                    width: 320.0,
                    height: 28.0,
                    word_count: 5,
                },
            ],
        });
    }

    let merged = merge_and_filter_cues(cues, 0.88, 0.12, 0.25, true);
    assert_eq!(merged.len(), 10);
    assert!(merged.iter().all(|c| !c.text.contains("CCTV-1")));
    assert_eq!(merged[0].text, "第 1 句完全不同的台词内容");
}

#[test]
fn filters_isolated_numbers_and_question_mark_noise_without_merging_across_long_pauses() {
    assert!(!is_meaningful_subtitle("1?", 0.75, 0.52));
    assert!(!is_meaningful_subtitle("?7", 0.80, 0.52));
    assert!(!is_meaningful_subtitle("2", 0.78, 0.52));
    assert!(!is_meaningful_subtitle("???", 0.95, 0.52));
    assert!(is_meaningful_subtitle("什么？", 0.85, 0.52));

    // Mesh / basketball-net horizontal dash & cord lookalike rejection
    assert_eq!(clean_ocr_text("一"), "");
    assert_eq!(clean_ocr_text("一一"), "");
    assert_eq!(clean_ocr_text("ー"), "");
    assert_eq!(clean_ocr_text("---"), "");
    assert_eq!(clean_ocr_text("——\n抓紧回防！"), "抓紧回防！");
    assert!(!is_meaningful_subtitle("一", 0.96, 0.52));
    assert!(!is_meaningful_subtitle("一一", 0.95, 0.52));
    assert!(!is_meaningful_subtitle("ー", 0.95, 0.52));
    assert!(!is_meaningful_subtitle("十", 0.94, 0.52));
    assert!(!is_meaningful_subtitle("十十", 0.93, 0.52));
    assert!(!is_meaningful_subtitle("川", 0.92, 0.52));
    assert!(!is_meaningful_subtitle("二", 0.91, 0.52));
    assert!(!is_meaningful_subtitle("llll", 0.92, 0.52));
    assert!(!is_meaningful_subtitle("人人人", 0.90, 0.52));
    // Real dialogue containing "一", "ー", or reduplicated words must remain valid!
    assert!(is_meaningful_subtitle("——你要去哪？", 0.88, 0.52));
    assert!(is_meaningful_subtitle("等一下", 0.86, 0.52));
    assert!(is_meaningful_subtitle("ラーメン", 0.88, 0.52));
    assert!(is_meaningful_subtitle("哈哈哈", 0.85, 0.52));
    assert!(is_meaningful_subtitle("一、二、三", 0.92, 0.52));

    // Repeated short utterance separated by a real 0.9s silence must remain 2 distinct cues
    let cues = vec![
        RawOcrCue {
            start: 1.00,
            end: 1.80,
            text: "是吗".to_string(),
            confidence: 0.94,
            lines: vec![],
        },
        RawOcrCue {
            start: 2.70,
            end: 3.50,
            text: "是吗".to_string(),
            confidence: 0.95,
            lines: vec![],
        },
    ];
    let merged = merge_and_filter_cues(cues, 0.85, 0.16, 0.35, false);
    assert_eq!(merged.len(), 2);
    assert!((merged[0].end - 1.80).abs() < 1e-6);
    assert!((merged[1].start - 2.70).abs() < 1e-6);
}

