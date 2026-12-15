//! PP-OCRv6 small model set and local download cache.

use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use fs2::FileExt;
use log::{debug, info};
use sha2::{Digest, Sha256};

const DET_URL: &str = "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.9.0/onnx/PP-OCRv6/det/PP-OCRv6_det_small.onnx";
const DET_SHA256: &str = "090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f";
const REC_URL: &str = "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/v3.9.0/onnx/PP-OCRv6/rec/PP-OCRv6_rec_small.onnx";
const REC_SHA256: &str = "6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884";
const DICT_URL: &str = "https://www.modelscope.cn/models/RapidAI/RapidOCR/resolve/master/paddle/PP-OCRv6/rec/PP-OCRv6_rec_small/ppocrv6_dict.txt";
const DICT_SHA256: &str = "b5f2bfe2bdd9448429e3e82b51c789775d9b42f2403d082b00662eb77e401c5d";

#[derive(Clone, Copy, Debug)]
pub struct ModelAsset {
    pub name: &'static str,
    pub filename: &'static str,
    url: &'static str,
    sha256: &'static str,
}

pub const DET_MODEL: ModelAsset = ModelAsset {
    name: "PP-OCRv6 small detection model",
    filename: "PP-OCRv6_det_small.onnx",
    url: DET_URL,
    sha256: DET_SHA256,
};

pub const REC_MODEL: ModelAsset = ModelAsset {
    name: "PP-OCRv6 small recognition model",
    filename: "PP-OCRv6_rec_small.onnx",
    url: REC_URL,
    sha256: REC_SHA256,
};

pub const REC_DICT: ModelAsset = ModelAsset {
    name: "PP-OCRv6 recognition dictionary",
    filename: "ppocrv6_dict.txt",
    url: DICT_URL,
    sha256: DICT_SHA256,
};

pub const MODEL_ASSETS: [ModelAsset; 3] = [DET_MODEL, REC_MODEL, REC_DICT];

#[derive(Clone, Debug)]
pub struct ModelPaths {
    pub det: PathBuf,
    pub rec: PathBuf,
    pub dict: PathBuf,
}

impl ModelPaths {
    #[must_use]
    pub fn from_cache(dir: &Path) -> Self {
        Self {
            det: dir.join(DET_MODEL.filename),
            rec: dir.join(REC_MODEL.filename),
            dict: dir.join(REC_DICT.filename),
        }
    }
}

/// Returns how many of the three PP-OCRv6 assets are missing from `dir`.
#[must_use]
pub fn missing_model_count(dir: &Path) -> usize {
    MODEL_ASSETS
        .iter()
        .filter(|asset| !dir.join(asset.filename).is_file())
        .count()
}

/// Ensures all PP-OCRv6 assets exist in `dir`, downloading and verifying missing files.
///
/// # Errors
///
/// Returns an error if the cache directory cannot be created, a cached asset fails
/// checksum verification, or a missing asset cannot be downloaded and installed.
pub fn ensure_models(dir: &Path) -> Result<ModelPaths> {
    fs::create_dir_all(dir)
        .with_context(|| format!("failed to create model cache {}", dir.display()))?;
    let missing = missing_model_count(dir);
    info!(
        "ocr-core: model cache {} (missing {}/{} assets)",
        dir.display(),
        missing,
        MODEL_ASSETS.len()
    );

    let mut lock = None;
    for asset in MODEL_ASSETS {
        let path = dir.join(asset.filename);
        if !path.exists() && lock.is_none() {
            let lock_path = dir.join(".subtle-ocr-model-cache.lock");
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_path)
                .with_context(|| {
                    format!("failed to open model cache lock {}", lock_path.display())
                })?;
            file.lock_exclusive()
                .with_context(|| format!("failed to lock model cache {}", dir.display()))?;
            lock = Some(file);
        }
        ensure_asset(asset, &path)?;
    }

    Ok(ModelPaths::from_cache(dir))
}

fn ensure_asset(asset: ModelAsset, path: &Path) -> Result<()> {
    match fs::metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file() {
                bail!("model asset path is not a file: {}", path.display());
            }
            verify_sha256(path, asset.sha256)?;
            debug!("ocr-core: using cached {} ({})", asset.name, path.display());
            return Ok(());
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e)
                .with_context(|| format!("failed to inspect model asset {}", path.display()));
        }
    }

    info!("ocr-core: downloading {} from {}", asset.name, asset.url);
    download_asset(asset, path).with_context(|| format!("failed to prepare {}", asset.name))?;
    info!("ocr-core: installed {} at {}", asset.name, path.display());
    Ok(())
}

fn part_path(path: &Path) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(".part");
    PathBuf::from(value)
}

fn download_asset(asset: ModelAsset, path: &Path) -> Result<()> {
    let part_path = part_path(path);
    if part_path.exists() {
        fs::remove_file(&part_path)
            .with_context(|| format!("failed to remove stale part file {}", part_path.display()))?;
    }

    let client = reqwest::blocking::Client::builder()
        .user_agent("Mozilla/5.0 subtle-ocr")
        .build()
        .context("failed to build HTTP client")?;
    let mut response = client
        .get(asset.url)
        .send()
        .with_context(|| format!("failed to download {} from {}", asset.name, asset.url))?
        .error_for_status()
        .with_context(|| format!("download returned an error for {}", asset.url))?;

    install_from_reader(asset, path, &mut response)
}

fn install_from_reader(asset: ModelAsset, path: &Path, reader: &mut impl Read) -> Result<()> {
    let part_path = part_path(path);
    if path.exists() {
        let _ = fs::remove_file(&part_path);
        bail!(
            "refusing to replace existing model file {} while installing {}",
            path.display(),
            asset.name
        );
    }

    let result = (|| -> Result<()> {
        if part_path.exists() {
            fs::remove_file(&part_path).with_context(|| {
                format!("failed to remove stale part file {}", part_path.display())
            })?;
        }
        let mut file = fs::File::create(&part_path)
            .with_context(|| format!("failed to create model part file {}", part_path.display()))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = reader
                .read(&mut buffer)
                .with_context(|| format!("failed to read response body for {}", asset.url))?;
            if read == 0 {
                break;
            }
            file.write_all(&buffer[..read]).with_context(|| {
                format!("failed to write model part file {}", part_path.display())
            })?;
            hasher.update(&buffer[..read]);
        }
        file.flush()
            .with_context(|| format!("failed to flush model part file {}", part_path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync model part file {}", part_path.display()))?;
        drop(file);

        let actual = format!("{:x}", hasher.finalize());
        if actual != asset.sha256 {
            bail!(
                "sha256 mismatch for {}: expected {}, got {}",
                path.display(),
                asset.sha256,
                actual
            );
        }

        if path.exists() {
            bail!(
                "refusing to replace model file {} created while {} was downloading",
                path.display(),
                asset.name
            );
        }
        fs::rename(&part_path, path)
            .with_context(|| format!("failed to install downloaded model {}", path.display()))?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&part_path);
    }
    result
}

fn verify_sha256(path: &Path, expected: &str) -> Result<()> {
    let mut file = fs::File::open(path)
        .with_context(|| format!("failed to open model file {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("failed to read model file {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let actual = format!("{:x}", hasher.finalize());
    if actual != expected {
        return Err(anyhow!(
            "sha256 mismatch for {}: expected {}, got {}",
            path.display(),
            expected,
            actual
        ));
    }
    Ok(())
}
