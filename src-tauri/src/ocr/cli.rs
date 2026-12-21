//! Developer-only command-line driver for the hard-sub OCR pipeline.
//!
//! Enabled in debug builds as `subtle-subtitles --ocr-cli <path> [options]` so detector,
//! anchor-probing, and cropping behavior can be inspected without launching the GUI. The
//! CLI calls the same `hardsub::*` functions used by the Tauri commands.

use std::path::PathBuf;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Instant;

use log::{LevelFilter, Log, Metadata, Record};
use tauri::ipc::{Channel, InvokeResponseBody};

use crate::ocr::{OcrAnchor, OcrCue, OcrEvent, OcrRoi, hardsub};

struct CliLogger;

impl Log for CliLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            eprintln!("[{}] {}", record.level(), record.args());
        }
    }

    fn flush(&self) {}
}

static CLI_LOGGER: CliLogger = CliLogger;

fn init_logging(verbose: bool) {
    let _ = log::set_logger(&CLI_LOGGER);
    log::set_max_level(if verbose {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    });
}

#[allow(clippy::struct_excessive_bools)]
struct Options {
    path: PathBuf,
    language: String,
    start_time: Option<f64>,
    end_time: Option<f64>,
    roi: OcrRoi,
    auto_detect_roi: bool,
    anchors: Vec<OcrAnchor>,
    sample_fps: f64,
    high_contrast: bool,
    similarity_threshold: f64,
    confidence_threshold: f32,
    detect_anchors_only: bool,
    show_boxes: bool,
    show_progress: bool,
    srt_out: Option<PathBuf>,
    json_out: Option<PathBuf>,
    verbose: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            path: PathBuf::new(),
            language: "auto".to_string(),
            start_time: None,
            end_time: None,
            roi: OcrRoi {
                x: 0.08,
                y: 0.78,
                width: 0.84,
                height: 0.18,
            },
            auto_detect_roi: true,
            anchors: Vec::new(),
            sample_fps: 3.0,
            high_contrast: false,
            similarity_threshold: 0.85,
            confidence_threshold: 0.9,
            detect_anchors_only: false,
            show_boxes: false,
            show_progress: false,
            srt_out: None,
            json_out: None,
            verbose: false,
        }
    }
}

fn parse_f64(value: Option<&String>, flag: &str) -> Result<f64, String> {
    value
        .ok_or_else(|| format!("missing value for {flag}"))?
        .parse::<f64>()
        .map_err(|_| format!("invalid number for {flag}"))
}

fn parse_args() -> Result<Option<Options>, String> {
    let mut args = std::env::args().skip(1);
    let Some(first) = args.next() else {
        return Ok(None);
    };
    if first != "--ocr-cli" {
        return Ok(None);
    }

    let mut opts = Options::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--start" => opts.start_time = Some(parse_f64(args.next().as_ref(), "--start")?),
            "--end" => opts.end_time = Some(parse_f64(args.next().as_ref(), "--end")?),
            "--lang" => {
                opts.language = args
                    .next()
                    .ok_or_else(|| "missing value for --lang".to_string())?;
            }
            "--roi" => {
                let value = args
                    .next()
                    .ok_or_else(|| "missing value for --roi".to_string())?;
                let parts: Vec<&str> = value.split(',').collect();
                if parts.len() != 4 {
                    return Err("--roi expects x,y,width,height".to_string());
                }
                let parse = |idx: usize, name: &str| {
                    parts[idx]
                        .parse::<f64>()
                        .map_err(|_| format!("invalid ROI {name}"))
                };
                opts.roi = OcrRoi {
                    x: parse(0, "x")?,
                    y: parse(1, "y")?,
                    width: parse(2, "width")?,
                    height: parse(3, "height")?,
                };
            }
            "--manual" => opts.auto_detect_roi = false,
            "--auto" => opts.auto_detect_roi = true,
            "--anchor" => {
                let value = args
                    .next()
                    .ok_or_else(|| "missing value for --anchor".to_string())?;
                let parts: Vec<&str> = value.split(',').collect();
                if parts.len() != 4 && parts.len() != 5 {
                    return Err("--anchor expects x,y,width,height[,hitCount]".to_string());
                }
                let parse = |idx: usize, name: &str| {
                    parts[idx]
                        .parse::<f64>()
                        .map_err(|_| format!("invalid anchor {name}"))
                };
                let hit_count = if parts.len() == 5 {
                    parts[4]
                        .parse::<usize>()
                        .map_err(|_| "invalid anchor hitCount".to_string())?
                } else {
                    0
                };
                opts.anchors.push(OcrAnchor {
                    x: parse(0, "x")?,
                    y: parse(1, "y")?,
                    width: parse(2, "width")?,
                    height: parse(3, "height")?,
                    hit_count,
                });
            }
            "--fps" => opts.sample_fps = parse_f64(args.next().as_ref(), "--fps")?,
            "--confidence" => {
                opts.confidence_threshold = parse_f64(args.next().as_ref(), "--confidence")? as f32;
            }
            "--similarity" => {
                opts.similarity_threshold = parse_f64(args.next().as_ref(), "--similarity")?;
            }
            "--high-contrast" => opts.high_contrast = true,
            "--detect-anchors" => opts.detect_anchors_only = true,
            "--boxes" => opts.show_boxes = true,
            "--progress" => opts.show_progress = true,
            "--srt-out" => {
                opts.srt_out = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "missing value for --srt-out".to_string())?,
                ));
            }
            "--json-out" => {
                opts.json_out = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "missing value for --json-out".to_string())?,
                ));
            }
            "--verbose" => opts.verbose = true,
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option {other}"));
            }
            path => {
                if !opts.path.as_os_str().is_empty() {
                    return Err(format!("unexpected extra positional argument {path}"));
                }
                opts.path = PathBuf::from(path);
            }
        }
    }
    if opts.path.as_os_str().is_empty() {
        return Err("missing media path".to_string());
    }
    Ok(Some(opts))
}

fn print_help() {
    println!(
        "Usage: subtle-subtitles --ocr-cli <video> [options]\n\
         \n\
         Options:\n\
           --start <sec>        Scan start time\n\
           --end <sec>          Scan end time\n\
           --lang <tag>         OCR language tag (default: auto)\n\
           --roi x,y,w,h        Manual ROI for tracking/fallback (default: 0.08,0.78,0.84,0.18)\n\
           --manual             Disable automatic anchor detection\n\
           --auto               Enable automatic anchor detection (default)\n\
           --anchor x,y,w,h[,n] Preset anchor (repeatable); skips probing\n\
           --fps <n>            Coarse sampling rate (default: 3)\n\
           --confidence <0..1>  Hard-sub confidence threshold (default: 0.9)\n\
           --similarity <0..1>  Track similarity threshold (default: 0.85)\n\
           --high-contrast      Enable high-contrast ROI extraction\n\
           --detect-anchors     Run only Stage 1 anchor probing and print anchors\n\
           --boxes              Print DetectedBoxes events\n\
           --progress           Print progress events\n\
           --srt-out <file>     Write final SRT to a file instead of stdout\n\
           --json-out <file>    Write raw OcrCue JSON to a file\n\
           --verbose            Print debug logs (frame OCR blocks, timings)\n"
    );
}

fn print_event_json(json: &str, show_boxes: bool, show_progress: bool) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        eprintln!("event: {json}");
        return;
    };
    let event = value.get("event").and_then(|v| v.as_str()).unwrap_or("?");
    let data = value.get("data").unwrap_or(&serde_json::Value::Null);
    match event {
        "detectedBoxes" => {
            if show_boxes {
                let time = data
                    .get("time")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.0);
                eprintln!("boxes t={time:.3} {data}");
            }
        }
        "progress" => {
            if show_progress {
                eprintln!("progress {data}");
            }
        }
        "completed" | "cancelled" => {
            let cues = data
                .get("cues")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len);
            eprintln!("{event} cues={cues}");
        }
        _ => eprintln!("{event} {data}"),
    }
}

#[derive(Clone, Debug)]
struct CliFinalCue {
    start: f64,
    end: f64,
    text: String,
}

fn normalized_ocr_key(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn cue_text_and_confidence(cue: &OcrCue) -> (String, f32) {
    let mut lines = Vec::new();
    let mut weighted_sum = 0.0f32;
    let mut weight_total = 0.0f32;
    for rect in &cue.rects {
        let text = rect.text.trim();
        if text.is_empty() {
            continue;
        }
        let weight = text.chars().count().max(1) as f32;
        weighted_sum += rect.confidence * weight;
        weight_total += weight;
        lines.push(text);
    }
    let confidence = if weight_total > 0.0 {
        weighted_sum / weight_total
    } else {
        0.0
    };
    (lines.join("\n"), confidence)
}

/// Test-only simulation of frontend OCR post-processing: filter, merge adjacent equivalent cues,
/// and resolve per-track overlaps.
fn merge_and_filter_track(cues: &[OcrCue], min_confidence: f32) -> Vec<CliFinalCue> {
    let mut sorted: Vec<&OcrCue> = cues.iter().collect();
    sorted.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut out: Vec<CliFinalCue> = Vec::new();
    for raw in sorted {
        let (text, confidence) = cue_text_and_confidence(raw);
        if text.is_empty()
            || !raw.start.is_finite()
            || !raw.end.is_finite()
            || !confidence.is_finite()
            || confidence < min_confidence
        {
            continue;
        }
        let mut start = raw.start.max(0.0);
        let end = raw.end.max(start);
        if end <= start {
            continue;
        }
        if let Some(prev) = out.last_mut()
            && start <= prev.end + 0.5
            && normalized_ocr_key(&prev.text) == normalized_ocr_key(&text)
        {
            prev.end = prev.end.max(end);
            if text.chars().count() > prev.text.chars().count() {
                prev.text = text;
            }
            continue;
        }
        if let Some(prev) = out.last()
            && start < prev.end
        {
            start = prev.end;
        }
        if end > start {
            out.push(CliFinalCue { start, end, text });
        }
    }
    out
}

fn combine_tracks(cues: &[OcrCue], min_confidence: f32) -> Vec<CliFinalCue> {
    let max_track = cues.iter().map(|c| c.track).max().unwrap_or(0);
    let mut tracks: Vec<Vec<CliFinalCue>> = (0..=max_track)
        .map(|track| {
            let track_cues: Vec<OcrCue> = cues
                .iter()
                .filter(|cue| cue.track == track)
                .cloned()
                .collect();
            merge_and_filter_track(&track_cues, min_confidence)
        })
        .collect();
    if tracks.is_empty() {
        return Vec::new();
    }
    if tracks.len() == 1 {
        return tracks.pop().unwrap();
    }
    let top_track = std::mem::take(&mut tracks[0]);
    let bot_track = std::mem::take(&mut tracks[1]);
    let mut used_bot = vec![false; bot_track.len()];
    let mut combined: Vec<CliFinalCue> = Vec::with_capacity(top_track.len() + bot_track.len());
    for top in top_track {
        let top_dur = (top.end - top.start).max(0.04);
        let mut matched_bi: Option<usize> = None;
        for (bi, bot) in bot_track.iter().enumerate() {
            if used_bot[bi] {
                continue;
            }
            let overlap = (top.end.min(bot.end) - top.start.max(bot.start)).max(0.0);
            let bot_dur = (bot.end - bot.start).max(0.04);
            let min_dur = top_dur.min(bot_dur);
            let max_dur = top_dur.max(bot_dur);
            let tolerance = 0.65_f64.max(max_dur * 0.30);
            if overlap >= min_dur * 0.55
                && (top.start - bot.start).abs() <= tolerance
                && (top.end - bot.end).abs() <= tolerance
            {
                matched_bi = Some(bi);
                break;
            }
        }
        if let Some(bi) = matched_bi {
            used_bot[bi] = true;
            let bot = &bot_track[bi];
            let text = if top.text == bot.text {
                top.text
            } else {
                format!("{}\n{}", top.text, bot.text)
            };
            combined.push(CliFinalCue {
                start: top.start.min(bot.start),
                end: top.end.max(bot.end),
                text,
            });
        } else {
            combined.push(top);
        }
    }
    for (bi, bot) in bot_track.into_iter().enumerate() {
        if !used_bot[bi] {
            combined.push(bot);
        }
    }
    combined.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut clean: Vec<CliFinalCue> = Vec::with_capacity(combined.len());
    for item in combined {
        let mut start = item.start;
        if let Some(prev) = clean.last_mut()
            && start < prev.end
        {
            let mid = 0.5 * (prev.end + start);
            if mid > prev.start + 0.04 && item.end > mid + 0.04 {
                prev.end = mid;
                start = mid;
            } else {
                start = prev.end;
            }
        }
        if item.end > start + 0.03 {
            clean.push(CliFinalCue {
                start,
                end: item.end,
                text: item.text,
            });
        }
    }
    clean
}

fn format_srt_timestamp(seconds: f64) -> String {
    let total_ms = (seconds.max(0.0) * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let total_sec = total_ms / 1000;
    let s = total_sec % 60;
    let total_min = total_sec / 60;
    let m = total_min % 60;
    let h = total_min / 60;
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

fn format_srt(cues: &[CliFinalCue]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(cues.len() * 64);
    for (idx, cue) in cues.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n\n");
        }
        let _ = write!(
            out,
            "{}\n{} --> {}\n{}",
            idx + 1,
            format_srt_timestamp(cue.start),
            format_srt_timestamp(cue.end),
            cue.text
        );
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn run(opts: Options) -> Result<(), String> {
    let started = Instant::now();
    let cancel: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));

    if opts.detect_anchors_only {
        let show_progress = opts.show_progress;
        let channel: Channel<OcrEvent> = Channel::new(move |body| {
            if let InvokeResponseBody::Json(json) = body {
                print_event_json(&json, false, show_progress);
            }
            Ok(())
        });
        let mut session = crate::ocr::engine::OcrSession::create(&opts.language, |msg| {
            let _ = channel.send(OcrEvent::Notice { message: msg });
        })?;
        let anchors = hardsub::probe_subtitle_anchors(
            &opts.path,
            -1,
            opts.start_time,
            opts.end_time,
            &mut session,
            &cancel,
            Some(&channel),
        )?;
        eprintln!(
            "anchors={} elapsed={:.2}s",
            anchors.len(),
            started.elapsed().as_secs_f64()
        );
        println!("{}", serde_json::to_string_pretty(&anchors).unwrap());
        return Ok(());
    }

    let show_boxes = opts.show_boxes;
    let show_progress = opts.show_progress;
    let channel: Channel<OcrEvent> = Channel::new(move |body| {
        if let InvokeResponseBody::Json(json) = body {
            print_event_json(&json, show_boxes, show_progress);
        }
        Ok(())
    });

    let anchors = if !opts.anchors.is_empty() {
        opts.anchors.clone()
    } else if opts.auto_detect_roi {
        let mut session = crate::ocr::engine::OcrSession::create(&opts.language, |_| {})?;
        let probed = hardsub::probe_subtitle_anchors(
            &opts.path,
            -1,
            opts.start_time,
            opts.end_time,
            &mut session,
            &cancel,
            None,
        )?;
        if probed.is_empty() {
            vec![OcrAnchor {
                x: opts.roi.x,
                y: opts.roi.y,
                width: opts.roi.width,
                height: opts.roi.height,
                hit_count: 0,
            }]
        } else {
            probed
        }
    } else {
        vec![OcrAnchor {
            x: opts.roi.x,
            y: opts.roi.y,
            width: opts.roi.width,
            height: opts.roi.height,
            hit_count: 0,
        }]
    };

    let result = hardsub::run_hardsub_ocr(
        &opts.path,
        -1,
        &anchors,
        opts.sample_fps,
        opts.high_contrast,
        &opts.language,
        opts.similarity_threshold,
        opts.confidence_threshold,
        opts.start_time,
        opts.end_time,
        &cancel,
        &channel,
    )?;

    let elapsed = started.elapsed().as_secs_f64();
    match result {
        Some(cues) => {
            if let Some(path) = &opts.json_out {
                let json = serde_json::to_string_pretty(&cues)
                    .map_err(|e| format!("failed to serialize raw cues: {e}"))?;
                std::fs::write(path, json)
                    .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
                eprintln!("wrote raw cues {}", path.display());
            }
            let final_cues = combine_tracks(&cues, opts.confidence_threshold);
            let srt = format_srt(&final_cues);
            eprintln!("done cues={} elapsed={elapsed:.2}s", final_cues.len());
            if let Some(path) = &opts.srt_out {
                std::fs::write(path, &srt)
                    .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
                eprintln!("wrote {}", path.display());
            } else {
                println!("{srt}");
            }
        }
        None => {
            eprintln!("cancelled after {elapsed:.2}s");
        }
    }
    Ok(())
}

/// Returns `true` when the process was launched with `--ocr-cli`.
pub fn try_run() -> bool {
    let matches = std::env::args().nth(1).as_deref() == Some("--ocr-cli");
    if !matches {
        return false;
    }
    let code = match parse_args() {
        Ok(Some(opts)) => {
            init_logging(opts.verbose);
            match run(opts) {
                Ok(()) => 0,
                Err(err) => {
                    eprintln!("error: {err}");
                    1
                }
            }
        }
        Ok(None) => 0,
        Err(err) => {
            eprintln!("error: {err}");
            print_help();
            2
        }
    };
    std::process::exit(code);
}
