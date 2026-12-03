//! CPU-only local speech-to-text with Fluid Speech Pro (FastConformer-TDT).
//! Model weights are CC BY 4.0.

pub mod manifest;
pub mod mel;
pub mod tdt;
pub mod vocab;

use std::path::Path;
use std::sync::Mutex;

use anyhow::{anyhow, Context, Result};
use serde::Serialize;

use crate::engine::{cached_file_valid, download_file, resample_reference, ManifestEntry};
use mel::Features;
use tdt::Tdt;
use vocab::Vocab;

pub const MODEL_ID: &str = "fluid-speech-pro";
pub const SAMPLE_RATE: u32 = 16_000;
pub const MAX_SECONDS: f32 = 30.0;
pub const SUPPORTED_LANGUAGES: &[&str] = &[
    "bg", "hr", "cs", "da", "nl", "en", "et", "fi", "fr", "de", "el", "hu", "it", "lv", "lt", "mt",
    "pl", "pt", "ro", "sk", "sl", "es", "sv", "ru", "uk",
];

#[derive(Debug, thiserror::Error)]
pub enum AsrError {
    #[error("{0}")]
    Io(String),
    #[error("{0}")]
    Decode(String),
    #[error("{0}")]
    Model(String),
    #[error("audio is {seconds:.1} s long; the limit is {limit:.1} s (split the recording first)")]
    TooLong { seconds: f32, limit: f32 },
    #[error("another transcription is already running")]
    Busy,
}

impl From<std::io::Error> for AsrError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Transcription {
    pub text: String,
    pub language: String,
    pub duration: f32,
}

fn check_duration(seconds: f32, limit: f32) -> std::result::Result<(), AsrError> {
    if !seconds.is_finite() || seconds <= 0.0 {
        return Err(AsrError::Decode("audio duration is invalid".into()));
    }
    if seconds > limit {
        return Err(AsrError::TooLong { seconds, limit });
    }
    Ok(())
}

fn validate_reader<R: std::io::Read>(
    reader: &hound::WavReader<R>,
) -> std::result::Result<u32, AsrError> {
    let spec = reader.spec();
    if !(1..=2).contains(&spec.channels) {
        return Err(AsrError::Decode(format!(
            "WAV has {} channels; mono or stereo is required",
            spec.channels
        )));
    }
    if spec.sample_rate == 0 || spec.bits_per_sample == 0 || spec.bits_per_sample > 64 {
        return Err(AsrError::Decode(
            "WAV has an invalid sample rate or bit depth".into(),
        ));
    }
    Ok(spec.sample_rate)
}

/// Decode WAV bytes into mono samples at their original sample rate.
pub fn decode_wav(bytes: &[u8]) -> std::result::Result<(Vec<f32>, u32), AsrError> {
    let mut reader = hound::WavReader::new(bytes)
        .map_err(|_| AsrError::Decode("input is not a decodable WAV file".into()))?;
    let rate = validate_reader(&reader)?;
    let spec = reader.spec();
    check_duration(reader.duration() as f32 / rate as f32, MAX_SECONDS)?;
    if reader.len() > 16_000_000 {
        return Err(AsrError::Decode("WAV has too many samples".into()));
    }
    let pcm: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| AsrError::Decode(format!("corrupt float WAV samples: {e}")))?,
        hound::SampleFormat::Int => {
            if spec.bits_per_sample > 32 {
                return Err(AsrError::Decode(
                    "integer WAV above 32 bits is unsupported".into(),
                ));
            }
            let scale = 2f32.powf(spec.bits_per_sample as f32 - 1.0);
            reader
                .samples::<i32>()
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| AsrError::Decode(format!("corrupt integer WAV samples: {e}")))?
                .into_iter()
                .map(|sample| sample as f32 / scale)
                .collect()
        }
    };
    let mono = if spec.channels == 2 {
        pcm.as_chunks::<2>()
            .0
            .iter()
            .map(|pair| (pair[0] + pair[1]) * 0.5)
            .collect()
    } else {
        pcm
    };
    Ok((mono, rate))
}

fn detect_language(text: &str) -> &'static str {
    let text = format!(" {} ", text.trim().to_lowercase());
    let has = |needle: &str| text.contains(needle);
    if has("ñ")
        || has("¿")
        || has("¡")
        || has(" el ")
        || has(" la ")
        || has(" hola ")
        || has(" una ")
        || has(" que ")
    {
        "es"
    } else if has("ç") || has("ê") || has("à") || has(" je ") || has(" nous ") {
        "fr"
    } else if has("ß") || has("ü") || has("ö") || has("ä") || has(" und ") || has(" ich ") {
        "de"
    } else if has("è") || has(" il ") || has(" non ") || has(" perché ") {
        "it"
    } else if has("ão") || has("õ") || has(" não ") || has(" você ") {
        "pt"
    } else if has("ą") || has("ę") || has("ł") || has(" ż") || has(" jest ") {
        "pl"
    } else if has(" the ") || has(" and ") || has(" is ") {
        "en"
    } else {
        "auto"
    }
}

pub struct AsrEngine {
    tdt: Mutex<Tdt>,
    vocab: Vocab,
}

impl AsrEngine {
    pub fn load(model_dir: &Path) -> Result<Self> {
        crate::engine::initialize_ort()?;
        let vocab = Vocab::parse(&std::fs::read_to_string(model_dir.join("vocab.txt"))?)?;
        let tdt = Tdt::open(model_dir, vocab.size())?;
        Ok(Self {
            tdt: Mutex::new(tdt),
            vocab,
        })
    }

    pub fn transcribe_wav(
        &self,
        wav: &[u8],
        language: Option<&str>,
    ) -> std::result::Result<Transcription, AsrError> {
        let (pcm, rate) = decode_wav(wav)?;
        let mono16 = resample_reference(&pcm, rate, SAMPLE_RATE);
        let duration = mono16.len() as f32 / SAMPLE_RATE as f32;
        check_duration(duration, MAX_SECONDS)?;
        let features: Features = mel::nemo_features(&mono16)?;
        let mut tdt = self.tdt.lock().map_err(|_| AsrError::Busy)?;
        let tokens = tdt.transcribe(&features, self.vocab.blank())?;
        drop(tdt);
        let text = self.vocab.decode(&tokens);
        let language = language
            .map(str::to_owned)
            .unwrap_or_else(|| detect_language(&text).to_owned());
        Ok(Transcription {
            text,
            language,
            duration,
        })
    }
}

pub fn ensure_models<F>(model_dir: &Path, on_progress: F) -> Result<()>
where
    F: Fn(f32),
{
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(30 * 60))
        .build()?;
    let total_bytes = manifest::FILES
        .iter()
        .map(|(_, size, _)| *size)
        .sum::<u64>()
        .max(1);
    let mut finished_bytes = 0_u64;
    for (path, size, sha256) in manifest::FILES.iter() {
        let expected = ManifestEntry {
            sha256: (*sha256).to_owned(),
            size: *size,
        };
        let destination = model_dir.join(path);
        if !cached_file_valid(&destination, &expected) {
            let base = finished_bytes;
            let file_size = expected.size;
            let report = &on_progress;
            download_file(
                &client,
                model_dir,
                path,
                &expected,
                manifest::REPO,
                manifest::REVISION,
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

pub fn validate_language(language: Option<&str>) -> Result<Option<String>> {
    let Some(language) = language.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let base = language
        .to_ascii_lowercase()
        .split('-')
        .next()
        .unwrap_or_default()
        .to_owned();
    if base == "auto" {
        return Ok(None);
    }
    if SUPPORTED_LANGUAGES.contains(&base.as_str()) {
        Ok(Some(base))
    } else {
        Err(anyhow!(
            "unsupported ASR language '{language}' (supported: {})",
            SUPPORTED_LANGUAGES.join(", ")
        ))
    }
}

pub fn encode_wav_16bit_mono(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::new(&mut buffer, spec).context("could not create WAV")?;
    for sample in samples {
        writer
            .write_sample((sample.clamp(-1.0, 1.0) * i16::MAX as f32).round_ties_even() as i16)
            .context("could not write WAV sample")?;
    }
    writer.finalize().context("could not finalize WAV")?;
    Ok(buffer.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_roundtrip_decodes_mono() {
        let wav = encode_wav_16bit_mono(&[0.0, 0.5, -0.5], 16_000).unwrap();
        let (pcm, rate) = decode_wav(&wav).unwrap();
        assert_eq!(rate, 16_000);
        assert_eq!(pcm.len(), 3);
        assert!(pcm[1] > 0.49 && pcm[2] < -0.49);
    }

    #[test]
    fn language_validation_uses_base_tags() {
        assert_eq!(
            validate_language(Some("es-PE")).unwrap().as_deref(),
            Some("es")
        );
        assert!(validate_language(Some("he")).is_err());
    }
}
