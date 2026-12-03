//! Optional Reverb-TTS voice-cloning provider.
//!
//! The implementation is CPU-only and self-contained in this plugin. Reverb-TTS
//! weights are CC BY-NC 4.0 (non-commercial); the codec follows the Boson
//! Higgs Audio 2 Community License.

pub mod audio;
pub mod native;
pub mod sampler;
pub mod text;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{anyhow, Context, Result};
use rand::SeedableRng;
use sha2::{Digest, Sha256};
use textintel::speech::{normalize_for_speech, SpeechLocale, SpeechOptions};

use crate::engine::{
    cached_file_valid, download_file, resample_reference, ManifestEntry, SynthesisRequest,
    SynthesisResult,
};
use native::{ReverbNative, VoiceCodes};

pub const PROVIDER_ID: &str = "reverb-tts";
pub const SAMPLE_RATE: u32 = 24_000;
pub use text::REVERB_LANGUAGES as LANGUAGES;

const MODEL_REPO: &str = "melser/Reverb-TTS-onnx";
const MODEL_REVISION: &str = "ca95b327a5624f0988511e192510970885430421";
const CODEC_REPO: &str = "melser/Higgs-Audio-2-Tokenizer-onnx";
const CODEC_REVISION: &str = "372d4e54f001d1e3fcbb4ac10ac5dd4641af8271";
const TOKENIZER_REPO: &str = "software-mansion/Reverb-TTS";
const TOKENIZER_REVISION: &str = "72be799c8fb6d56a206d260b425c48bf3bd5943d";

const END_CUT_SECS: f64 = 0.2;
const MAX_PIECE_FRAMES: usize = 90 * text::FRAME_RATE;
const MAX_SAMPLES: usize = SAMPLE_RATE as usize * 600;
const REF_MIN_SECS: f64 = 2.0;
const REF_MAX_SECS: f64 = 30.0;

fn file(
    path: &'static str,
    repo: &'static str,
    revision: &'static str,
    sha256: &'static str,
    size: u64,
) -> (&'static str, &'static str, &'static str, ManifestEntry) {
    (
        path,
        repo,
        revision,
        ManifestEntry {
            sha256: sha256.to_owned(),
            size,
        },
    )
}

fn manifest() -> [(&'static str, &'static str, &'static str, ManifestEntry); 7] {
    [
        file(
            "onnx/core.onnx",
            MODEL_REPO,
            MODEL_REVISION,
            "1f3fb3c10ef8ee65e29ba8cf4ab9d5d0ff86ef6cabf674ebdf0985dd2c6e1856",
            1_057_630_611,
        ),
        file(
            "onnx/embed_prefix.onnx",
            MODEL_REPO,
            MODEL_REVISION,
            "904e37fac82a4ccededad06a32e2641de6145d73f4428a9b7b13e3d7a4cf7c62",
            98_160_722,
        ),
        file(
            "onnx/embed_target.onnx",
            MODEL_REPO,
            MODEL_REVISION,
            "c0963c8374148bec1ea53972dff6f62624fa4665e1786bed0bb17727f8ee308d",
            33_587_818,
        ),
        file(
            "onnx/heads.onnx",
            MODEL_REPO,
            MODEL_REVISION,
            "5a41608150e9b5f850536d55fce856c582b95656dcaa4be201690f314ef8a0d0",
            33_588_897,
        ),
        file(
            "onnx/codec_decoder.onnx",
            CODEC_REPO,
            CODEC_REVISION,
            "ee3305707c5f0abe2813a1ebea6900e09a764f05d7520ad5f8eeb1618d93d2af",
            86_503_143,
        ),
        file(
            "onnx/codec_encoder.onnx",
            CODEC_REPO,
            CODEC_REVISION,
            "1f55729f7ecc54e79af8ed2d6ce23841ae86a0ef221f7c817130314ea0a0dabd",
            654_441_001,
        ),
        file(
            "model/tokenizer.json",
            TOKENIZER_REPO,
            TOKENIZER_REVISION,
            "11a8be5d2c46fe27ff15450e91c3cfdfc7b9949f2de8612ae2991d865c51b5fc",
            2_170_389,
        ),
    ]
}

pub fn models_cached_complete(model_dir: &Path) -> bool {
    manifest().iter().all(|(path, _, _, expected)| {
        let path = model_dir.join(path);
        path.is_file()
            && std::fs::metadata(&path)
                .map(|metadata| metadata.len() == expected.size)
                .unwrap_or(false)
    })
}

pub fn ensure_models<F>(model_dir: &Path, on_progress: F) -> Result<()>
where
    F: Fn(f32),
{
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(30 * 60))
        .build()?;
    let entries = manifest();
    let total_bytes = entries
        .iter()
        .map(|(_, _, _, expected)| expected.size)
        .sum::<u64>()
        .max(1);
    let mut finished_bytes = 0_u64;
    for (path, repo, revision, expected) in entries.iter() {
        let destination = model_dir.join(path);
        if !cached_file_valid(&destination, expected) {
            let base = finished_bytes;
            let file_size = expected.size;
            let report = &on_progress;
            download_file(
                &client,
                model_dir,
                path,
                expected,
                repo,
                revision,
                Some(&mut move |written| {
                    report((base + written.min(file_size)) as f32 / total_bytes as f32);
                }),
            )?;
        }
        finished_bytes += expected.size;
        on_progress((finished_bytes as f32 / total_bytes as f32).min(1.0));
    }
    Ok(())
}

pub struct ReverbEngine {
    native: Mutex<ReverbNative>,
    voices: Mutex<HashMap<String, VoiceCodes>>,
}

impl ReverbEngine {
    pub fn load(model_dir: &Path) -> Result<Self> {
        crate::engine::initialize_ort()?;
        let threads = std::thread::available_parallelism()
            .map(|count| count.get().min(4))
            .unwrap_or(2)
            .max(1);
        Ok(Self {
            native: Mutex::new(ReverbNative::open(model_dir, threads)?),
            voices: Mutex::new(HashMap::new()),
        })
    }

    pub fn synthesize(&self, request: &SynthesisRequest) -> Result<SynthesisResult> {
        request.validate()?;
        if !LANGUAGES.contains(&request.language.as_str()) {
            return Err(anyhow!(
                "reverb-tts supports {}, not '{}'",
                LANGUAGES.join(", "),
                request.language
            ));
        }
        let reference_path = request
            .reference_audio
            .as_deref()
            .ok_or_else(|| anyhow!("referenceAudio is required for reverb-tts"))?;
        let transcript = request
            .reference_transcript
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("referenceTranscript is required for reverb-tts"))?;
        let transcript = text::prepare_text(transcript);
        if transcript.is_empty() {
            return Err(anyhow!("referenceTranscript cannot be empty"));
        }
        let reference = resolve_reference_path(reference_path);
        let (pcm, sample_rate) = read_reference_wav(&reference)?;
        validate_reference(&pcm, sample_rate)?;
        let key = reference_key(&pcm, sample_rate);

        let mut native = self
            .native
            .lock()
            .map_err(|_| anyhow!("reverb-tts model lock poisoned"))?;
        let voice = {
            let cached = self
                .voices
                .lock()
                .map_err(|_| anyhow!("reverb-tts voice cache lock poisoned"))?
                .get(&key)
                .cloned();
            match cached {
                Some(voice) => voice,
                None => {
                    let pcm24 = resample_reference(&pcm, sample_rate, SAMPLE_RATE);
                    let voice = native.encode_reference(&pcm24)?;
                    if let Ok(mut cache) = self.voices.lock() {
                        if cache.len() >= 8 {
                            cache.clear();
                        }
                        cache.insert(key, voice.clone());
                    }
                    voice
                }
            }
        };

        let normalized = normalize_text_for_reverb(
        &request.text,
        &request.language,
        request.currency.as_deref(),
    )?;
        let prepared = text::prepare_text(&normalized);
        if prepared.is_empty() {
            return Err(anyhow!("text cannot be empty"));
        }
        let pieces = text::split_text(
            &prepared,
            &transcript,
            voice.pace_frames(),
            text::LONGEST_FRAMES,
            text::PIECE_FRAMES,
        );
        let sampler_config = sampler::SamplerConfig {
            steps: request.inference_steps,
            ..Default::default()
        };
        sampler_config.validate().map_err(|error| anyhow!(error))?;
        let seed = request.seed.unwrap_or_else(rand::random);
        let mut output: Vec<f32> = Vec::new();
        for (index, piece) in pieces.iter().enumerate() {
            let frames = text::estimate_frames(piece, &transcript, voice.pace_frames());
            if frames > MAX_PIECE_FRAMES {
                return Err(anyhow!(
                    "a single sentence is too long for reverb-tts (about 90 s of speech); add punctuation"
                ));
            }
            let ids = native.tokenize(&text::prompt(piece, &transcript, &request.language))?;
            let prefix = native.run_prefix(&ids, &voice)?;
            let mut rng = rand::rngs::StdRng::seed_from_u64(seed.wrapping_add(index as u64));
            let codes = native.generate_codes(&prefix, frames, &sampler_config, &mut rng)?;
            let pcm = native.decode(&codes, frames)?;
            let cut = pcm
                .len()
                .saturating_sub((END_CUT_SECS * f64::from(SAMPLE_RATE)) as usize);
            output.extend(audio::trim_silence(&pcm[..cut], SAMPLE_RATE, 0.1));
            if output.len() > MAX_SAMPLES {
                return Err(anyhow!("reverb-tts output exceeds the ten-minute bound"));
            }
        }
        let wav = crate::engine::encode_wav(&output, SAMPLE_RATE)?;
        Ok(SynthesisResult {
            wav,
            sample_rate: SAMPLE_RATE,
        })
    }
}

fn normalize_text_for_reverb(
    text: &str,
    language: &str,
    currency: Option<&str>,
) -> Result<String> {
    let Ok(locale) = language.parse::<SpeechLocale>() else {
        // textintel does not currently cover Italian or Polish; Reverb supports
        // them, so use the already Unicode-normalized source text there.
        return Ok(text.to_owned());
    };
    let mut options = SpeechOptions::new(locale);
    options.default_currency = currency.map(str::to_owned);
    options.max_input_chars = crate::engine::MAX_TEXT_CHARS;
    options.max_spans = crate::engine::MAX_TEXT_CHARS;
    options.decode_obfuscation = true;
    let normalized = normalize_for_speech(text, &options)
        .map_err(|error| anyhow!("speech normalization failed: {error}"))?;
    Ok(normalized.text)
}

fn resolve_reference_path(value: &str) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

fn validate_reference(pcm: &[f32], sample_rate: u32) -> Result<()> {
    if sample_rate == 0 || sample_rate > 192_000 {
        return Err(anyhow!(
            "reference sample rate {sample_rate} Hz is unsupported"
        ));
    }
    if pcm.is_empty() || pcm.iter().any(|sample| !sample.is_finite()) {
        return Err(anyhow!(
            "reference audio is empty or contains invalid samples"
        ));
    }
    let seconds = pcm.len() as f64 / f64::from(sample_rate);
    if !(REF_MIN_SECS..=REF_MAX_SECS).contains(&seconds) {
        return Err(anyhow!(
            "reference audio must be {REF_MIN_SECS:.0}-{REF_MAX_SECS:.0} seconds (got {seconds:.1}s)"
        ));
    }
    Ok(())
}

fn reference_key(pcm: &[f32], sample_rate: u32) -> String {
    let mut hasher = Sha256::new();
    hasher.update(sample_rate.to_le_bytes());
    for sample in pcm {
        hasher.update(sample.to_le_bytes());
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn read_reference_wav(path: &Path) -> Result<(Vec<f32>, u32)> {
    let mut reader = hound::WavReader::open(path)
        .with_context(|| format!("could not open reference WAV {}", path.display()))?;
    let spec = reader.spec();
    if spec.channels == 0 {
        return Err(anyhow!("reference WAV has no channels"));
    }
    let channels = spec.channels as usize;
    let flat: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .context("could not decode reference WAV")?,
        hound::SampleFormat::Int => {
            let scale = match spec.bits_per_sample {
                16 => 32_768.0,
                24 => 8_388_608.0,
                32 => 2_147_483_648.0,
                bits => {
                    return Err(anyhow!(
                        "reference WAV bit depth {bits} is unsupported; use 16/24/32-bit PCM or float WAV"
                    ))
                }
            };
            reader
                .samples::<i32>()
                .collect::<std::result::Result<Vec<_>, _>>()
                .context("could not decode reference WAV")?
                .into_iter()
                .map(|sample| sample as f32 / scale)
                .collect()
        }
    };
    let mono = flat
        .chunks(channels)
        .map(|frame| frame.iter().sum::<f32>() / frame.len() as f32)
        .collect();
    Ok((mono, spec.sample_rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_spanish_numbers() {
        let text = normalize_text_for_reverb("Tengo 12 libros.", "es", None).unwrap();
        assert!(text.contains("doce"), "unexpected normalized text: {text}");
    }

    #[test]
    fn keeps_unsupported_reverb_language_text() {
        assert_eq!(normalize_text_for_reverb("Ciao.", "it", None).unwrap(), "Ciao.");
    }

    #[test]
    fn validates_reference_duration() {
        assert!(validate_reference(&vec![0.0; 24_000], 24_000).is_err());
        assert!(validate_reference(&vec![0.0; 48_000], 24_000).is_ok());
    }
}
