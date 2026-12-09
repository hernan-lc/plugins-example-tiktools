//! Model file management and the ONNX inference session.
//!
//! Downloads are pinned by trusted size and sha256, exactly like the tts
//! plugin: the model is data, but it is still executable inference input, so
//! every byte is verified before the file is finalized.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use ndarray::{Array1, Array2};
use ort::ep::ExecutionProviderDispatch;
use ort::value::Tensor;
use sha2::{Digest, Sha256};

pub const HF_REPO: &str = "onnx-community/d1-omni-600M-ONNX";
pub const HF_REVISION: &str = "main";

pub struct ModelFile {
    pub name: &'static str,
    pub url_path: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// The text-only composed graph (embedding + trunk + decision head), its
/// external weight data and the shared LFM2 tokenizer. Vision/audio encoders
/// are never needed for chat moderation.
pub const MODEL_FILES: &[ModelFile] = &[
    ModelFile {
        name: "model_quantized.onnx",
        url_path: "onnx/model_quantized.onnx",
        size: 445_782,
        sha256: "e7b2d045b2efcdc38b9595aa5f00ec2c08098f997f136837c97ecad129834d74",
    },
    ModelFile {
        name: "model_quantized.onnx_data",
        url_path: "onnx/model_quantized.onnx_data",
        size: 405_883_392,
        sha256: "9b84acb248daac2299df481240f5e6d2cd2f763aa1b8ccf73e7200848fab60da",
    },
    ModelFile {
        name: "tokenizer.json",
        url_path: "tokenizer.json",
        size: 4_733_371,
        sha256: "1efc3a6609abf6b63b1f47188d139f3b59973a6a434dffe970a7261a51ed2711",
    },
];

pub fn model_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("models").join("d1-omni-600m")
}

pub fn model_present(dir: &Path) -> bool {
    MODEL_FILES.iter().all(|file| {
        dir.join(file.name)
            .metadata()
            .is_ok_and(|meta| meta.len() == file.size)
    })
}

fn hex_digest(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Downloads one pinned file with byte progress callbacks, verifying size
/// and sha256 before renaming into place. Existing verified files skip.
pub fn download_model_file(
    client: &reqwest::blocking::Client,
    dir: &Path,
    file: &ModelFile,
    mut on_bytes: impl FnMut(u64),
) -> Result<bool> {
    let destination = dir.join(file.name);
    if destination
        .metadata()
        .is_ok_and(|meta| meta.len() == file.size)
    {
        return Ok(false);
    }
    fs::create_dir_all(dir)?;
    let temporary = dir.join(format!("{}.download", file.name));
    let url = format!(
        "https://huggingface.co/{HF_REPO}/resolve/{HF_REVISION}/{}",
        file.url_path
    );
    let response = client
        .get(&url)
        .send()
        .and_then(|response| response.error_for_status())
        .with_context(|| format!("could not download {}", file.name))?;
    let mut writer = fs::File::create(&temporary)
        .with_context(|| format!("could not create {}", temporary.display()))?;
    let mut limited = response.take(file.size.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut written = 0_u64;
    let mut buffer = [0_u8; 128 * 1024];
    let result = loop {
        match limited.read(&mut buffer) {
            Ok(0) => break Ok(()),
            Ok(read) => {
                use std::io::Write;
                if let Err(error) = writer.write_all(&buffer[..read]) {
                    break Err(anyhow!(error));
                }
                hasher.update(&buffer[..read]);
                written += read as u64;
                on_bytes(written);
            }
            Err(error) => break Err(anyhow!(error)),
        }
    };
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error).with_context(|| format!("download of {} failed", file.name));
    }
    if written != file.size {
        let _ = fs::remove_file(&temporary);
        return Err(anyhow!(
            "download size {written} does not match trusted size {} for {}",
            file.size,
            file.name
        ));
    }
    let digest = hex_digest(&hasher.finalize());
    if !digest.eq_ignore_ascii_case(file.sha256) {
        let _ = fs::remove_file(&temporary);
        return Err(anyhow!("hash mismatch for downloaded {}", file.name));
    }
    fs::rename(&temporary, &destination)
        .with_context(|| format!("could not finalize {}", destination.display()))?;
    Ok(true)
}

/// The process-wide ONNX Runtime environment. `ort` 2.x requires every
/// session builder to borrow an explicit environment, so it is created once
/// here and shared by all sessions.
fn environment() -> Result<ort::environment::Environment> {
    static ENVIRONMENT: std::sync::OnceLock<Result<ort::environment::Environment, String>> =
        std::sync::OnceLock::new();
    ENVIRONMENT
        .get_or_init(|| ort::init().build().map_err(|error| error.to_string()))
        .clone()
        .map_err(|error| anyhow!("ONNX Runtime initialization failed: {error}"))
}

/// Whether a `TIKTOOLS_MODERATION_EP` value forces CPU-only inference,
/// following the TTS plugin's `TIKTOOLS_TTS_EP=cpu` escape hatch.
fn moderation_ep_forced_cpu(value: Option<&str>) -> bool {
    value.is_some_and(|value| value.eq_ignore_ascii_case("cpu"))
}

fn force_cpu() -> bool {
    moderation_ep_forced_cpu(std::env::var("TIKTOOLS_MODERATION_EP").ok().as_deref())
}

/// Dawn storage/uniform/query-resolve/default buffer cache mode.
/// `TIKTOOLS_MODERATION_WEBGPU_BUFFER_CACHE=disabled|lazy|simple|bucket`
/// overrides the default; anything else (including unset) keeps `Bucket`,
/// the TTS plugin's default. The mode stays tunable because buffer-cache
/// behaviour varies with driver and graph shape, so a bad driver can be
/// worked around without a rebuild.
fn buffer_cache_mode_for(value: &str) -> ort::ep::webgpu::BufferCacheMode {
    use ort::ep::webgpu::BufferCacheMode;
    match value.to_ascii_lowercase().as_str() {
        "disabled" | "off" => BufferCacheMode::Disabled,
        "lazy" | "lazyrelease" => BufferCacheMode::LazyRelease,
        "simple" => BufferCacheMode::Simple,
        _ => BufferCacheMode::Bucket,
    }
}

/// The WebGPU execution provider, with `error_on_failure` so an unusable GPU
/// is detected at registration instead of silently committing a CPU session
/// mislabeled as GPU. Linux pins Dawn to Vulkan and Windows to D3D12 (the
/// TTS backend selection); other platforms leave Dawn's default/auto choice.
fn webgpu_execution_provider() -> ExecutionProviderDispatch {
    use ort::ep::{webgpu::DawnBackendType, WebGPU};
    let cache = buffer_cache_mode_for(
        &std::env::var("TIKTOOLS_MODERATION_WEBGPU_BUFFER_CACHE").unwrap_or_default(),
    );
    let ep = WebGPU::default()
        .with_storage_buffer_cache_mode(cache)
        .with_uniform_buffer_cache_mode(cache)
        .with_query_resolve_buffer_cache_mode(cache)
        .with_default_buffer_cache_mode(cache);
    #[cfg(target_os = "linux")]
    let ep = ep.with_dawn_backend_type(DawnBackendType::Vulkan);
    #[cfg(target_os = "windows")]
    let ep = ep.with_dawn_backend_type(DawnBackendType::D3D12);
    ep.build().error_on_failure()
}

/// The q8 decision graph: token ids in, one logit per option out. WebGPU is
/// preferred when the host exposes a usable GPU: it keeps the CPU free for the
/// live pipeline and is several times faster for this transformer. CPU remains
/// the portability fallback — forced with `TIKTOOLS_MODERATION_EP=cpu`, used
/// when the execution provider cannot register, and retried once with a clean
/// CPU session when the GPU-backed session cannot commit. Only one session is
/// ever kept alive. No process-wide GPU lock (unlike TTS) is needed here: this
/// plugin owns a single session and every call is already serialized.
pub struct DecisionSession {
    session: ort::session::Session,
}

impl DecisionSession {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("model_quantized.onnx");
        let environment = environment()?;
        if force_cpu() {
            eprintln!("moderation: TIKTOOLS_MODERATION_EP=cpu; ONNX session on CPU");
            let session = ort::session::Session::builder(&environment)?
                .commit_from_file(&path)
                .with_context(|| {
                    format!(
                        "could not load ONNX session {} on CPU (TIKTOOLS_MODERATION_EP=cpu)",
                        path.display()
                    )
                })?;
            return Ok(Self { session });
        }
        let builder = ort::session::Session::builder(&environment)?;
        let session = match builder.with_execution_providers([webgpu_execution_provider()]) {
            Ok(mut gpu_builder) => match gpu_builder.commit_from_file(&path) {
                Ok(session) => {
                    eprintln!("moderation: ONNX session loaded on WebGPU");
                    session
                }
                Err(gpu_error) => {
                    eprintln!("moderation: WebGPU session failed ({gpu_error}); retrying on CPU");
                    let mut cpu_builder = ort::session::Session::builder(&environment)?;
                    match cpu_builder.commit_from_file(&path) {
                        Ok(session) => session,
                        Err(cpu_error) => {
                            return Err(anyhow!(
                                "could not load ONNX session {} with WebGPU ({gpu_error}) or CPU ({cpu_error})",
                                path.display()
                            ));
                        }
                    }
                }
            },
            Err(error) => {
                // `error_on_failure` makes registration failures visible here
                // instead of silently producing a CPU session. The recovered
                // builder carries no execution providers, so it commits on CPU.
                let setup_error = error.to_string();
                eprintln!(
                    "moderation: WebGPU execution provider setup failed ({setup_error}); falling back to CPU"
                );
                let mut cpu_builder = error.recover();
                match cpu_builder.commit_from_file(&path) {
                    Ok(session) => session,
                    Err(cpu_error) => {
                        return Err(anyhow!(
                            "could not load ONNX session {} with WebGPU setup ({setup_error}) or CPU ({cpu_error})",
                            path.display()
                        ));
                    }
                }
            }
        };
        Ok(Self { session })
    }

    /// Runs one choice question: one sequence, one marker per option.
    /// Returns the raw logits in option order.
    pub fn choice_logits(&mut self, ids: &[i64], markers: &[i64], qtype: i64) -> Result<Vec<f32>> {
        let length = ids.len();
        let options = markers.len();
        let input_ids = Array2::from_shape_vec((1, length), ids.to_vec())?;
        let attention_mask = Array2::from_elem((1, length), 1_i64);
        let prefix_len = Array1::from_elem(1, 0_i64);
        let marker_pos = Array2::from_shape_vec((1, options), markers.to_vec())?;
        let marker_mask = Array2::from_elem((1, options), 1_i64);
        let qtype_arr = Array1::from_elem(1, qtype);
        let outputs = self.session.run(ort::inputs![
            "input_ids" => Tensor::from_array(input_ids)?,
            "attention_mask" => Tensor::from_array(attention_mask)?,
            "prefix_len" => Tensor::from_array(prefix_len)?,
            "marker_pos" => Tensor::from_array(marker_pos)?,
            "marker_mask" => Tensor::from_array(marker_mask)?,
            "qtype" => Tensor::from_array(qtype_arr)?,
        ])?;
        let (shape, data) = outputs["logits"].try_extract_tensor::<f32>()?;
        if shape.len() != 2 || shape[1] as usize != options {
            return Err(anyhow!(
                "unexpected logits shape {shape:?} for {options} options"
            ));
        }
        Ok(data.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_escape_hatch_parsing() {
        assert!(moderation_ep_forced_cpu(Some("cpu")));
        assert!(moderation_ep_forced_cpu(Some("CPU")));
        assert!(!moderation_ep_forced_cpu(Some("webgpu")));
        assert!(!moderation_ep_forced_cpu(Some("")));
        assert!(!moderation_ep_forced_cpu(None));
    }

    #[test]
    fn buffer_cache_mode_parsing_defaults_to_bucket() {
        assert_eq!(buffer_cache_mode_for("").to_string(), "bucket");
        assert_eq!(buffer_cache_mode_for("bucket").to_string(), "bucket");
        assert_eq!(buffer_cache_mode_for("unknown").to_string(), "bucket");
        assert_eq!(buffer_cache_mode_for("disabled").to_string(), "disabled");
        assert_eq!(buffer_cache_mode_for("OFF").to_string(), "disabled");
        assert_eq!(buffer_cache_mode_for("lazy").to_string(), "lazyRelease");
        assert_eq!(
            buffer_cache_mode_for("lazyRelease").to_string(),
            "lazyRelease"
        );
        assert_eq!(buffer_cache_mode_for("simple").to_string(), "simple");
    }

    #[test]
    fn webgpu_registration_is_detected_or_recovered() {
        // Registration must never panic or corrupt the builder (same contract
        // as the TTS plugin test): on a machine with a usable GPU the EP
        // registers, elsewhere `error_on_failure` surfaces the failure and
        // the recovered builder still commits on CPU.
        let environment = environment().expect("ort environment");
        let builder = ort::session::Session::builder(&environment).expect("session builder");
        match builder.with_execution_providers([webgpu_execution_provider()]) {
            Ok(_) => eprintln!("moderation webgpu ep registered: true"),
            Err(error) => {
                eprintln!("moderation webgpu ep registered: false ({error})");
                let _recovered = error.recover();
            }
        }
    }
}
