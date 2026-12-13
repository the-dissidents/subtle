//! Local, opt-in WhisperX environment. Only bundled manifests select executable downloads.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::ipc::Channel;

#[derive(Deserialize, Serialize)]
struct File {
    path: String,
    size: u64,
    url: String,
    sha: String,
}

fn root() -> Result<PathBuf, String> {
    Ok(dirs::data_local_dir()
        .ok_or("installError")?
        .join("com.haha.subtle")
        .join("whisperx-3.8.6-v1"))
}

fn manifest(language: &str) -> Result<Vec<File>, String> {
    let runtime = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => include_str!("windows.json"),
        ("macos", "aarch64") => include_str!("mac.json"),
        _ => return Err("platform".into()),
    };
    let alignment = match language {
        "en" => include_str!("en.json"),
        "fr" => include_str!("fr.json"),
        "zh" => include_str!("zh.json"),
        "ja" => include_str!("ja.json"),
        _ => return Err("language".into()),
    };
    let mut files = Vec::new();
    for data in [
        runtime,
        include_str!("asr.json"),
        include_str!("dia.json"),
        alignment,
    ] {
        files.extend(serde_json::from_str::<Vec<File>>(data).map_err(|_| "manifest")?);
    }
    Ok(files)
}

fn interpreter(dir: &Path) -> PathBuf {
    dir.join(if cfg!(windows) {
        "python/python.exe"
    } else {
        "python/bin/python3"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_downloads_have_unique_paths_and_pinned_hashes() {
        for source in [include_str!("windows.json"), include_str!("mac.json")] {
            let files: Vec<File> = serde_json::from_str(source).unwrap();
            let mut paths = std::collections::HashSet::new();
            assert_eq!(files[0].path, "runtime.tar.gz");
            for file in files {
                assert!(paths.insert(file.path));
                assert_eq!(file.sha.len(), 64);
                assert!(file.url.starts_with("https://") && file.size > 0);
            }
        }
    }
}

fn prepared(dir: &Path) -> bool {
    dir.join("ready").exists() && interpreter(dir).is_file()
}

// Keep the CPU environment usable while the optional CUDA wheels are installed.
fn required(dir: &Path, language: &str, gpu: bool) -> Result<Vec<File>, String> {
    let mut files = manifest(language)?;
    if prepared(dir) {
        files.retain(|f| !f.path.starts_with("wheels/") && f.path != "runtime.tar.gz");
    }
    if gpu && !dir.join("cuda/ready").is_file() {
        files.extend(
            serde_json::from_str::<Vec<File>>(include_str!("cuda.json")).map_err(|_| "manifest")?,
        );
    }
    Ok(files)
}

fn nvidia_device() -> Option<&'static str> {
    static DEVICE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    DEVICE
        .get_or_init(|| {
            if !cfg!(windows) {
                return None;
            }
            let output = command("nvidia-smi.exe")
                .args(["--query-gpu=name", "--format=csv,noheader"])
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let names = String::from_utf8_lossy(&output.stdout);
            names
                .lines()
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .as_deref()
}

#[tauri::command]
pub async fn speech_plan(language: String, gpu: bool) -> Result<Value, String> {
    let device = tauri::async_runtime::spawn_blocking(nvidia_device)
        .await
        .unwrap_or(None);
    let available = device.is_some();
    let dir = root()?;
    let mut bytes = 0;
    let mut auth = false;
    for file in required(&dir, &language, gpu && available)? {
        if fs::metadata(dir.join(&file.path)).map(|m| m.len()).ok() != Some(file.size) {
            bytes += file.size;
            auth |= file.path.starts_with("dia/");
        }
    }
    Ok(json!({"bytes":bytes,"auth":auth,"available":available,"device":device}))
}

// Only one writer may prepare or use the versioned environment at a time.
static BUSY: Mutex<()> = Mutex::new(());
static ACTIVE: Mutex<Option<Child>> = Mutex::new(None);
static CANCELLED: AtomicBool = AtomicBool::new(false);

#[tauri::command]
pub fn speech_cancel() {
    CANCELLED.store(true, Ordering::Release);
    if let Some(child) = ACTIVE.lock().unwrap().as_mut() {
        let _ = child.kill();
    }
}

fn command(name: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(name);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}

fn execute(
    mut cmd: Command,
    input: Option<Value>,
    channel: &Channel<Value>,
) -> Result<String, String> {
    let mut active = ACTIVE.lock().unwrap();
    if CANCELLED.load(Ordering::Acquire) {
        return Err("cancelled".into());
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "installError")?;
    let stdout = child.stdout.take().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    *active = Some(child);
    drop(active);
    if let Some(data) = input {
        let _ = stdin.write_all(data.to_string().as_bytes());
    }
    drop(stdin);
    let mut result = None;
    let mut stage = "installError".to_string();
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(srt) = event["srt"].as_str() {
            result = Some(srt.to_owned());
        } else if let Some(name) = event["stage"].as_str() {
            stage = name.to_owned();
            let _ = channel.send(event);
        }
    }
    let mut child = ACTIVE.lock().unwrap().take().unwrap();
    if !child.wait().map_err(|_| "installError")?.success() {
        return Err(stage);
    }
    Ok(result.unwrap_or_default())
}

#[derive(Deserialize, Serialize)]
pub struct Job {
    gpu: bool,
    half: bool,
    media: String,
    language: String,
    track: usize,
    start: f64,
    end: f64,
    offset: f64,
    token: String,
}

fn run(job: Job, channel: Channel<Value>) -> Result<String, String> {
    let _guard = BUSY.try_lock().map_err(|_| "busy")?;
    CANCELLED.store(false, Ordering::Release);
    let dir = root()?;
    if job.gpu && nvidia_device().is_none() {
        return Err("cudaError".into());
    }
    let items = required(&dir, &job.language, job.gpu)?;
    if !Path::new(&job.media).is_file() || job.end <= job.start {
        return Err("decode".into());
    }
    fs::create_dir_all(&dir).map_err(|_| "installError")?;
    if !prepared(&dir) {
        let _ = fs::remove_file(dir.join("ready"));
        let archive = &items[0];
        let target = dir.join(&archive.path);
        let verified = || {
            fs::read(&target).is_ok_and(|data| format!("{:x}", Sha256::digest(data)) == archive.sha)
        };
        if !verified() {
            let mut curl = command("curl");
            curl.args(["-fsSL", "--retry", "2", "--connect-timeout", "20", "-o"])
                .arg(&target)
                .arg(&archive.url);
            execute(curl, None, &channel).map_err(|_| "network")?;
            if !verified() {
                return Err("checksum".into());
            }
        }
        let mut tar = command("tar");
        tar.current_dir(&dir).arg("-xf").arg(target);
        execute(tar, None, &channel)?;
    }

    // Credentials travel over stdin only. Keep model libraries offline after preparation.
    let mut request = json!(job);
    request["items"] = json!(items);
    let mut python = command(interpreter(&dir));
    python
        .current_dir(&dir)
        .env("HF_HUB_OFFLINE", "1")
        .env("PYANNOTE_METRICS_ENABLED", "0")
        // Reuse bytecode in the private runtime across jobs. Recompiling the
        // entire Torch/WhisperX import tree penalizes short clips in particular.
        .args([
            "-I",
            "-c",
            concat!(
                include_str!("transcribe.py"),
                "\n",
                include_str!("install.py")
            ),
        ]);
    execute(python, Some(request), &channel)
}

#[tauri::command]
pub async fn speech_run(job: Job, channel: Channel<Value>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || run(job, channel))
        .await
        .map_err(|_| "installError")?
}
