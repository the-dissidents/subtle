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

use crate::ocr::{OcrAnchor, OcrEvent, OcrRoi, hardsub};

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
    verbose: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            path: PathBuf::new(),
            language: "multi".to_string(),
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
           --lang <tag>         OCR language tag (default: multi)\n\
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
                .get("cueCount")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            eprintln!("{event} cues={cues}");
        }
        _ => eprintln!("{event} {data}"),
    }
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

    let result = hardsub::run_hardsub_ocr(
        &opts.path,
        -1,
        &opts.roi,
        opts.auto_detect_roi,
        &opts.anchors,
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
        Some((srt, cues)) => {
            eprintln!("done cues={cues} elapsed={elapsed:.2}s");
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
