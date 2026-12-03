//! Audio download and local media-to-WAV conversion helpers.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::default::{get_codecs, get_probe};

use crate::engine::resample_reference;

pub const TARGET_SAMPLE_RATE: u32 = 24_000;
pub const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_INPUT_SECONDS: f64 = 600.0;

pub struct ConvertedAudio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: usize,
    pub source_duration: f64,
}

pub fn download_audio(url: &str, destination_dir: &Path) -> Result<(PathBuf, u64, Option<String>)> {
    let url = reqwest::Url::parse(url).map_err(|_| anyhow!("invalid audio URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(anyhow!("audio URL must use http or https"));
    }
    fs::create_dir_all(destination_dir)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()?;
    let response = client
        .get(url.clone())
        .send()
        .and_then(|response| response.error_for_status())
        .with_context(|| format!("could not download {url}"))?;
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(';').next().unwrap_or(value).trim().to_owned());
    if let Some(length) = response.content_length() {
        if length > MAX_DOWNLOAD_BYTES {
            return Err(anyhow!(
                "audio download is {} bytes; the limit is {} bytes",
                length,
                MAX_DOWNLOAD_BYTES
            ));
        }
    }
    let extension = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .and_then(|name| Path::new(name).extension())
        .and_then(|extension| extension.to_str())
        .map(sanitize_component)
        .filter(|extension| !extension.is_empty())
        .unwrap_or_else(|| "audio".to_owned());
    let stem = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .and_then(|name| Path::new(name).file_stem())
        .and_then(|stem| stem.to_str())
        .map(sanitize_component)
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "audio".to_owned());
    let path = destination_dir.join(format!(
        "{}-{}.{}",
        stem,
        uuid::Uuid::new_v4().simple(),
        extension
    ));
    let temporary = path.with_extension("download");
    let mut output = fs::File::create(&temporary)?;
    let mut limited = response.take(MAX_DOWNLOAD_BYTES + 1);
    let bytes = std::io::copy(&mut limited, &mut output)?;
    drop(output);
    if bytes == 0 || bytes > MAX_DOWNLOAD_BYTES {
        let _ = fs::remove_file(&temporary);
        return Err(anyhow!(
            "audio download is empty or exceeds the {} byte limit",
            MAX_DOWNLOAD_BYTES
        ));
    }
    fs::rename(&temporary, &path)?;
    Ok((path, bytes, content_type))
}

fn sanitize_component(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
        .take(48)
        .collect()
}

fn positive_seconds(seconds: f64) -> Option<f64> {
    (seconds.is_finite() && seconds > 0.0).then_some(seconds)
}

fn probe_container_duration(path: &Path) -> Result<Option<f64>> {
    let file = fs::File::open(path)
        .with_context(|| format!("could not open audio file {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|extension| extension.to_str()) {
        hint.with_extension(extension);
    }
    let format = get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|error| anyhow!("could not identify audio format: {error}"))?;
    let Some(track) = format.default_track(TrackType::Audio) else {
        return Ok(None);
    };
    if let (Some(time_base), Some(duration)) = (track.time_base, track.duration) {
        if let Some(seconds) = time_base
            .calc_duration(duration)
            .map(|time| time.as_secs_f64())
            .and_then(positive_seconds)
        {
            return Ok(Some(seconds));
        }
    }
    if let (Some(time_base), Some(duration)) =
        (format.media_info().time_base, format.media_info().duration)
    {
        if let Some(seconds) = time_base
            .calc_duration(duration)
            .map(|time| time.as_secs_f64())
            .and_then(positive_seconds)
        {
            return Ok(Some(seconds));
        }
    }
    if let (Some(frames), Some(rate)) = (
        track.num_frames,
        track
            .codec_params
            .as_ref()
            .and_then(|params| params.audio())
            .and_then(|params| params.sample_rate),
    ) {
        if rate > 0 {
            return Ok(positive_seconds(frames as f64 / f64::from(rate)));
        }
    }
    Ok(None)
}

/// Report the source duration so the UI can size its trim slider without
/// requiring any engine. Container metadata answers immediately for normal
/// files; only streams without duration metadata fall back to full decoding.
pub fn probe_audio_duration(path: &Path) -> Result<f64> {
    if let Some(seconds) = probe_container_duration(path)? {
        return Ok(seconds);
    }
    let converted = decode_and_resample(path, 0.0, None)?;
    Ok(converted.source_duration)
}

/// Encode mono f32 samples as a 16-bit PCM WAV so the interface can preview
/// exactly the trimmed region in a plain audio element.
pub fn encode_wav_pcm16(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for sample in samples {
        let clamped = sample.clamp(-1.0, 1.0);
        let value = (clamped * f32::from(i16::MAX)) as i16;
        wav.extend_from_slice(&value.to_le_bytes());
    }
    wav
}

/// Reduce mono samples to normalized peak buckets for the waveform display.
/// Each bucket is the loudest absolute amplitude in its slice, scaled so the
/// loudest bucket of the file is 1.0 — silence stays a flat line at 0.
pub fn waveform_peaks(samples: &[f32], buckets: usize) -> Vec<f32> {
    if samples.is_empty() || buckets == 0 {
        return Vec::new();
    }
    let mut peaks = Vec::with_capacity(buckets);
    let chunk = samples.len().max(1) as f64 / buckets as f64;
    let mut loudest = 0.0_f32;
    for index in 0..buckets {
        let start = (index as f64 * chunk) as usize;
        let end = (((index + 1) as f64 * chunk) as usize).min(samples.len());
        let peak = samples[start..end.max(start + 1).min(samples.len())]
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        peaks.push(peak);
        loudest = loudest.max(peak);
    }
    if loudest > 0.0 {
        for peak in &mut peaks {
            *peak /= loudest;
        }
    }
    peaks
}

/// Decode the first audio track, mix it to mono, trim it, and resample to 24 kHz.
pub fn decode_and_resample(
    path: &Path,
    start_seconds: f64,
    duration_seconds: Option<f64>,
) -> Result<ConvertedAudio> {
    if !start_seconds.is_finite() || start_seconds < 0.0 {
        return Err(anyhow!("startSeconds must be a non-negative number"));
    }
    if let Some(duration) = duration_seconds {
        if !duration.is_finite() || duration <= 0.0 || duration > MAX_INPUT_SECONDS {
            return Err(anyhow!(
                "durationSeconds must be between 0 and {MAX_INPUT_SECONDS}"
            ));
        }
    }
    let file = fs::File::open(path)
        .with_context(|| format!("could not open audio file {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|extension| extension.to_str()) {
        hint.with_extension(extension);
    }
    let mut format = get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|error| anyhow!("could not identify audio format: {error}"))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| anyhow!("media file has no decodable audio track"))?;
    let codec_params = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .ok_or_else(|| anyhow!("audio track is missing codec parameters"))?;
    let mut decoder = get_codecs()
        .make_audio_decoder(codec_params, &AudioDecoderOptions::default())
        .map_err(|error| anyhow!("could not create audio decoder: {error}"))?;
    let track_id = track.id;

    let mut mono: Vec<f32> = Vec::new();
    let mut decoded_frames = 0usize;
    let mut sample_rate = codec_params.sample_rate.unwrap_or(0);
    let mut channels = codec_params
        .channels
        .as_ref()
        .map(|channels| channels.count())
        .unwrap_or(0);
    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(error) => return Err(anyhow!("could not read media packet: {error}")),
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                let spec = decoded.spec().clone();
                sample_rate = spec.rate();
                channels = spec.channels().count();
                if channels == 0 {
                    return Err(anyhow!("audio track has no channels"));
                }
                let count = decoded.samples_interleaved();
                let mut packet_samples = vec![0.0; count];
                decoded.copy_to_slice_interleaved(&mut packet_samples);
                let rate = f64::from(sample_rate);
                let start_frame = (start_seconds * rate).round_ties_even() as usize;
                let end_frame = duration_seconds
                    .map(|duration| start_frame + (duration * rate).round_ties_even() as usize);
                let selection_done = end_frame.is_some_and(|end| decoded_frames >= end);
                for frame in packet_samples.chunks_exact(channels) {
                    let frame_index = decoded_frames;
                    decoded_frames += 1;
                    if selection_done || frame_index < start_frame {
                        continue;
                    }
                    if end_frame.is_some_and(|end| frame_index >= end) {
                        continue;
                    }
                    mono.push(frame.iter().sum::<f32>() / frame.len() as f32);
                }
                if duration_seconds.is_none() && decoded_frames as f64 / rate > MAX_INPUT_SECONDS {
                    return Err(anyhow!(
                        "input audio exceeds the {} minute conversion limit",
                        MAX_INPUT_SECONDS / 60.0
                    ));
                }
            }
            Err(SymphoniaError::DecodeError(_)) | Err(SymphoniaError::ResetRequired) => continue,
            Err(SymphoniaError::IoError(error))
                if error.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break
            }
            Err(error) => return Err(anyhow!("could not decode audio: {error}")),
        }
    }
    if sample_rate == 0 || channels == 0 || decoded_frames == 0 {
        return Err(anyhow!("no audio samples could be decoded"));
    }
    let source_duration = decoded_frames as f64 / f64::from(sample_rate);
    if mono.is_empty() {
        return Err(anyhow!("startSeconds is beyond the end of the audio"));
    }
    if mono.iter().any(|sample| !sample.is_finite()) {
        return Err(anyhow!("decoded audio contains invalid samples"));
    }
    let output = resample_reference(&mono, sample_rate, TARGET_SAMPLE_RATE);
    Ok(ConvertedAudio {
        samples: output,
        sample_rate: TARGET_SAMPLE_RATE,
        channels: 1,
        source_duration,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_stereo_wav_to_trimmed_24khz_mono() {
        let path = std::env::temp_dir().join(format!(
            "tts-convert-test-{}.wav",
            uuid::Uuid::new_v4().simple()
        ));
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        {
            let mut writer = hound::WavWriter::create(&path, spec).unwrap();
            for index in 0..48_000 {
                writer.write_sample((index % 200) as i16).unwrap();
                writer.write_sample((index % 200) as i16).unwrap();
            }
            writer.finalize().unwrap();
        }
        let converted = decode_and_resample(&path, 1.0, Some(2.0)).unwrap();
        let _ = fs::remove_file(path);
        assert_eq!(converted.sample_rate, TARGET_SAMPLE_RATE);
        assert_eq!(converted.channels, 1);
        assert!((converted.source_duration - 3.0).abs() < 0.02);
        assert!((converted.samples.len() as f64 / 24_000.0 - 2.0).abs() < 0.02);
    }

    #[test]
    fn sanitizes_file_components() {
        assert_eq!(sanitize_component("a b/c?.mp3"), "abcmp3");
    }

    #[test]
    #[test]
    fn wav_encoder_writes_a_valid_pcm_header() {
        let samples = vec![0.0_f32, 0.5, -0.5, 1.0];
        let wav = encode_wav_pcm16(&samples, 24_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 24_000);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(wav.len(), 44 + samples.len() * 2);
        // A full-scale sample lands at i16::MAX without wrapping.
        let last = i16::from_le_bytes([wav[wav.len() - 2], wav[wav.len() - 1]]);
        assert_eq!(last, i16::MAX);
    }

    #[test]
    fn waveform_peaks_normalize_to_the_loudest_bucket() {
        let mut samples = vec![0.0_f32; 1000];
        samples[100] = 0.5;
        samples[900] = -1.0;
        let peaks = waveform_peaks(&samples, 10);
        assert_eq!(peaks.len(), 10);
        assert!((peaks[9] - 1.0).abs() < 0.001);
        assert!((peaks[1] - 0.5).abs() < 0.001);
        assert_eq!(peaks[5], 0.0);
        assert!(waveform_peaks(&[], 10).is_empty());
    }

    fn probes_wav_duration_from_container_metadata() {
        let path = std::env::temp_dir().join(format!(
            "tts-probe-test-{}.wav",
            uuid::Uuid::new_v4().simple()
        ));
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        {
            let mut writer = hound::WavWriter::create(&path, spec).unwrap();
            for index in 0..40_000 {
                writer.write_sample((index % 200) as i16).unwrap();
            }
            writer.finalize().unwrap();
        }
        let seconds = probe_audio_duration(&path).unwrap();
        let _ = fs::remove_file(path);
        assert!((seconds - 2.5).abs() < 0.02);
    }
}
