use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, UNIX_EPOCH},
};

use anyhow::{anyhow, Context, Result};
use ndarray::{Array, Array2, Array3};
use ort::value::Tensor;
use rand::{Rng, SeedableRng};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use textintel::speech::{normalize_for_speech, segmentation, SpeechLocale, SpeechOptions};
use unicode_normalization::UnicodeNormalization;

const MODEL_REPO: &str = "Supertone/supertonic-3";
const MODEL_REVISION: &str = "3cadd1ee6394adea1bd021217a0e650ede09a323";
const TRUSTED_MODEL_HASHES_JSON: &str = include_str!("../models.sha256.json");
const MODEL_FILES: &[&str] = &[
    "onnx/duration_predictor.onnx",
    "onnx/text_encoder.onnx",
    "onnx/vector_estimator.onnx",
    "onnx/vocoder.onnx",
    "onnx/unicode_indexer.json",
    "onnx/tts.json",
    "config.json",
    "voice_styles/M1.json",
    "voice_styles/M2.json",
    "voice_styles/M3.json",
    "voice_styles/M4.json",
    "voice_styles/M5.json",
    "voice_styles/F1.json",
    "voice_styles/F2.json",
    "voice_styles/F3.json",
    "voice_styles/F4.json",
    "voice_styles/F5.json",
];

pub(crate) const MAX_TEXT_CHARS: usize = 10_000;
const MAX_INFERENCE_STEPS: usize = 50;
const MAX_CHUNK_CHARS: usize = 200;
const MAX_CHUNK_DURATION_SECS: f64 = 60.0;
const MAX_REQUEST_DURATION_SECS: f64 = 600.0;
const MAX_LATENT_BYTES: usize = 256 * 1024 * 1024;
const INTER_CHUNK_SILENCE_SECS: f64 = 0.3;
const SUPERTONIC_SPEED: f32 = 1.05;
const MAX_SAMPLE_RATE: u32 = 192_000;
const MAX_LATENT_DIM: usize = 8192;

#[derive(Debug, Deserialize)]
pub(crate) struct ManifestEntry {
    pub(crate) sha256: String,
    pub(crate) size: u64,
}

pub struct ModelPaths {
    duration_predictor: PathBuf,
    text_encoder: PathBuf,
    vector_estimator: PathBuf,
    vocoder: PathBuf,
    unicode_indexer: PathBuf,
    tts_config: PathBuf,
    voice_files: Vec<(String, PathBuf)>,
}

fn trusted_manifest() -> Result<HashMap<&'static str, ManifestEntry>> {
    let parsed: HashMap<String, ManifestEntry> = serde_json::from_str(TRUSTED_MODEL_HASHES_JSON)
        .context("embedded model hash manifest is invalid")?;
    let mut trusted = HashMap::new();
    for file in MODEL_FILES {
        let entry = parsed
            .get(*file)
            .ok_or_else(|| anyhow!("embedded model hash manifest is missing {file}"))?;
        if entry.sha256.len() != 64 || !entry.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(anyhow!("embedded model hash for {file} is invalid"));
        }
        trusted.insert(
            *file,
            ManifestEntry {
                sha256: entry.sha256.clone(),
                size: entry.size,
            },
        );
    }
    if parsed.len() != MODEL_FILES.len() {
        return Err(anyhow!(
            "embedded model hash manifest has unexpected entries"
        ));
    }
    Ok(trusted)
}

pub(crate) fn models_cached_complete(model_dir: &Path) -> bool {
    let Ok(trusted) = trusted_manifest() else {
        return false;
    };
    MODEL_FILES.iter().all(|file| {
        let path = model_dir.join(file);
        let Some(expected) = trusted.get(*file) else {
            return false;
        };
        path.is_file()
            && fs::metadata(&path)
                .map(|metadata| metadata.len() == expected.size)
                .unwrap_or(false)
    })
}

fn hex_digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hash_file(path: &Path) -> Result<(u64, String)> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 128 * 1024];
    let mut size = 0_u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((size, hex_digest(&hasher.finalize())))
}

fn verified_marker_path(path: &Path) -> PathBuf {
    let mut marker = path.as_os_str().to_os_string();
    marker.push(".verified");
    PathBuf::from(marker)
}

fn verification_stamp(path: &Path, expected: &ManifestEntry) -> Option<String> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() != expected.size {
        return None;
    }
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis();
    Some(format!(
        "tiktools-model-v1\nsize={}\nsha256={}\nmtime={modified}\n",
        expected.size,
        expected.sha256.to_ascii_lowercase()
    ))
}

fn write_verified_marker(path: &Path, expected: &ManifestEntry) {
    let Some(stamp) = verification_stamp(path, expected) else {
        return;
    };
    let _ = fs::write(verified_marker_path(path), stamp);
}

fn remove_verified_marker(path: &Path) {
    let _ = fs::remove_file(verified_marker_path(path));
}

/// Checks a cached model against the pinned hash. The first successful check
/// leaves a small marker with size and mtime; later process starts can trust
/// that local validation cache instead of re-hashing multi-GB ONNX files.
pub(crate) fn cached_file_valid(path: &Path, expected: &ManifestEntry) -> bool {
    if let Some(stamp) = verification_stamp(path, expected) {
        if fs::read_to_string(verified_marker_path(path))
            .map(|cached| cached == stamp)
            .unwrap_or(false)
        {
            return true;
        }
    }
    match hash_file(path) {
        Ok((size, digest)) => {
            let valid = size == expected.size && digest.eq_ignore_ascii_case(&expected.sha256);
            if valid {
                write_verified_marker(path, expected);
            } else {
                remove_verified_marker(path);
            }
            valid
        }
        Err(_) => {
            remove_verified_marker(path);
            false
        }
    }
}

struct HashWriter<W: Write> {
    inner: W,
    hasher: Sha256,
    written: u64,
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buffer)?;
        self.hasher.update(&buffer[..written]);
        self.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

pub(crate) fn download_file(
    client: &reqwest::blocking::Client,
    model_dir: &Path,
    file: &str,
    expected: &ManifestEntry,
    repo: &str,
    revision: &str,
    mut on_bytes: Option<&mut dyn FnMut(u64)>,
) -> Result<PathBuf> {
    let destination = model_dir.join(file);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = destination.with_extension("download");
    let url = format!("https://huggingface.co/{repo}/resolve/{revision}/{file}");
    let response = client
        .get(&url)
        .send()
        .and_then(|response| response.error_for_status())
        .with_context(|| format!("could not download {file}"))?;

    let output = fs::File::create(&temporary)
        .with_context(|| format!("could not create {}", temporary.display()))?;
    let mut writer = HashWriter {
        inner: output,
        hasher: Sha256::new(),
        written: 0,
    };
    let mut limited = response.take(expected.size.saturating_add(1));
    let mut buffer = [0_u8; 128 * 1024];
    let copy_result = loop {
        match limited.read(&mut buffer) {
            Ok(0) => break Ok(()),
            Ok(read) => {
                if let Err(error) = writer.write_all(&buffer[..read]) {
                    break Err(error);
                }
                if let Some(callback) = on_bytes.as_deref_mut() {
                    callback(writer.written);
                }
            }
            Err(error) => break Err(error),
        }
    };
    if let Err(error) = copy_result {
        let _ = fs::remove_file(&temporary);
        return Err(error).with_context(|| format!("download of {file} failed"));
    }
    if writer.written != expected.size {
        let _ = fs::remove_file(&temporary);
        return Err(anyhow!(
            "download size {} does not match trusted size {} for {file}",
            writer.written,
            expected.size
        ));
    }
    let digest = hex_digest(&writer.hasher.finalize());
    if !digest.eq_ignore_ascii_case(&expected.sha256) {
        let _ = fs::remove_file(&temporary);
        return Err(anyhow!("hash mismatch for downloaded {file}"));
    }
    fs::rename(&temporary, &destination)
        .with_context(|| format!("could not finalize {}", destination.display()))?;
    write_verified_marker(&destination, expected);
    Ok(destination)
}

fn ensure_models<F>(model_dir: &Path, on_progress: F) -> Result<ModelPaths>
where
    F: Fn(f32),
{
    let trusted = trusted_manifest()?;
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(1800))
        .build()?;
    let mut paths = HashMap::new();
    let total_bytes = MODEL_FILES
        .iter()
        .filter_map(|file| trusted.get(file).map(|entry| entry.size))
        .sum::<u64>()
        .max(1);
    let mut finished_bytes = 0_u64;
    for file in MODEL_FILES.iter() {
        let expected = trusted
            .get(file)
            .ok_or_else(|| anyhow!("missing trusted metadata for {file}"))?;
        let path = model_dir.join(file);
        let path = if cached_file_valid(&path, expected) {
            path
        } else {
            if path.exists() {
                let _ = fs::remove_file(&path);
            }
            let base = finished_bytes;
            let file_size = expected.size;
            let report = &on_progress;
            download_file(
                &client,
                model_dir,
                file,
                expected,
                MODEL_REPO,
                MODEL_REVISION,
                Some(&mut move |written| {
                    report((base + written.min(file_size)) as f32 / total_bytes as f32);
                }),
            )?
        };
        finished_bytes += expected.size;
        paths.insert((*file).to_owned(), path);
        on_progress((finished_bytes as f32 / total_bytes as f32).min(1.0));
    }

    let voice_files = ["M1", "M2", "M3", "M4", "M5", "F1", "F2", "F3", "F4", "F5"]
        .into_iter()
        .map(|voice| {
            let key = format!("voice_styles/{voice}.json");
            let path = paths
                .get(&key)
                .cloned()
                .ok_or_else(|| anyhow!("missing downloaded voice style {voice}"))?;
            Ok((voice.to_owned(), path))
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(ModelPaths {
        duration_predictor: required_path(&paths, "onnx/duration_predictor.onnx")?,
        text_encoder: required_path(&paths, "onnx/text_encoder.onnx")?,
        vector_estimator: required_path(&paths, "onnx/vector_estimator.onnx")?,
        vocoder: required_path(&paths, "onnx/vocoder.onnx")?,
        unicode_indexer: required_path(&paths, "onnx/unicode_indexer.json")?,
        tts_config: required_path(&paths, "onnx/tts.json")?,
        voice_files,
    })
}

fn required_path(paths: &HashMap<String, PathBuf>, key: &str) -> Result<PathBuf> {
    paths
        .get(key)
        .cloned()
        .ok_or_else(|| anyhow!("missing downloaded model file {key}"))
}

pub struct TextProcessor {
    indexer: Vec<i64>,
}

impl TextProcessor {
    fn load(path: &Path) -> Result<Self> {
        let data = fs::read_to_string(path)?;
        let indexer = serde_json::from_str(&data)?;
        Ok(Self { indexer })
    }

    fn encode(&self, text: &str) -> Vec<i64> {
        text.nfkd()
            .filter_map(|character| {
                self.indexer
                    .get(character as usize)
                    .copied()
                    .filter(|id| *id >= 0)
            })
            .collect()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct TtsConfig {
    pub ae: AeConfig,
    pub ttl: TtlConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AeConfig {
    pub sample_rate: u32,
    pub base_chunk_size: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TtlConfig {
    pub chunk_compress_factor: usize,
    pub latent_dim: usize,
}

#[derive(Debug, Deserialize)]
struct StyleTensor {
    data: serde_json::Value,
    dims: Vec<usize>,
}

impl StyleTensor {
    fn flatten(&self) -> Vec<f32> {
        fn collect(value: &serde_json::Value, output: &mut Vec<f32>) {
            match value {
                serde_json::Value::Array(items) => {
                    for item in items {
                        collect(item, output);
                    }
                }
                serde_json::Value::Number(number) => {
                    if let Some(value) = number.as_f64() {
                        output.push(value as f32);
                    }
                }
                _ => {}
            }
        }
        let mut output = Vec::new();
        collect(&self.data, &mut output);
        output
    }
}

#[derive(Debug, Deserialize)]
struct VoiceStyleRaw {
    style_ttl: StyleTensor,
    style_dp: StyleTensor,
}

#[derive(Debug)]
pub struct VoiceStyle {
    style_ttl: Vec<f32>,
    style_ttl_dims: (usize, usize, usize),
    style_dp: Vec<f32>,
    style_dp_dims: (usize, usize, usize),
}

struct Sessions {
    duration_predictor: ort::session::Session,
    text_encoder: ort::session::Session,
    vector_estimator: ort::session::Session,
    vocoder: ort::session::Session,
}

pub struct TtsEngine {
    sessions: Mutex<Sessions>,
    text_processor: TextProcessor,
    voice_styles: HashMap<String, VoiceStyle>,
    config: TtsConfig,
}

#[derive(Debug, Clone)]
pub struct SynthesisRequest {
    pub text: String,
    pub language: String,
    /// Explicit ISO 4217 currency used to resolve ambiguous currency
    /// symbols (`$50`) in speech normalization. None preserves the
    /// ambiguity and the source text passes through.
    pub currency: Option<String>,
    pub voice: String,
    pub inference_steps: usize,
    pub reference_audio: Option<String>,
    pub reference_transcript: Option<String>,
    pub seed: Option<u64>,
}

impl SynthesisRequest {
    pub fn validate(&self) -> Result<()> {
        if self.text.trim().is_empty() {
            return Err(anyhow!("text cannot be empty"));
        }
        if self.text.chars().count() > MAX_TEXT_CHARS {
            return Err(anyhow!("text exceeds {MAX_TEXT_CHARS} characters"));
        }
        if self.language.is_empty()
            || self.language.len() > 16
            || !self
                .language
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(anyhow!("language must be a valid language tag"));
        }
        if self.voice.is_empty() || self.voice.len() > 16 {
            return Err(anyhow!("voice must be a valid voice name"));
        }
        if !(1..=MAX_INFERENCE_STEPS).contains(&self.inference_steps) {
            return Err(anyhow!(
                "inferenceSteps must be between 1 and {MAX_INFERENCE_STEPS}"
            ));
        }
        if let Some(currency) = &self.currency {
            let valid = currency.len() == 3 && currency.bytes().all(|b| b.is_ascii_uppercase());
            if !valid {
                return Err(anyhow!(
                    "currency must be an uppercase three-letter ISO 4217 code"
                ));
            }
        }
        Ok(())
    }
}

pub struct SynthesisResult {
    pub wav: Vec<u8>,
    pub sample_rate: u32,
}

impl TtsEngine {
    pub fn prepare<F>(model_dir: &Path, on_progress: F) -> Result<Self>
    where
        F: Fn(f32),
    {
        let paths = ensure_models(model_dir, on_progress)?;
        Self::load(&paths)
    }

    pub fn voices(&self) -> impl Iterator<Item = &str> {
        self.voice_styles.keys().map(String::as_str)
    }

    pub fn provider_id(&self) -> &'static str {
        "supertonic"
    }

    pub fn synthesize(&self, request: &SynthesisRequest) -> Result<SynthesisResult> {
        request.validate()?;
        if !self.voice_styles.contains_key(&request.voice) {
            return Err(anyhow!("voice '{}' is not available", request.voice));
        }
        let samples = synthesize_samples(
            self,
            request.text.trim(),
            &request.language,
            request.currency.as_deref(),
            &request.voice,
            request.inference_steps,
        )?;
        let sample_rate = self.config.ae.sample_rate;
        let wav = encode_wav(&samples, sample_rate)?;
        Ok(SynthesisResult { wav, sample_rate })
    }

    fn load(paths: &ModelPaths) -> Result<Self> {
        initialize_ort()?;
        let duration_predictor = build_session(&paths.duration_predictor)?;
        let text_encoder = build_session(&paths.text_encoder)?;
        let vector_estimator = build_session(&paths.vector_estimator)?;
        let vocoder = build_session(&paths.vocoder)?;
        let text_processor = TextProcessor::load(&paths.unicode_indexer)?;
        let config: TtsConfig = serde_json::from_str(&fs::read_to_string(&paths.tts_config)?)?;
        let mut voice_styles = HashMap::new();
        for (name, path) in &paths.voice_files {
            let raw: VoiceStyleRaw = serde_json::from_str(&fs::read_to_string(path)?)?;
            if raw.style_ttl.dims.len() != 3 || raw.style_dp.dims.len() != 3 {
                return Err(anyhow!("voice style {name} has invalid tensor dimensions"));
            }
            voice_styles.insert(
                name.clone(),
                VoiceStyle {
                    style_ttl: raw.style_ttl.flatten(),
                    style_ttl_dims: (
                        raw.style_ttl.dims[0],
                        raw.style_ttl.dims[1],
                        raw.style_ttl.dims[2],
                    ),
                    style_dp: raw.style_dp.flatten(),
                    style_dp_dims: (
                        raw.style_dp.dims[0],
                        raw.style_dp.dims[1],
                        raw.style_dp.dims[2],
                    ),
                },
            );
        }
        Ok(Self {
            sessions: Mutex::new(Sessions {
                duration_predictor,
                text_encoder,
                vector_estimator,
                vocoder,
            }),
            text_processor,
            voice_styles,
            config,
        })
    }
}

/// The process-wide ONNX Runtime environment. `ort` 2.x requires every
/// session builder to borrow an explicit environment, so it is created once
/// here and shared by all sessions.
pub(crate) fn environment() -> Result<ort::environment::Environment> {
    static ENVIRONMENT: std::sync::OnceLock<Result<ort::environment::Environment, String>> =
        std::sync::OnceLock::new();
    ENVIRONMENT
        .get_or_init(|| ort::init().build().map_err(|error| error.to_string()))
        .clone()
        .map_err(|error| anyhow!("ONNX Runtime initialization failed: {error}"))
}

pub(crate) fn initialize_ort() -> Result<()> {
    let environment = environment()?;
    static SEVERITY: std::sync::Once = std::sync::Once::new();
    SEVERITY.call_once(|| environment.set_log_level(ort::logging::LogLevel::Error));
    Ok(())
}

fn build_session(path: &Path) -> Result<ort::session::Session> {
    let environment = environment()?;
    let builder = ort::session::Session::builder(&environment)?;
    let _gpu = crate::gpu::gpu_lock();
    let gpu = crate::gpu::with_gpu(builder);
    eprintln!(
        "supertonic: {} on {}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        if gpu.gpu { "Vulkan (WebGPU EP)" } else { "CPU" }
    );
    let mut builder = gpu.builder;
    builder
        .commit_from_file(path)
        .with_context(|| format!("could not load ONNX session {}", path.display()))
}

const SUPERTONIC_LANGUAGES: &[&str] = &[
    "en", "ko", "ja", "zh", "es", "pt", "fr", "de", "it", "ru", "ar", "hi", "nl", "pl", "tr", "vi",
];

fn supertonic_language_tag(language: &str) -> Result<String> {
    let base = language
        .split(['-', '_'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if SUPERTONIC_LANGUAGES.contains(&base.as_str()) {
        Ok(base)
    } else {
        Err(anyhow!(
            "supertonic supports {}, not '{language}'",
            SUPERTONIC_LANGUAGES.join(", ")
        ))
    }
}

fn speech_fragments(
    text: &str,
    language: &str,
    currency: Option<&str>,
) -> Result<(Vec<String>, String)> {
    let locale = language.parse::<SpeechLocale>().ok();
    let segmentation_locale = locale.unwrap_or(SpeechLocale::En);
    let mut options = SpeechOptions::new(segmentation_locale);
    options.default_currency = currency.map(str::to_owned);
    options.max_input_chars = MAX_TEXT_CHARS;
    options.max_spans = MAX_TEXT_CHARS;
    options.decode_obfuscation = true;
    let (prepared, language_tag) = if let Some(locale) = locale {
        let reading = normalize_for_speech(text, &options)
            .map_err(|error| anyhow!("speech normalization failed: {error}"))?;
        (reading.text, locale.code().to_owned())
    } else {
        // textintel does not yet cover every language the Supertonic model
        // supports (for example Italian and Dutch). Keep those inputs usable:
        // skip verbalization, but retain punctuation-aware segmentation.
        (text.to_owned(), language.to_owned())
    };
    let fragments =
        segmentation::split_sentences_with_options(&prepared, &options, MAX_CHUNK_CHARS);
    Ok((fragments, language_tag))
}

fn is_emoji(character: char) -> bool {
    matches!(character as u32,
        0x1F600..=0x1F64F
        | 0x1F300..=0x1F5FF
        | 0x1F680..=0x1F6FF
        | 0x1F700..=0x1F77F
        | 0x1F780..=0x1F7FF
        | 0x1F800..=0x1F8FF
        | 0x1F900..=0x1F9FF
        | 0x1FA00..=0x1FA6F
        | 0x1FA70..=0x1FAFF
        | 0x2600..=0x26FF
        | 0x2700..=0x27BF
        | 0x1F1E6..=0x1F1FF)
}

fn preprocess_chunk(text: &str, language: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for character in text.chars() {
        if is_emoji(character) || matches!(character, '♥' | '☆' | '♡' | '©' | '\\') {
            continue;
        }
        match character {
            '\u{2013}' | '\u{2011}' | '\u{2014}' => output.push('-'),
            '\u{201C}' | '\u{201D}' => output.push('"'),
            '\u{2018}' | '\u{2019}' | '\u{00B4}' | '`' => output.push('\''),
            '_' | '[' | ']' | '|' | '/' | '#' | '\u{2192}' | '\u{2190}' => output.push(' '),
            _ => output.push(character),
        }
    }
    let mut text = output;
    if language == "en" {
        text = text
            .replace('@', " at ")
            .replace("e.g.,", "for example, ")
            .replace("i.e.,", "that is, ");
    }
    for mark in [",", ".", "!", "?", ";", ":", "'"] {
        text = text.replace(&format!(" {mark}"), mark);
    }
    for (double, single) in [("\"\"", "\""), ("''", "'")] {
        while text.contains(double) {
            text = text.replace(double, single);
        }
    }
    let mut text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let terminated = text.ends_with([
        '.', '!', '?', ';', ':', ',', '\'', '"', ')', ']', '}', '…', '。', '」', '』', '】', '〉',
        '》', '›', '»',
    ]);
    if !terminated {
        text.push('.');
    }
    format!("<{language}>{text}</{language}>")
}

fn chunk_lengths(
    duration_sec: f32,
    sample_rate: u32,
    chunk_size: usize,
    latent_dim: usize,
) -> Result<(usize, usize)> {
    if !duration_sec.is_finite() || duration_sec <= 0.0 {
        return Err(anyhow!("duration predictor returned an invalid duration"));
    }
    if f64::from(duration_sec) > MAX_CHUNK_DURATION_SECS {
        return Err(anyhow!("predicted chunk duration exceeds the safety limit"));
    }
    if sample_rate == 0
        || sample_rate > MAX_SAMPLE_RATE
        || chunk_size == 0
        || latent_dim == 0
        || latent_dim > MAX_LATENT_DIM
    {
        return Err(anyhow!("model audio dimensions are out of range"));
    }
    let wav_len = (duration_sec * sample_rate as f32) as usize;
    let latent_len = wav_len.div_ceil(chunk_size).max(1);
    let latent_bytes = latent_dim
        .checked_mul(latent_len)
        .and_then(|elements| elements.checked_mul(size_of::<f32>()))
        .ok_or_else(|| anyhow!("latent tensor shape overflows"))?;
    if latent_bytes > MAX_LATENT_BYTES {
        return Err(anyhow!("predicted latent tensor exceeds the safety limit"));
    }
    Ok((wav_len, latent_len))
}

fn synthesize_samples(
    engine: &TtsEngine,
    text: &str,
    language: &str,
    currency: Option<&str>,
    voice_name: &str,
    inference_steps: usize,
) -> Result<Vec<f32>> {
    let style = engine
        .voice_styles
        .get(voice_name)
        .ok_or_else(|| anyhow!("voice style '{voice_name}' not found"))?;
    let sample_rate = engine.config.ae.sample_rate;
    let chunk_size = engine.config.ae.base_chunk_size * engine.config.ttl.chunk_compress_factor;
    let latent_dim = engine.config.ttl.latent_dim * engine.config.ttl.chunk_compress_factor;
    let max_samples = (MAX_REQUEST_DURATION_SECS * f64::from(sample_rate)) as usize;
    let silence_samples = (f64::from(sample_rate) * INTER_CHUNK_SILENCE_SECS).ceil() as usize;
    let mut all_samples = Vec::new();

    let language = supertonic_language_tag(language)?;
    let (fragments, language_tag) = speech_fragments(text, &language, currency)?;
    for (index, fragment) in fragments.iter().enumerate() {
        if index > 0 {
            if all_samples.len() + silence_samples > max_samples {
                return Err(anyhow!("request audio length exceeds the safety limit"));
            }
            all_samples.extend(vec![0.0; silence_samples]);
        }
        let tagged = preprocess_chunk(fragment, &language_tag);
        let chunk = synthesize_chunk(
            engine,
            &tagged,
            style,
            inference_steps,
            chunk_size,
            latent_dim,
            sample_rate,
        )?;
        if all_samples.len() + chunk.len() > max_samples {
            return Err(anyhow!("request audio length exceeds the safety limit"));
        }
        all_samples.extend(chunk);
    }
    Ok(all_samples)
}

fn synthesize_chunk(
    engine: &TtsEngine,
    tagged_text: &str,
    style: &VoiceStyle,
    inference_steps: usize,
    chunk_size: usize,
    latent_dim: usize,
    sample_rate: u32,
) -> Result<Vec<f32>> {
    let ids = engine.text_processor.encode(tagged_text);
    let sequence_len = ids.len();
    if sequence_len == 0 {
        return Ok(Vec::new());
    }

    let text_ids = Array2::<i64>::from_shape_vec((1, sequence_len), ids)?;
    let text_mask = Array3::<f32>::ones((1, 1, sequence_len));
    let (_, dp1, dp2) = style.style_dp_dims;
    let style_dp = Array3::<f32>::from_shape_vec((1, dp1, dp2), style.style_dp.clone())?;
    let (_, ttl1, ttl2) = style.style_ttl_dims;
    let style_ttl = Array3::<f32>::from_shape_vec((1, ttl1, ttl2), style.style_ttl.clone())?;
    let mut sessions = engine
        .sessions
        .lock()
        .map_err(|_| anyhow!("model session lock poisoned"))?;

    let duration_sec: f32 = {
        let outputs = sessions.duration_predictor.run(ort::inputs![
            "text_ids" => Tensor::from_array(text_ids.clone())?,
            "style_dp" => Tensor::from_array(style_dp.clone())?,
            "text_mask" => Tensor::from_array(text_mask.clone())?,
        ])?;
        let (_, data) = outputs["duration"].try_extract_tensor::<f32>()?;
        data.iter().sum::<f32>() / SUPERTONIC_SPEED
    };
    let (wav_len, latent_len) = chunk_lengths(duration_sec, sample_rate, chunk_size, latent_dim)?;
    let latent_mask = Array3::<f32>::ones((1, 1, latent_len));

    let (embedding_dims, embedding_data): (Vec<usize>, Vec<f32>) = {
        let outputs = sessions.text_encoder.run(ort::inputs![
            "text_ids" => Tensor::from_array(text_ids.clone())?,
            "style_ttl" => Tensor::from_array(style_ttl.clone())?,
            "text_mask" => Tensor::from_array(text_mask.clone())?,
        ])?;
        let (shape, data) = outputs["text_emb"].try_extract_tensor::<f32>()?;
        (
            shape.iter().map(|dimension| *dimension as usize).collect(),
            data.to_vec(),
        )
    };
    let text_embedding = Array3::<f32>::from_shape_vec(
        (embedding_dims[0], embedding_dims[1], embedding_dims[2]),
        embedding_data,
    )?;

    let seed = std::env::var("TTS_SEED")
        .ok()
        .and_then(|value| value.parse::<u64>().ok());
    let mut rng: Box<dyn rand::RngCore> = match seed {
        Some(seed) => Box::new(rand::rngs::StdRng::seed_from_u64(seed)),
        None => Box::new(rand::rng()),
    };
    let noise = (0..latent_dim * latent_len)
        .map(|_| {
            let u1: f32 = rng.random_range(f32::EPSILON..1.0);
            let u2: f32 = rng.random_range(0.0..1.0);
            (-2.0 * u1.ln()).sqrt() * (2.0 * std::f32::consts::PI * u2).cos()
        })
        .collect();
    let mut latent = Array3::<f32>::from_shape_vec((1, latent_dim, latent_len), noise)?;
    let total_steps = Tensor::from_array(Array::from_elem(1, inference_steps as f32))?;
    let text_embedding_tensor = Tensor::from_array(text_embedding)?;
    let style_ttl_tensor = Tensor::from_array(style_ttl)?;
    let latent_mask_tensor = Tensor::from_array(latent_mask)?;
    let text_mask_tensor = Tensor::from_array(text_mask)?;

    for step in 0..inference_steps {
        let current_step = Tensor::from_array(Array::from_elem(1, step as f32))?;
        let (velocity_dims, velocity_data): (Vec<usize>, Vec<f32>) = {
            let outputs = sessions.vector_estimator.run(ort::inputs![
                "noisy_latent" => Tensor::from_array(latent.clone())?,
                "text_emb" => text_embedding_tensor.clone(),
                "style_ttl" => style_ttl_tensor.clone(),
                "latent_mask" => latent_mask_tensor.clone(),
                "text_mask" => text_mask_tensor.clone(),
                "current_step" => current_step,
                "total_step" => total_steps.clone(),
            ])?;
            let (shape, data) = outputs["denoised_latent"].try_extract_tensor::<f32>()?;
            (
                shape.iter().map(|dimension| *dimension as usize).collect(),
                data.to_vec(),
            )
        };
        latent = Array3::<f32>::from_shape_vec(
            (velocity_dims[0], velocity_dims[1], velocity_dims[2]),
            velocity_data,
        )?;
    }

    let wav: Vec<f32> = {
        let outputs = sessions.vocoder.run(ort::inputs![
            "latent" => Tensor::from_array(latent)?,
        ])?;
        let (_, data) = outputs["wav_tts"].try_extract_tensor::<f32>()?;
        data.to_vec()
    };
    Ok(wav[..wav_len.min(wav.len())].to_vec())
}

pub(crate) fn resample_reference(samples: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if samples.is_empty() || from_rate == 0 || to_rate == 0 {
        return Vec::new();
    }
    if from_rate == to_rate {
        return samples.to_vec();
    }
    let ratio = to_rate as f64 / from_rate as f64;
    let cutoff = ratio.min(1.0) * 0.94;
    let radius = 48.0 / cutoff;
    let out_len = ((samples.len() as u128 * to_rate as u128).div_ceil(from_rate as u128)) as usize;
    let len = samples.len() as isize;

    // The kernel of output `i` depends only on `i mod period` (shifted by whole input
    // samples every cycle), so the weights, and their trig, are computed once per phase.
    // Outputs whose kernel is cut by either end of the signal use the direct path.
    let divisor = gcd(u64::from(from_rate), u64::from(to_rate));
    let period = (u64::from(to_rate) / divisor) as usize;
    let advance = (u64::from(from_rate) / divisor) as usize;
    let phases: Vec<KernelPhase> = if period <= MAX_RESAMPLE_PERIOD {
        (0..period)
            .map(|phase| {
                let center = phase as f64 / ratio;
                let first = (center - radius).ceil() as isize;
                let last = (center + radius).floor() as isize;
                let weights =
                    sinc_kernel(center, first, (last - first + 1) as usize, cutoff, radius);
                KernelPhase {
                    first,
                    sum: weights.iter().sum(),
                    weights,
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut output = Vec::with_capacity(out_len);
    for i in 0..out_len {
        if !phases.is_empty() {
            let phase = &phases[i % period];
            let first = phase.first + ((i / period) * advance) as isize;
            if first >= 0 && first + phase.weights.len() as isize <= len {
                let window = &samples[first as usize..first as usize + phase.weights.len()];
                let sum: f64 = window
                    .iter()
                    .zip(&phase.weights)
                    .map(|(&sample, &weight)| f64::from(sample) * weight)
                    .sum();
                output.push((sum / phase.sum) as f32);
                continue;
            }
        }
        let center = i as f64 / ratio;
        let start = ((center - radius).ceil() as isize).max(0);
        let end = ((center + radius).floor() as isize).min(len - 1);
        let weights = sinc_kernel(center, start, (end - start + 1) as usize, cutoff, radius);
        let sum: f64 = samples[start as usize..=end as usize]
            .iter()
            .zip(&weights)
            .map(|(&sample, &weight)| f64::from(sample) * weight)
            .sum();
        output.push((sum / weights.iter().sum::<f64>()) as f32);
    }
    output
}

/// Longest repeating cycle of output samples whose kernels are tabulated; odd rate
/// pairs beyond it fall back to computing every kernel.
const MAX_RESAMPLE_PERIOD: usize = 4096;

/// Weights of one output sample: its first input index (negative before the signal
/// starts) and its taps.
struct KernelPhase {
    first: isize,
    weights: Vec<f64>,
    sum: f64,
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// Blackman-windowed sinc taps for the inputs `first..first + count`, around `center`.
fn sinc_kernel(center: f64, first: isize, count: usize, cutoff: f64, radius: f64) -> Vec<f64> {
    (0..count)
        .map(|offset| {
            let distance = (first + offset as isize) as f64 - center;
            let phase = std::f64::consts::PI * distance * cutoff;
            let sinc = if phase.abs() < 1e-12 {
                1.0
            } else {
                phase.sin() / phase
            };
            let angle = std::f64::consts::PI * distance / radius;
            let window = 0.42 + 0.5 * angle.cos() + 0.08 * (2.0 * angle).cos();
            cutoff * sinc * window
        })
        .collect()
}

pub(crate) fn encode_wav(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut cursor = std::io::Cursor::new(Vec::new());
    let mut writer = hound::WavWriter::new(&mut cursor, spec)?;
    for sample in samples {
        writer.write_sample((sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
    }
    writer.finalize()?;
    Ok(cursor.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preprocess_chunk_wraps_language_once() {
        assert_eq!(preprocess_chunk("Hola mundo", "es"), "<es>Hola mundo.</es>");
        assert_eq!(
            preprocess_chunk("¿Cuántas solicitudes?", "es"),
            "<es>¿Cuántas solicitudes?</es>"
        );
    }

    #[test]
    fn supertonic_language_validation_rejects_unknown_scripts() {
        assert!(supertonic_language_tag("he").is_err());
        assert_eq!(supertonic_language_tag("es-PE").unwrap(), "es");
        assert_eq!(supertonic_language_tag("IT").unwrap(), "it");
    }

    #[test]
    fn speech_fragments_keep_model_languages_textintel_does_not_cover() {
        let (fragments, language) = speech_fragments("Ciao mondo.", "it", None).unwrap();
        assert_eq!(language, "it");
        assert_eq!(fragments, vec!["Ciao mondo.".to_owned()]);
    }

    #[test]
    fn speech_fragments_resolve_currency_with_explicit_code() {
        let (fragments, _) = speech_fragments("cuesta $50", "es", Some("USD")).unwrap();
        assert!(
            fragments.iter().any(|f| f.contains("dólares")),
            "expected dollar reading, got {fragments:?}"
        );
    }

    #[test]
    fn speech_fragments_preserve_ambiguous_currency_without_code() {
        let (fragments, _) = speech_fragments("cuesta $50", "es", None).unwrap();
        assert!(
            fragments.iter().any(|f| f.contains("$50")),
            "ambiguous currency should pass through, got {fragments:?}"
        );
    }

    #[test]
    fn currency_validation_rejects_non_iso() {
        let request = SynthesisRequest {
            text: "hola".into(),
            language: "es".into(),
            currency: Some("usd".into()),
            voice: "F1".into(),
            inference_steps: 2,
            reference_audio: None,
            reference_transcript: None,
            seed: None,
        };
        assert!(request.validate().is_err());
    }

    #[test]
    fn speech_fragments_normalize_numbers_for_speech() {
        let (fragments, language) = speech_fragments("Tengo 12 libros.", "es", None).unwrap();
        assert_eq!(language, "es");
        assert_eq!(fragments.len(), 1);
        assert!(
            fragments[0].contains("doce"),
            "unexpected normalized fragment: {}",
            fragments[0]
        );
    }

    #[test]
    fn speech_fragments_bound_long_input() {
        let (fragments, _) = speech_fragments(&"palabra ".repeat(200), "es", None).unwrap();
        assert!(fragments.len() > 1);
        assert!(fragments
            .iter()
            .all(|chunk| chunk.chars().count() <= MAX_CHUNK_CHARS));
    }

    #[test]
    fn speech_fragments_respect_unspaced_sentence_breaks() {
        let hiragana = char::from_u32(0x3042).unwrap().to_string();
        let mut text = hiragana.repeat(150);
        text.push('。');
        text.push_str(&hiragana.repeat(100));
        let (fragments, _) = speech_fragments(&text, "ja", None).unwrap();
        assert!(fragments.len() > 1);
        assert!(fragments[0].ends_with('。'));
        assert!(fragments
            .iter()
            .all(|chunk| chunk.chars().count() <= MAX_CHUNK_CHARS));
    }

    #[test]
    fn embedded_manifest_covers_every_model_file() {
        let manifest = trusted_manifest().unwrap();
        assert_eq!(manifest.len(), MODEL_FILES.len());
    }

    #[test]
    fn cached_file_valid_writes_marker_and_rejects_changed_size() {
        let root = std::env::temp_dir().join(format!(
            "tts-model-cache-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("model.bin");
        fs::write(&path, b"abc").unwrap();
        let expected = ManifestEntry {
            sha256: hex_digest(&Sha256::digest(b"abc")),
            size: 3,
        };
        assert!(cached_file_valid(&path, &expected));
        let marker = verified_marker_path(&path);
        assert!(marker.is_file());
        assert!(cached_file_valid(&path, &expected));
        fs::write(&path, b"abcd").unwrap();
        assert!(!cached_file_valid(&path, &expected));
        assert!(!marker.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
