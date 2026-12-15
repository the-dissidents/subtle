use std::{path::Path, sync::OnceLock, time::Instant};

use log::{debug, info, warn};

use anyhow::{Context, Result, anyhow};
use ort::{
    environment::Environment,
    session::{
        Session,
        builder::{AutoDevicePolicy, GraphOptimizationLevel},
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Provider {
    /// Use the platform hardware provider when available, falling back to CPU.
    #[default]
    Auto,
    /// Force the CPU execution provider.
    Cpu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionOptions {
    pub intra_threads: usize,
    pub inter_threads: usize,
    pub provider: Provider,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            intra_threads: 1,
            inter_threads: 1,
            provider: Provider::Auto,
        }
    }
}

static ENVIRONMENT: OnceLock<Result<Environment, String>> = OnceLock::new();

fn environment() -> Result<Environment> {
    ENVIRONMENT
        .get_or_init(|| {
            ort::init()
                .with_name("subtle-ocr")
                .with_telemetry(false)
                .build()
                .map_err(|e| e.to_string())
        })
        .clone()
        .map_err(|e| anyhow!("failed to initialize ONNX Runtime: {e}"))
}

pub(crate) fn build_session(model_path: &Path, options: SessionOptions) -> Result<Session> {
    let env = environment()?;
    let use_hardware = options.provider == Provider::Auto;
    let provider = if use_hardware {
        hardware_provider_name()
    } else {
        "CPU"
    };
    info!(
        "ocr-core: loading ONNX model {} (provider={}, intra_threads={}, inter_threads={})",
        model_path.display(),
        provider,
        options.intra_threads,
        options.inter_threads
    );
    let started = Instant::now();
    match build_session_inner(&env, model_path, options, use_hardware) {
        Ok(session) => {
            info!(
                "ocr-core: loaded {} with {} in {:.1} ms",
                model_path.display(),
                provider,
                started.elapsed().as_secs_f64() * 1000.0
            );
            Ok(session)
        }
        Err(first_error) if use_hardware => {
            warn!(
                "ocr-core: provider {} failed to load {} ({first_error:#}); falling back to CPU",
                provider,
                model_path.display()
            );
            let fallback_started = Instant::now();
            let session = build_session_inner(&env, model_path, options, false)
                .with_context(|| {
                    format!(
                        "failed to load ONNX model {} after hardware provider fallback ({first_error})",
                        model_path.display()
                    )
                })?;
            info!(
                "ocr-core: loaded {} with CPU fallback in {:.1} ms",
                model_path.display(),
                fallback_started.elapsed().as_secs_f64() * 1000.0
            );
            Ok(session)
        }
        Err(error) => Err(error)
            .with_context(|| format!("failed to load ONNX model {}", model_path.display())),
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn hardware_provider_name() -> &'static str {
    "CoreML"
}

#[cfg(windows)]
fn hardware_provider_name() -> &'static str {
    "DirectML"
}

#[cfg(not(any(all(target_os = "macos", target_arch = "aarch64"), windows)))]
fn hardware_provider_name() -> &'static str {
    "CPU"
}

fn build_session_inner(
    env: &Environment,
    model_path: &Path,
    options: SessionOptions,
    use_hardware: bool,
) -> Result<Session> {
    let mut providers = Vec::with_capacity(2);

    if use_hardware {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            debug!(
                "ocr-core: registering CoreML execution provider (subgraphs enabled, compute_units=CPUAndNeuralEngine)"
            );
            providers.push(ort::ep::CoreML::default()
                .with_subgraphs(true)
                .with_compute_units(ort::ep::coreml::ComputeUnits::CPUAndNeuralEngine)
                .build());
        }
        #[cfg(windows)]
        {
            debug!("ocr-core: registering DirectML execution provider");
            providers.push(ort::ep::DirectML::default().build());
        }
    }

    providers.push(ort::ep::CPU::default().with_arena_allocator(false).build());

    let mut builder = Session::builder(env)
        .map_err(|e| anyhow!("创建 ONNX 会话构建器失败：{e}"))?
        .with_auto_device(AutoDevicePolicy::PreferCPU)
        .map_err(|e| anyhow!("设置 ONNX 设备选择策略失败：{e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| anyhow!("设置 ONNX 图优化失败：{e}"))?
        .with_intra_threads(options.intra_threads)
        .map_err(|e| anyhow!("设置 ONNX 线程数失败：{e}"))?
        .with_inter_threads(options.inter_threads)
        .map_err(|e| anyhow!("设置 ONNX inter 线程失败：{e}"))?
        .with_parallel_execution(false)
        .map_err(|e| anyhow!("设置 ONNX 执行模式失败：{e}"))?
        .with_memory_pattern(false)
        .map_err(|e| anyhow!("设置 ONNX 内存模式失败：{e}"))?
        .with_execution_providers(providers)
        .map_err(|e| anyhow!("注册 ExecutionProvider 失败：{e}"))?;

    let session = builder
        .commit_from_file(model_path)
        .map_err(|e| anyhow!("加载 ONNX 模型失败（{}）：{e}", model_path.display()))?;
    debug!(
        "ocr-core: ONNX session ready for {} (inputs={}, outputs={})",
        model_path.display(),
        session.inputs().len(),
        session.outputs().len()
    );
    Ok(session)
}
