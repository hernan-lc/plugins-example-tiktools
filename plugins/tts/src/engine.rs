use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use anyhow::{anyhow, Context, Result};
use ndarray::{Array, Array2, Array3};
use ort::value::Tensor;
use rand::{Rng, SeedableRng};
use serde::Deserialize;
use sha2::{Digest, Sha256};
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

const MAX_TEXT_CHARS: usize = 10_000;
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
struct ManifestEntry {
    sha256: String,
    size: u64,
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

fn cached_file_valid(path: &Path, expected: &ManifestEntry) -> bool {
    match hash_file(path) {
        Ok((size, digest)) => {
            size == expected.size && digest.eq_ignore_ascii_case(&expected.sha256)
        }
        Err(_) => false,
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

fn download_file(
    client: &reqwest::blocking::Client,
    model_dir: &Path,
    file: &str,
    expected: &ManifestEntry,
) -> Result<PathBuf> {
    let destination = model_dir.join(file);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = destination.with_extension("download");
    let url = format!("https://huggingface.co/{MODEL_REPO}/resolve/{MODEL_REVISION}/{file}");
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
    let copy_result = std::io::copy(&mut limited, &mut writer);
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
    let total = MODEL_FILES.len();
    for (index, file) in MODEL_FILES.iter().enumerate() {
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
            download_file(&client, model_dir, file, expected)?
        };
        paths.insert((*file).to_owned(), path);
        on_progress((index + 1) as f32 / total as f32);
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
    pub voice: String,
    pub inference_steps: usize,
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

fn initialize_ort() -> Result<()> {
    let environment =
        ort::environment::Environment::current().context("ONNX Runtime initialization failed")?;
    static SEVERITY: std::sync::Once = std::sync::Once::new();
    SEVERITY.call_once(|| environment.set_log_level(ort::logging::LogLevel::Error));
    Ok(())
}

fn build_session(path: &Path) -> Result<ort::session::Session> {
    let mut builder = ort::session::Session::builder()?;
    builder
        .commit_from_file(path)
        .with_context(|| format!("could not load ONNX session {}", path.display()))
}

fn is_unspaced_break(characters: &[char], index: usize) -> bool {
    let character = characters[index];
    if matches!(character, '.' | ',' | ':') {
        let numeric_before = index > 0 && characters[index - 1].is_numeric();
        let numeric_after = index + 1 < characters.len() && characters[index + 1].is_numeric();
        if numeric_before && numeric_after {
            return false;
        }
    }
    matches!(
        character,
        '.' | '!' | '?' | ',' | ';' | ':' | '…' | '。' | '！' | '？' | '、'
    )
}

fn split_unspaced_segment(segment: &str, max_chars: usize) -> Vec<String> {
    let characters: Vec<char> = segment.chars().collect();
    let mut chunks = Vec::new();
    let mut start = 0_usize;
    while characters.len() - start > max_chars {
        let hard_end = start + max_chars;
        let end = (start + 1..=hard_end)
            .rev()
            .find(|end| is_unspaced_break(&characters, end - 1))
            .unwrap_or(hard_end);
        chunks.push(characters[start..end].iter().collect());
        start = end;
    }
    if start < characters.len() {
        chunks.push(characters[start..].iter().collect());
    }
    chunks
}

fn split_text(text: &str, max_chars: usize) -> Vec<String> {
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    if text.chars().count() <= max_chars {
        return vec![text.to_owned()];
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0_usize;
    for word in text.split_whitespace() {
        let word_len = word.chars().count();
        if word_len > max_chars {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
                current_len = 0;
            }
            chunks.extend(split_unspaced_segment(word, max_chars));
            continue;
        }
        if current_len > 0 && current_len + 1 + word_len > max_chars {
            chunks.push(std::mem::take(&mut current));
            current_len = 0;
        }
        if current_len > 0 {
            current.push(' ');
            current_len += 1;
        }
        current.push_str(word);
        current_len += word_len;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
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

    for (index, fragment) in split_text(text, MAX_CHUNK_CHARS).iter().enumerate() {
        if index > 0 {
            if all_samples.len() + silence_samples > max_samples {
                return Err(anyhow!("request audio length exceeds the safety limit"));
            }
            all_samples.extend(vec![0.0; silence_samples]);
        }
        let tagged = preprocess_chunk(fragment, language);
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

fn encode_wav(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>> {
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
    fn split_text_bounds_long_input() {
        let chunks = split_text(&"palabra ".repeat(200), 200);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 200));
    }

    #[test]
    fn split_text_prefers_sentence_breaks_in_unspaced_text() {
        let hiragana = char::from_u32(0x3042).unwrap().to_string();
        let mut text = hiragana.repeat(150);
        text.push('。');
        text.push_str(&hiragana.repeat(100));
        let chunks = split_text(&text, 200);
        assert!(chunks.len() > 1);
        assert!(chunks[0].ends_with('。'));
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 200));
    }

    #[test]
    fn split_text_does_not_treat_decimal_points_as_sentence_breaks() {
        let mut text = "1".repeat(100);
        text.push_str("123.456");
        text.push_str(&"2".repeat(150));
        let chunks = split_text(&text, 200);
        assert!(chunks.len() > 1);
        assert!(chunks[0].contains("123.456"));
        assert!(!chunks[0].ends_with('.'));
    }

    #[test]
    fn split_text_hard_splits_unspaced_text_without_breaks() {
        let hiragana = char::from_u32(0x3042).unwrap().to_string();
        let chunks = split_text(&hiragana.repeat(450), 200);
        assert_eq!(chunks[0].chars().count(), 200);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 200));
    }

    #[test]
    fn embedded_manifest_covers_every_model_file() {
        let manifest = trusted_manifest().unwrap();
        assert_eq!(manifest.len(), MODEL_FILES.len());
    }
}
