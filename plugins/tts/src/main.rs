#![forbid(unsafe_code)]
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

//! Direct local text-to-speech integration.
//!
//! This plugin embeds the speech engine library in its own isolated process. It
//! deliberately has no HTTP server, WebSocket transport, token flow, admin
//! account, or server-side playback queue: synthesis produces a WAV inside
//! the plugin data directory and playback is delegated to TikTools through
//! an `audio-play` host intent.

use std::collections::HashMap;
use std::collections::VecDeque;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime},
};

mod asr;
mod audioio;
mod engine;
mod gpu;
mod references;
mod reverb;

use asr::AsrEngine;
use engine::{SynthesisRequest, TtsEngine};
use reverb::ReverbEngine;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tiktools_audio_rodio::{AudioEngine, Overlap};
use tiktools_plugin_sdk::prelude::*;

const DEFAULT_INFERENCE_STEPS: usize = 5;
const GENERATED_MAX_AGE: Duration = Duration::from_secs(60 * 60);
const GENERATED_MAX_BYTES: u64 = 64 * 1024 * 1024;
enum LoadedEngine {
    Supertonic(Arc<TtsEngine>),
    Reverb(Arc<ReverbEngine>),
}

impl Clone for LoadedEngine {
    fn clone(&self) -> Self {
        match self {
            Self::Supertonic(engine) => Self::Supertonic(Arc::clone(engine)),
            Self::Reverb(engine) => Self::Reverb(Arc::clone(engine)),
        }
    }
}

impl LoadedEngine {
    fn provider_id(&self) -> &'static str {
        match self {
            Self::Supertonic(engine) => engine.provider_id(),
            Self::Reverb(_) => reverb::PROVIDER_ID,
        }
    }

    fn voices(&self) -> Vec<String> {
        match self {
            Self::Supertonic(engine) => engine.voices().map(str::to_owned).collect(),
            Self::Reverb(_) => vec!["clone".to_owned()],
        }
    }

    fn synthesize(&self, request: &SynthesisRequest) -> anyhow::Result<engine::SynthesisResult> {
        match self {
            Self::Supertonic(engine) => engine.synthesize(request),
            Self::Reverb(engine) => engine.synthesize(request),
        }
    }
}

/// Preparation progress state machine. Residency is separate: every engine
/// that finishes loading moves into the `engines` map and stays available, so
/// supertonic (chat) and reverb-tts (special events) can serve speech without
/// reloading. Only one preparation runs at a time; others wait their turn.
#[derive(Clone, Default)]
enum EngineState {
    #[default]
    Idle,
    Downloading {
        provider: String,
        progress: f32,
    },
    Loading {
        provider: String,
    },
    Ready {
        provider: String,
    },
    Failed {
        provider: String,
        error: String,
    },
}

fn state_provider(state: &EngineState) -> Option<&str> {
    match state {
        EngineState::Downloading { provider, .. }
        | EngineState::Loading { provider }
        | EngineState::Ready { provider }
        | EngineState::Failed { provider, .. } => Some(provider),
        EngineState::Idle => None,
    }
}

#[derive(Clone, Default)]
enum AsrState {
    #[default]
    Idle,
    Downloading {
        progress: f32,
    },
    Loading,
    Ready(Arc<AsrEngine>),
    Failed(String),
}

/// Playback handed off from synthesis workers to the main loop: synthesis is
/// slow (reverb diffuses for minutes), so it runs off the dispatch thread and
/// `poll` — which the host calls constantly — performs the actual play.
struct PendingPlay {
    path: String,
    volume: f32,
    overlap: Overlap,
}

#[derive(Default)]
struct LocalTtsPlugin {
    state: Arc<Mutex<EngineState>>,
    engines: Arc<Mutex<HashMap<String, LoadedEngine>>>,
    prepare_turn: Arc<Mutex<()>>,
    synth_turn: Arc<Mutex<()>>,
    pending_plays: Arc<Mutex<VecDeque<PendingPlay>>>,
    pending_logs: Arc<Mutex<VecDeque<String>>>,
    synthesis_failure: Arc<Mutex<Option<String>>>,
    asr_state: Arc<Mutex<AsrState>>,
    audio: AudioEngine,
    data_dir: Option<PathBuf>,
    progress_fingerprint: Option<String>,
}

impl Plugin for LocalTtsPlugin {
    fn initialize(&mut self, _context: &PluginContext) -> PluginResult<()> {
        let data_dir = scoped_data_dir(&tiktools_plugin_sdk::process::data_dir()?);
        fs::create_dir_all(data_dir.join("models")).map_err(|error| {
            PluginError::other(format!("could not create model directory: {error}"))
        })?;
        fs::create_dir_all(data_dir.join("generated")).map_err(|error| {
            PluginError::other(format!("could not create generated directory: {error}"))
        })?;
        self.data_dir = Some(data_dir);
        Ok(())
    }

    fn action(&mut self, _context: &PluginContext, call: ActionCall) -> PluginResult<ActionResult> {
        match call.action_type() {
            Some("tts.prepare") => self.prepare(&call),
            Some("tts.status") => self.status(&call),
            Some("tts.speak") => self.speak(&call),
            Some("tts.audio-play") => self.play_audio(call.config()),
            Some("tts.audio-pause") => self.pause_audio(),
            Some("tts.audio-resume") => self.resume_audio(),
            Some("tts.audio-stop") => self.stop_audio(),
            Some("tts.audio-download") => self.audio_download(call.config()),
            Some("tts.audio-probe") => self.audio_probe(call.config()),
            Some("tts.audio-waveform") => self.audio_waveform(call.config()),
            Some("tts.audio-preview") => self.audio_preview(call.config()),
            Some("tts.model-delete") => self.model_delete(call.config()),
            Some("tts.audio-convert") => self.audio_convert(call.config()),
            Some("tts.asr-prepare") => self.asr_prepare(),
            Some("tts.asr-status") => self.asr_status(),
            Some("tts.asr-transcribe") => self.asr_transcribe(call.config()),
            Some("tts.reference-prepare") => self.reference_prepare(call.config()),
            Some("tts.reference-upload") => self.reference_upload(call.config()),
            Some("tts.reference-list") => self.reference_list(),
            Some("tts.voice-list") => self.voice_list(),
            Some("tts.reference-delete") => self.reference_delete(call.config()),
            Some("tts.doctor") => self.doctor(),
            Some("tts.quickstart") => self.quickstart(call.config()),
            Some(action) => Err(PluginError::unsupported(action)),
            None => Err(PluginError::invalid_request("action has no typeId")),
        }
    }

    fn poll(&mut self, _context: &PluginContext) -> PluginResult<PollResult> {
        let mut result = PollResult::default();
        // Play what finished synthesizing since the last poll. Playback stays
        // on the dispatch thread because AudioEngine is not thread-safe, and
        // the host polls constantly, so the added latency is one interval.
        let plays: Vec<PendingPlay> = self
            .pending_plays
            .lock()
            .map(|mut queue| queue.drain(..).collect())
            .unwrap_or_default();
        for play in plays {
            match self
                .audio
                .play_file(Path::new(&play.path), play.volume, play.overlap)
            {
                Ok(outcome) if outcome.played => {
                    result.logs.push(format!("playing {}", play.path));
                }
                Ok(outcome) => {
                    result.logs.push(format!(
                        "playback skipped for {} ({})",
                        play.path,
                        outcome.reason.unwrap_or("unknown")
                    ));
                }
                Err(error) => {
                    result
                        .logs
                        .push(format!("playback failed for {}: {error}", play.path));
                }
            }
        }
        let logs: Vec<String> = self
            .pending_logs
            .lock()
            .map(|mut queue| queue.drain(..).collect())
            .unwrap_or_default();
        result.logs.extend(logs);
        if let Some(event) = self.progress_event()? {
            result.events.push(event);
        }
        Ok(result)
    }
}

impl LocalTtsPlugin {
    /// Edge-triggered progress reporting for the host-wide progress toast:
    /// the host republishes `plugin.progress` poll events on its domain topic,
    /// so emitting only meaningful transitions keeps the toast quiet in steady
    /// state while downloads stream one update per integer percent.
    fn progress_event(&mut self) -> PluginResult<Option<PluginEvent>> {
        let engine = self.engine_state()?;
        let asr = self.asr_state_snapshot()?;
        let synthesis_failure = self
            .synthesis_failure
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        let report = if let Some(failure) = synthesis_failure {
            Some(("failed", None, failure))
        } else {
            select_progress_report(&engine, &asr)
        };
        let Some((status, progress, message)) = report else {
            self.progress_fingerprint = None;
            return Ok(None);
        };
        let bucket = progress
            .map(|value| ((value * 100.0).round() as u32).to_string())
            .unwrap_or_else(|| "-".to_owned());
        let fingerprint = format!("{status}|{bucket}|{message}");
        if self.progress_fingerprint.as_deref() == Some(fingerprint.as_str()) {
            return Ok(None);
        }
        self.progress_fingerprint = Some(fingerprint);
        let mut data = json!({
            "status": status,
            "message": message,
        });
        if let Some(progress) = progress {
            data["progress"] = json!(progress);
        }
        Ok(Some(PluginEvent {
            event_type: "plugin.progress".to_owned(),
            data,
        }))
    }

    fn prepare(&mut self, call: &ActionCall) -> PluginResult<ActionResult> {
        let provider = provider_name(call.config(), "supertonic")?;
        self.start_preparation(&provider)?;
        let resident = self
            .engines
            .lock()
            .map_err(|_| PluginError::other("engines lock poisoned"))?
            .get(provider.as_str())
            .cloned();
        match resident {
            Some(engine) => Ok(ActionResult::summary("Local TTS is ready").result(json!({
                "ready": true,
                "provider": engine.provider_id(),
                "voices": engine.voices(),
            }))),
            None => {
                let state = self.engine_state()?;
                Ok(ActionResult::summary(preparation_summary(&state))
                    .result(preparation_result(&state)))
            }
        }
    }

    fn status(&mut self, call: &ActionCall) -> PluginResult<ActionResult> {
        let requested_provider = provider_name(call.config(), "supertonic")?;
        let data_dir = self.data_dir()?;
        let model_dir = data_dir.join("models");
        let generated_dir = data_dir.join("generated");
        let generated_files = fs::read_dir(&generated_dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.path().is_file())
                    .count()
            })
            .unwrap_or_default();
        let cached = provider_models_cached(requested_provider.as_str(), &model_dir);
        let state = self.engine_state()?;
        let engines = self
            .engines
            .lock()
            .map_err(|_| PluginError::other("engines lock poisoned"))?;
        let resident = engines.get(requested_provider.as_str());
        let ready = resident.is_some();
        let provider_preparing = state_provider(&state) == Some(requested_provider.as_str())
            && matches!(
                state,
                EngineState::Downloading { .. }
                    | EngineState::Loading { .. }
                    | EngineState::Failed { .. }
            );
        let reported_state = if provider_preparing {
            state.clone()
        } else if ready {
            EngineState::Ready {
                provider: requested_provider.clone(),
            }
        } else {
            EngineState::Idle
        };
        let voices = resident
            .map(|engine| {
                engine
                    .voices()
                    .into_iter()
                    .map(Value::String)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        drop(engines);
        Ok(ActionResult::summary(if ready {
            "Local TTS is ready".to_owned()
        } else {
            preparation_summary(&reported_state)
        })
        .result(json!({
            "provider": requested_provider,
            "ready": ready,
            "cached": cached,
            "voices": voices,
            "modelDir": model_dir,
            "generatedDir": generated_dir,
            "generatedFiles": generated_files,
            "preparation": preparation_result(&reported_state),
        })))
    }

    fn speak(&mut self, call: &ActionCall) -> PluginResult<ActionResult> {
        let mut rendered = Value::Object(call.config().clone());
        render_templates(&mut rendered, &call.event);
        let config = rendered.as_object().expect("config object");
        let text = required_string(config, "text")?;
        let text = strip_prefix(&text, optional_string(config, "stripPrefix").as_deref());
        if text.is_empty() {
            return Err(PluginError::invalid_request(
                "text is empty after stripPrefix",
            ));
        }

        // Voice values may carry the provider as a prefix (`supertonic:F1`,
        // `reverb:<reference-id>`) — the shape the unified voice dropdown
        // produces. A reverb prefix doubles as the voice reference, so the
        // action needs neither a provider select nor a separate reference
        // field; bare legacy values fall back to the provider field.
        let raw_voice = optional_string(config, "voice");
        let mut config_reference = optional_string(config, "reference");
        let (prefixed_provider, voice) = match raw_voice.as_deref() {
            Some(value) if value.starts_with("supertonic:") => (
                Some("supertonic".to_owned()),
                value["supertonic:".len()..].to_owned(),
            ),
            Some(value) if value.starts_with("reverb:") => {
                let id = &value["reverb:".len()..];
                if config_reference.is_none() && !id.is_empty() {
                    config_reference = Some(id.to_owned());
                }
                (Some(reverb::PROVIDER_ID.to_owned()), "clone".to_owned())
            }
            Some(value) => (None, value.to_owned()),
            None => (None, "F1".to_owned()),
        };
        let provider = match prefixed_provider {
            Some(provider) => provider,
            None => provider_name(config, "supertonic")?,
        };
        let voice = voice;
        let configured_language = optional_string(config, "language");
        let inference_steps = optional_u64(config, "inferenceSteps")
            .unwrap_or(DEFAULT_INFERENCE_STEPS as u64) as usize;
        let volume = optional_f32(config, "volume").unwrap_or(1.0);
        if !volume.is_finite() || !(0.0..=1.0).contains(&volume) {
            return Err(PluginError::invalid_request(
                "volume must be between 0 and 1",
            ));
        }
        let overlap = match optional_string(config, "overlap").as_deref() {
            None | Some("allow") => Overlap::Allow,
            Some("restart") => Overlap::Restart,
            Some("drop") => Overlap::Drop,
            Some(value) => {
                return Err(PluginError::invalid_request(format!(
                    "unsupported overlap mode: {value}"
                )));
            }
        };

        let store_reference = match config_reference {
            Some(id) => {
                if provider != reverb::PROVIDER_ID {
                    return Err(PluginError::invalid_request(
                        "voice references are only used by provider reverb-tts",
                    ));
                }
                let voices_dir = self.data_dir()?.join("references/voices");
                let Some(loaded) = references::resolve_reference(&voices_dir, &id) else {
                    return Err(PluginError::invalid_request(format!(
                        "unknown voice reference '{id}'; run reference-list to inspect the store"
                    )));
                };
                Some(loaded)
            }
            None => None,
        };
        // Chat automations never carry a reference: fall back to the most
        // recently uploaded voice so reverb can speak without extra wiring.
        let fallback_reference = if provider == reverb::PROVIDER_ID
            && store_reference.is_none()
            && optional_string(config, "referenceAudio").is_none()
        {
            references::default_reference(&self.data_dir()?.join("references/voices"))
        } else {
            None
        };
        let active_reference = store_reference.as_ref().or(fallback_reference.as_ref());
        let reference_audio = optional_string(config, "referenceAudio")
            .or_else(|| active_reference.map(|(_, path)| path.to_string_lossy().into_owned()));
        let reference_transcript = optional_string(config, "referenceTranscript").or_else(|| {
            active_reference
                .map(|(meta, _)| meta.transcript.clone())
                .filter(|value| !value.is_empty())
        });
        let language = configured_language
            .or_else(|| {
                active_reference
                    .map(|(meta, _)| meta.language.clone())
                    .filter(|value| reverb::LANGUAGES.contains(&value.as_str()))
            })
            .unwrap_or_else(|| "en".to_owned());

        let currency = optional_string(config, "currency")
            .map(|value| value.trim().to_ascii_uppercase())
            .filter(|value| !value.is_empty());
        let request = SynthesisRequest {
            text,
            currency,
            language,
            voice,
            inference_steps,
            reference_audio,
            reference_transcript,
            seed: optional_u64(config, "seed"),
        };
        request
            .validate()
            .map_err(|error| PluginError::invalid_request(error.to_string()))?;

        // Kick preparation if needed, then hand the synthesis to a worker:
        // reverb diffuses for minutes and the dispatch thread must stay free
        // to answer host polls, or the host restarts the plugin mid-synthesis
        // ("plugin generation changed"). The finished WAV is queued for the
        // next poll, which performs the playback on the main thread.
        self.start_preparation(&provider)?;
        let engines = Arc::clone(&self.engines);
        let turn = Arc::clone(&self.synth_turn);
        let pending_plays = Arc::clone(&self.pending_plays);
        let pending_logs = Arc::clone(&self.pending_logs);
        let synthesis_failure = Arc::clone(&self.synthesis_failure);
        let data_dir = self.data_dir()?;
        let provider_owned = provider.clone();
        thread::Builder::new()
            .name(format!("tts-{provider}-synthesis"))
            .spawn(move || {
                let fail = |message: String| {
                    if let Ok(mut slot) = synthesis_failure.lock() {
                        *slot = Some(message.clone());
                    }
                    if let Ok(mut queue) = pending_logs.lock() {
                        queue.push_back(message);
                    }
                };
                // Wait for the engine outside the synthesis turn so a model
                // download does not stall speeches that are already possible.
                let deadline = Instant::now() + Duration::from_secs(600);
                let engine = loop {
                    let resident = engines
                        .lock()
                        .ok()
                        .and_then(|engines| engines.get(provider_owned.as_str()).cloned());
                    if let Some(engine) = resident {
                        break Some(engine);
                    }
                    if Instant::now() >= deadline {
                        break None;
                    }
                    thread::sleep(Duration::from_millis(250));
                };
                let Some(engine) = engine else {
                    fail(format!(
                        "speech synthesis failed: {provider_owned} model is not ready; run prepare and wait"
                    ));
                    return;
                };
                let _turn = turn.lock();
                match engine.synthesize(&request) {
                    Ok(output) => {
                        let generated_dir = data_dir.join("generated");
                        prune_generated(&generated_dir);
                        match write_wav(&generated_dir, &output.wav) {
                            Ok(path) => {
                                if let Ok(mut queue) = pending_logs.lock() {
                                    queue.push_back(format!(
                                        "synthesized {} bytes at {} Hz with {}",
                                        output.wav.len(),
                                        output.sample_rate,
                                        engine.provider_id()
                                    ));
                                }
                                if let Ok(mut queue) = pending_plays.lock() {
                                    queue.push_back(PendingPlay {
                                        path: path.to_string_lossy().into_owned(),
                                        volume,
                                        overlap,
                                    });
                                }
                            }
                            Err(error) => fail(format!("could not write synthesized audio: {error}")),
                        }
                    }
                    Err(error) => fail(format!("speech synthesis failed: {error}")),
                }
            })
            .map_err(|error| PluginError::other(format!("could not start synthesis worker: {error}")))?;

        Ok(ActionResult::summary(format!(
            "Speech synthesis queued for {provider}; it plays when ready"
        ))
        .result(json!({
            "provider": provider,
            "queued": true,
        })))
    }

    fn audio_download(&mut self, config: &Map<String, Value>) -> PluginResult<ActionResult> {
        let url = required_string(config, "url")?;
        let download_dir = self.data_dir()?.join("references/downloads");
        let (path, bytes, content_type) = audioio::download_audio(&url, &download_dir)
            .map_err(|error| PluginError::other(format!("audio download failed: {error}")))?;
        Ok(ActionResult::summary("Audio downloaded").result(json!({
            "path": path,
            "bytes": bytes,
            "contentType": content_type,
        })))
    }

    fn audio_convert(&mut self, config: &Map<String, Value>) -> PluginResult<ActionResult> {
        let (path, converted, bytes) = self.convert_audio(config, false)?;
        Ok(
            ActionResult::summary("Audio converted to WAV").result(json!({
                "path": path,
                "bytes": bytes,
                "sampleRate": converted.sample_rate,
                "channels": converted.channels,
                "sourceDuration": converted.source_duration,
                "duration": converted.samples.len() as f64 / f64::from(converted.sample_rate),
            })),
        )
    }

    /// Report the source duration of a local path or URL without decoding or
    /// requiring any engine: the UI uses it to size the trim slider.
    fn audio_probe(&mut self, config: &Map<String, Value>) -> PluginResult<ActionResult> {
        let input = self.resolve_audio_input(config)?;
        let cleanup_download = optional_string(config, "url").is_some();
        let probed = audioio::probe_audio_duration(&input);
        if cleanup_download {
            let _ = fs::remove_file(&input);
        }
        let seconds =
            probed.map_err(|error| PluginError::other(format!("audio probe failed: {error}")))?;
        Ok(
            ActionResult::summary(format!("Audio duration {:.1}s", seconds)).result(json!({
                "duration": seconds,
            })),
        )
    }

    /// Decode once and return normalized waveform peaks plus the real source
    /// duration; the trim visualization draws this instead of a blind ruler.
    fn audio_waveform(&mut self, config: &Map<String, Value>) -> PluginResult<ActionResult> {
        let input = self.resolve_audio_input(config)?;
        let cleanup_download = optional_string(config, "url").is_some();
        let decoded = audioio::decode_and_resample(&input, 0.0, None);
        if cleanup_download {
            let _ = fs::remove_file(&input);
        }
        let decoded = decoded
            .map_err(|error| PluginError::other(format!("audio waveform failed: {error}")))?;
        let peaks = audioio::waveform_peaks(&decoded.samples, 240);
        Ok(
            ActionResult::summary(format!("Waveform {:.1}s", decoded.source_duration)).result(
                json!({
                    "duration": decoded.source_duration,
                    "sampleRate": decoded.sample_rate,
                    "peaks": peaks,
                }),
            ),
        )
    }

    /// Decode and trim the exact selected region, returning a base64 PCM WAV
    /// so the interface can play what the reference will actually contain.
    fn audio_preview(&mut self, config: &Map<String, Value>) -> PluginResult<ActionResult> {
        let input = self.resolve_audio_input(config)?;
        let cleanup_download = optional_string(config, "url").is_some();
        let start = optional_f64(config, "startSeconds").unwrap_or(0.0);
        let duration = optional_f64(config, "durationSeconds");
        let decoded = audioio::decode_and_resample(&input, start, duration);
        if cleanup_download {
            let _ = fs::remove_file(&input);
        }
        let decoded = decoded
            .map_err(|error| PluginError::other(format!("audio preview failed: {error}")))?;
        let wav = audioio::encode_wav_pcm16(&decoded.samples, decoded.sample_rate);
        Ok(ActionResult::summary("Preview rendered").result(json!({
            "wavBase64": base64_encode(&wav),
            "bytes": wav.len(),
            "sampleRate": decoded.sample_rate,
            "duration": decoded.samples.len() as f64 / f64::from(decoded.sample_rate),
        })))
    }

    /// Delete the downloaded model files of one provider or the ASR runtime.
    /// This only removes the on-disk cache: an engine already loaded keeps
    /// running from memory, and the next prepare downloads the files again.
    fn model_delete(&mut self, config: &Map<String, Value>) -> PluginResult<ActionResult> {
        let target = optional_string(config, "target")
            .ok_or_else(|| PluginError::invalid_request("model-delete needs a target"))?;
        let model_dir = self.data_dir()?.join("models");
        let removed = match target.as_str() {
            "supertonic" => {
                // Supertonic files live flat in the models root; the asr/ and
                // reverb-tts/ subdirectories belong to the other runtimes.
                let mut count = 0_u64;
                if let Ok(entries) = fs::read_dir(&model_dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_file() && fs::remove_file(&path).is_ok() {
                            count += 1;
                        }
                    }
                }
                count
            }
            "reverb-tts" | "asr" => {
                let dir = model_dir.join(&target);
                if dir.is_dir() {
                    fs::remove_dir_all(&dir).map_err(|error| {
                        PluginError::other(format!("could not delete {target} models: {error}"))
                    })?;
                    1
                } else {
                    0
                }
            }
            other => {
                return Err(PluginError::invalid_request(format!(
                    "unsupported model target '{other}'; use supertonic, reverb-tts or asr"
                )))
            }
        };
        Ok(
            ActionResult::summary(format!("Deleted {target} model cache")).result(json!({
                "target": target,
                "removed": removed,
            })),
        )
    }

    fn reference_prepare(&mut self, config: &Map<String, Value>) -> PluginResult<ActionResult> {
        let (path, converted, bytes) = self.convert_audio(config, true)?;
        let engine = self.ready_asr_engine()?;
        let language = asr::validate_language(optional_string(config, "language").as_deref())
            .map_err(|error| PluginError::invalid_request(error.to_string()))?;
        let wav = fs::read(&path).map_err(|error| {
            PluginError::other(format!("could not read converted WAV: {error}"))
        })?;
        let transcription = engine
            .transcribe_wav(&wav, language.as_deref())
            .map_err(|error| PluginError::other(format!("ASR transcription failed: {error}")))?;
        let transcript = transcription.text.trim().to_owned();
        let reverb_language = language
            .as_deref()
            .filter(|value| reverb::LANGUAGES.contains(value))
            .or(
                if reverb::LANGUAGES.contains(&transcription.language.as_str()) {
                    Some(transcription.language.as_str())
                } else {
                    None
                },
            )
            .ok_or_else(|| {
                PluginError::invalid_request(format!(
                    "ASR language '{}' is not supported by reverb-tts; pass language as one of {}",
                    transcription.language,
                    reverb::LANGUAGES.join(", ")
                ))
            })?;
        if transcript.is_empty() {
            return Err(PluginError::other(
                "ASR produced an empty reference transcript",
            ));
        }
        let path_string = path.to_string_lossy().into_owned();
        Ok(
            ActionResult::summary("Reference audio and transcript prepared").result(json!({
                "referenceAudio": path_string,
                "referenceTranscript": transcript,
                "language": transcription.language,
                "duration": transcription.duration,
                "sampleRate": converted.sample_rate,
                "sourceDuration": converted.source_duration,
                "bytes": bytes,
                "speakConfig": {
                    "provider": reverb::PROVIDER_ID,
                    "referenceAudio": path_string,
                    "referenceTranscript": transcript,
                    "language": reverb_language,
                },
            })),
        )
    }

    /// Stores a named voice reference end-to-end: decode/convert the input,
    /// resolve the transcript (explicit or ASR), and persist audio plus
    /// metadata in the voice store so `speak` can select it by id. This is the
    /// upload path both the CLI and the plugin UI use; bytes never travel
    /// through the host because the plugin process reads local files directly.
    fn reference_upload(&mut self, config: &Map<String, Value>) -> PluginResult<ActionResult> {
        let name = required_string(config, "name")?;
        let language_hint = asr::validate_language(optional_string(config, "language").as_deref())
            .map_err(|error| PluginError::invalid_request(error.to_string()))?;
        let (path, converted, _bytes) = self.convert_audio(config, true)?;
        let wav = fs::read(&path).map_err(|error| {
            PluginError::other(format!("could not read converted reference WAV: {error}"))
        })?;
        let explicit_transcript = optional_string(config, "transcript");
        let (transcript, detected_language, transcribed) = match explicit_transcript {
            Some(transcript) => (transcript, String::new(), false),
            None => {
                let engine = self.ready_asr_engine()?;
                let transcription = engine
                    .transcribe_wav(&wav, language_hint.as_deref())
                    .map_err(|error| {
                        PluginError::other(format!("ASR transcription failed: {error}"))
                    })?;
                (
                    transcription.text.trim().to_owned(),
                    transcription.language,
                    true,
                )
            }
        };
        if transcript.is_empty() {
            return Err(PluginError::invalid_request(
                "reference transcript is empty; pass transcript explicitly or let ASR transcribe the audio",
            ));
        }
        let language = language_hint
            .filter(|value| reverb::LANGUAGES.contains(&value.as_str()))
            .or_else(|| {
                reverb::LANGUAGES
                    .contains(&detected_language.as_str())
                    .then_some(detected_language)
            })
            .unwrap_or_default();
        let duration = converted.samples.len() as f64 / f64::from(converted.sample_rate);
        let voices_dir = self.data_dir()?.join("references/voices");
        let reference = references::save_reference(
            &voices_dir,
            &name,
            &wav,
            &transcript,
            &language,
            duration,
            "upload",
        )
        .map_err(|error| PluginError::other(format!("could not store voice reference: {error}")))?;
        // The loose content-addressed conversion artifact is only an
        // intermediate once the store owns the canonical copy.
        let _ = fs::remove_file(&path);
        let mut speak_config = json!({
            "provider": reverb::PROVIDER_ID,
            "reference": reference.id,
        });
        if !language.is_empty() {
            speak_config["language"] = json!(language);
        }
        Ok(
            ActionResult::summary(format!("Voice reference '{}' stored", reference.name)).result(
                json!({
                    "reference": reference.to_json(&voices_dir),
                    "transcribed": transcribed,
                    "sampleRate": converted.sample_rate,
                    "sourceDuration": converted.source_duration,
                    "speakConfig": speak_config,
                }),
            ),
        )
    }

    fn reference_list(&mut self) -> PluginResult<ActionResult> {
        let voices_dir = self.data_dir()?.join("references/voices");
        let items = references::list_references(&voices_dir)
            .iter()
            .map(|reference| reference.to_json(&voices_dir))
            .collect::<Vec<_>>();
        Ok(
            ActionResult::summary(format!("{} voice reference(s)", items.len())).result(json!({
                "count": items.len(),
                "references": items,
            })),
        )
    }

    /// Unified voice catalog for action dropdowns: Supertonic presets plus
    /// every stored Reverb-TTS reference, with the provider embedded in the
    /// value prefix (`supertonic:F1`, `reverb:<id>`). Speak parses the
    /// prefix back out, so one field carries what used to take a provider
    /// select plus a reference id — and the list always matches what the
    /// voice bank actually holds.
    fn voice_list(&mut self) -> PluginResult<ActionResult> {
        let mut voices = Vec::new();
        for preset in SUPERTONIC_PRESETS {
            voices.push(json!({
                "value": format!("supertonic:{preset}"),
                "label": format!("{preset} · Supertonic"),
            }));
        }
        let voices_dir = self.data_dir()?.join("references/voices");
        for reference in references::list_references(&voices_dir) {
            voices.push(json!({
                "value": format!("reverb:{}", reference.id),
                "label": format!("{} · Reverb-TTS", reference.name),
            }));
        }
        Ok(ActionResult::summary(format!("{} voices", voices.len())).result(json!({
            "voices": voices,
        })))
    }

    fn reference_delete(&mut self, config: &Map<String, Value>) -> PluginResult<ActionResult> {
        let id = required_string(config, "id")?;
        let voices_dir = self.data_dir()?.join("references/voices");
        if !references::delete_reference(&voices_dir, &id) {
            return Err(PluginError::invalid_request(format!(
                "unknown voice reference '{id}'"
            )));
        }
        Ok(
            ActionResult::summary("Voice reference deleted").result(json!({
                "deleted": true,
                "id": id,
            })),
        )
    }

    fn doctor(&mut self) -> PluginResult<ActionResult> {
        let data_dir = self.data_dir()?;
        let model_dir = data_dir.join("models");
        let generated_dir = data_dir.join("generated");
        let reference_dir = data_dir.join("references");
        let engine_state = self.engine_state()?;
        let asr_state = self.asr_state_snapshot()?;
        let active_provider = state_provider(&engine_state);
        let providers = ["supertonic", reverb::PROVIDER_ID]
            .into_iter()
            .map(|provider| {
                let cached = provider_models_cached(provider, &model_dir);
                let active = active_provider == Some(provider);
                json!({
                    "provider": provider,
                    "cached": cached,
                    "active": active,
                    "ready": self.engines.lock().map(|engines| engines.contains_key(provider)).unwrap_or(false),
                })
            })
            .collect::<Vec<_>>();
        let asr_cached = asr_models_cached(&model_dir);
        let mut reference_files = Vec::new();
        let mut reference_count = 0_usize;
        let mut reference_bytes = 0_u64;
        if let Ok(entries) = fs::read_dir(&reference_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|value| value.to_str()) != Some("wav") {
                    continue;
                }
                let bytes = entry
                    .metadata()
                    .map(|metadata| metadata.len())
                    .unwrap_or_default();
                reference_count += 1;
                reference_bytes += bytes;
                if reference_files.len() < 5 {
                    reference_files.push(json!({
                        "path": path,
                        "bytes": bytes,
                    }));
                }
            }
        }
        let generated_files = fs::read_dir(&generated_dir)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.path().is_file())
                    .count()
            })
            .unwrap_or_default();
        let voices_dir = data_dir.join("references/voices");
        let voice_references = references::list_references(&voices_dir)
            .iter()
            .map(|reference| reference.to_json(&voices_dir))
            .collect::<Vec<_>>();
        let mut next_steps = Vec::new();
        if !providers
            .iter()
            .any(|provider| provider["ready"].as_bool().unwrap_or(false))
        {
            next_steps.push("Run `tiktools plugin tts prepare --live` for Supertonic, or `tiktools plugin tts prepare --live --params '{\"provider\":\"reverb-tts\"}'` for cloning.");
        }
        if !matches!(&asr_state, AsrState::Ready(_)) {
            next_steps.push("Run `tiktools plugin tts asr-prepare --live` before preparing references with ASR.");
        }
        if reference_count == 0 && voice_references.is_empty() {
            next_steps.push("Create a voice reference with `tiktools plugin tts reference-upload` or the guided `quickstart` command.");
        }
        if next_steps.is_empty() {
            next_steps.push("TTS is ready; run `tiktools plugin tts speak --live --params '{\"text\":\"hello\"}'` or pass a reverb-tts speakConfig.");
        }
        let ok = !matches!(&engine_state, EngineState::Failed { .. })
            && !matches!(&asr_state, AsrState::Failed(_));
        Ok(ActionResult::summary(if ok {
            "TTS doctor checks completed"
        } else {
            "TTS doctor found preparation errors"
        })
        .result(json!({
            "ok": ok,
            "dataDir": data_dir,
            "modelDir": model_dir,
            "generatedDir": generated_dir,
            "generatedFiles": generated_files,
            "referenceDir": reference_dir,
            "referenceCount": reference_count,
            "referenceBytes": reference_bytes,
            "references": reference_files,
            "voicesDir": voices_dir,
            "voiceCount": voice_references.len(),
            "voices": voice_references,
            "activeProvider": active_provider,
            "providers": providers,
            "ttsPreparation": preparation_result(&engine_state),
            "asr": {
                "cached": asr_cached,
                "ready": matches!(&asr_state, AsrState::Ready(_)),
                "model": asr::MODEL_ID,
                "preparation": asr_preparation_result(&asr_state),
            },
            "nextSteps": next_steps,
        })))
    }

    fn quickstart(&mut self, config: &Map<String, Value>) -> PluginResult<ActionResult> {
        // Prepare the reference before reserving the Reverb provider in this
        // process: input/conversion errors then leave the provider choice free,
        // and deterministic reference filenames keep retries idempotent.
        self.ready_asr_engine_within(Duration::from_secs(150))
            .map_err(|error| {
                PluginError::other(format!(
                "{error} Model downloads continue in the background; re-run quickstart to continue."
            ))
            })?;
        let reference = self.reference_prepare(config)?;
        let reference_result = reference.result.clone().unwrap_or(Value::Null);
        let speak_config = quickstart_speak_config(&reference_result, config)?;
        self.wait_for_engine(reverb::PROVIDER_ID, Duration::from_secs(150))
            .map_err(|error| {
                PluginError::other(format!(
                "{error} Model downloads continue in the background; re-run quickstart to continue."
            ))
            })?;
        let params_json =
            serde_json::to_string(&Value::Object(speak_config.clone())).map_err(|error| {
                PluginError::other(format!("could not serialize speak config: {error}"))
            })?;
        let command = format!(
            "tiktools plugin tts speak --live --params {}",
            shell_quote(&params_json)
        );
        if !optional_bool(config, "play").unwrap_or(true) {
            return Ok(
                ActionResult::summary("Voice reference prepared").result(json!({
                    "reference": reference_result,
                    "speakConfig": speak_config,
                    "command": command,
                    "synthesized": false,
                })),
            );
        }
        let call = ActionCall {
            action: json!({
                "typeId": "tts.speak",
                "config": speak_config.clone(),
            }),
            event: Value::Null,
        };
        let mut speech = self.speak(&call)?;
        let speech_result = speech.result.clone().unwrap_or(Value::Null);
        speech.result = Some(json!({
            "reference": reference_result,
            "speech": speech_result,
            "speakConfig": speak_config,
            "command": command,
            "synthesized": true,
        }));
        Ok(speech)
    }

    fn wait_for_engine(&mut self, provider: &str, timeout: Duration) -> PluginResult<LoadedEngine> {
        self.start_preparation(provider)?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(engine) = self
                .engines
                .lock()
                .map_err(|_| PluginError::other("engines lock poisoned"))?
                .get(provider)
                .cloned()
            {
                return Ok(engine);
            }
            match self.engine_state()? {
                EngineState::Failed {
                    provider: failed,
                    error,
                } if failed == provider => {
                    return Err(PluginError::other(format!(
                        "model preparation failed: {error}"
                    )));
                }
                EngineState::Downloading { .. } | EngineState::Loading { .. }
                    if Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(500));
                }
                state => {
                    return Err(PluginError::other(format!(
                        "timed out waiting for speech model: {}",
                        preparation_summary(&state)
                    )));
                }
            }
        }
    }

    fn convert_audio(
        &self,
        config: &Map<String, Value>,
        enforce_reference_duration: bool,
    ) -> PluginResult<(PathBuf, audioio::ConvertedAudio, usize)> {
        let input = self.resolve_audio_input(config)?;
        let cleanup_download = optional_string(config, "url").is_some();
        let start = optional_f64(config, "startSeconds").unwrap_or(0.0);
        let duration = optional_f64(config, "durationSeconds");
        let content_hash = hash_file_hex(&input).map_err(|error| {
            if cleanup_download {
                let _ = fs::remove_file(&input);
            }
            PluginError::other(format!("could not read input audio: {error}"))
        })?;
        let converted = audioio::decode_and_resample(&input, start, duration)
            .map_err(|error| PluginError::other(format!("audio conversion failed: {error}")));
        if cleanup_download {
            let _ = fs::remove_file(&input);
        }
        let converted = converted?;
        let seconds = converted.samples.len() as f64 / f64::from(converted.sample_rate);
        if enforce_reference_duration && !(2.0..=30.0).contains(&seconds) {
            return Err(PluginError::invalid_request(format!(
                "reference audio must be 2-30 seconds after trimming (got {seconds:.1}s); use startSeconds/durationSeconds"
            )));
        }
        let wav = asr::encode_wav_16bit_mono(&converted.samples, converted.sample_rate)
            .map_err(|error| PluginError::other(format!("could not encode WAV: {error}")))?;
        let reference_dir = self.data_dir()?.join("references");
        fs::create_dir_all(&reference_dir).map_err(|error| {
            PluginError::other(format!("could not create reference directory: {error}"))
        })?;
        let name = reference_name(&content_hash, start, duration);
        let path = reference_dir.join(format!("reference-{name}.wav"));
        fs::write(&path, &wav).map_err(|error| {
            PluginError::other(format!("could not write reference WAV: {error}"))
        })?;
        Ok((path, converted, wav.len()))
    }

    fn resolve_audio_input(&self, config: &Map<String, Value>) -> PluginResult<PathBuf> {
        if let Some(url) = optional_string(config, "url") {
            let download_dir = self.data_dir()?.join("references/downloads");
            let (path, _, _) = audioio::download_audio(&url, &download_dir)
                .map_err(|error| PluginError::other(format!("audio download failed: {error}")))?;
            return Ok(path);
        }
        let value = ["path", "filePath", "audioPath"]
            .into_iter()
            .find_map(|key| optional_string(config, key))
            .ok_or_else(|| PluginError::invalid_request("missing path or url"))?;
        let path = PathBuf::from(value);
        if path.is_absolute() {
            Ok(path)
        } else {
            Ok(std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(path))
        }
    }

    fn asr_prepare(&mut self) -> PluginResult<ActionResult> {
        self.start_asr_preparation()?;
        let state = self.asr_state_snapshot()?;
        if matches!(state, AsrState::Failed(_)) {
            return Err(PluginError::other(asr_preparation_summary(&state)));
        }
        Ok(ActionResult::summary(asr_preparation_summary(&state))
            .result(asr_preparation_result(&state)))
    }

    fn asr_status(&mut self) -> PluginResult<ActionResult> {
        let state = self.asr_state_snapshot()?;
        let cached = asr_models_cached(&self.data_dir()?.join("models"));
        Ok(
            ActionResult::summary(asr_preparation_summary(&state)).result(json!({
                "ready": matches!(state, AsrState::Ready(_)),
                "cached": cached,
                "model": asr::MODEL_ID,
                "languages": asr::SUPPORTED_LANGUAGES,
                "preparation": asr_preparation_result(&state),
            })),
        )
    }

    fn asr_transcribe(&mut self, config: &Map<String, Value>) -> PluginResult<ActionResult> {
        let path = self.resolve_audio_input(config)?;
        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if !extension.eq_ignore_ascii_case("wav") {
            return Err(PluginError::invalid_request(
                "asr-transcribe expects a WAV file; run audio-convert first for other formats",
            ));
        }
        let bytes = fs::read(&path)
            .map_err(|error| PluginError::other(format!("could not read WAV: {error}")))?;
        if bytes.len() > 64 * 1024 * 1024 {
            return Err(PluginError::invalid_request("WAV input exceeds 64 MiB"));
        }
        let language = asr::validate_language(optional_string(config, "language").as_deref())
            .map_err(|error| PluginError::invalid_request(error.to_string()))?;
        let engine = self.ready_asr_engine()?;
        let transcription = engine
            .transcribe_wav(&bytes, language.as_deref())
            .map_err(|error| PluginError::other(format!("ASR transcription failed: {error}")))?;
        Ok(ActionResult::summary("Audio transcribed").result(json!({
            "text": transcription.text,
            "language": transcription.language,
            "duration": transcription.duration,
        })))
    }

    fn ready_asr_engine(&mut self) -> PluginResult<Arc<AsrEngine>> {
        self.ready_asr_engine_within(Duration::from_secs(20))
    }

    fn ready_asr_engine_within(&mut self, timeout: Duration) -> PluginResult<Arc<AsrEngine>> {
        self.start_asr_preparation()?;
        let deadline = Instant::now() + timeout;
        loop {
            match self.asr_state_snapshot()? {
                AsrState::Ready(engine) => return Ok(engine),
                AsrState::Downloading { .. } | AsrState::Loading if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(200));
                }
                state => {
                    return Err(PluginError::other(format!(
                        "ASR model is not ready: {}. Run asr-prepare and wait for asr-status to become ready.",
                        asr_preparation_summary(&state)
                    )))
                }
            }
        }
    }

    fn asr_state_snapshot(&self) -> PluginResult<AsrState> {
        Ok(self
            .asr_state
            .lock()
            .map_err(|_| PluginError::other("ASR state lock poisoned"))?
            .clone())
    }

    fn start_asr_preparation(&mut self) -> PluginResult<()> {
        let mut state = self
            .asr_state
            .lock()
            .map_err(|_| PluginError::other("ASR state lock poisoned"))?;
        if matches!(
            *state,
            AsrState::Downloading { .. } | AsrState::Loading | AsrState::Ready(_)
        ) {
            return Ok(());
        }
        let model_dir = self.data_dir()?.join("models/asr");
        let worker_state = Arc::clone(&self.asr_state);
        *state = AsrState::Downloading { progress: 0.0 };
        drop(state);
        let spawn_result = thread::Builder::new()
            .name("tts-asr-preparation".to_owned())
            .spawn(move || {
                let progress_state = Arc::clone(&worker_state);
                let result = asr::ensure_models(&model_dir, move |progress| {
                    if let Ok(mut state) = progress_state.lock() {
                        *state = if progress >= 1.0 {
                            AsrState::Loading
                        } else {
                            AsrState::Downloading { progress }
                        };
                    }
                })
                .and_then(|_| AsrEngine::load(&model_dir));
                match result {
                    Ok(engine) => {
                        if let Ok(mut state) = worker_state.lock() {
                            *state = AsrState::Ready(Arc::new(engine));
                        }
                    }
                    Err(error) => {
                        if let Ok(mut state) = worker_state.lock() {
                            *state = AsrState::Failed(error.to_string());
                        }
                    }
                }
            });
        if let Err(error) = spawn_result {
            let message = format!("could not start ASR preparation worker: {error}");
            if let Ok(mut state) = self.asr_state.lock() {
                *state = AsrState::Failed(message.clone());
            }
            return Err(PluginError::other(message));
        }
        Ok(())
    }

    fn play_audio(&mut self, config: &Map<String, Value>) -> PluginResult<ActionResult> {
        let file_ref = file_reference(config)
            .ok_or_else(|| PluginError::invalid_request("audio action has no file reference"))?;
        let file_ref = if let Some(path) = file_ref.as_str() {
            MediaFileRef::from_path(path)
        } else {
            serde_json::from_value(file_ref).map_err(|error| {
                PluginError::invalid_request(format!("invalid audio file reference: {error}"))
            })?
        };
        let volume = optional_f32(config, "volume").unwrap_or(1.0);
        if !volume.is_finite() || !(0.0..=1.0).contains(&volume) {
            return Err(PluginError::invalid_request(
                "volume must be between 0 and 1",
            ));
        }
        let overlap = match optional_string(config, "overlap").as_deref() {
            Some("restart") => Overlap::Restart,
            Some("drop") => Overlap::Drop,
            _ => Overlap::Allow,
        };
        let outcome = self
            .audio
            .play_file(Path::new(&file_ref.path), volume, overlap)
            .map_err(|error| PluginError::other(error.to_string()))?;
        let summary = if outcome.played {
            format!("played {}", file_ref.name)
        } else {
            format!(
                "skipped {}{}",
                file_ref.name,
                outcome
                    .reason
                    .map(|reason| format!(" ({reason})"))
                    .unwrap_or_default()
            )
        };
        Ok(ActionResult::summary(summary).result(json!({
            "played": outcome.played,
            "reason": outcome.reason,
            "activePlayers": outcome.active_players,
        })))
    }

    fn pause_audio(&mut self) -> PluginResult<ActionResult> {
        let paused = self
            .audio
            .pause_all()
            .map_err(|error| PluginError::other(error.to_string()))?;
        let (active, total_paused) = self
            .audio
            .playback_state()
            .map_err(|error| PluginError::other(error.to_string()))?;
        Ok(
            ActionResult::summary(format!("paused {paused} player(s)")).result(json!({
                "paused": paused,
                "activePlayers": active,
                "pausedPlayers": total_paused,
            })),
        )
    }

    fn resume_audio(&mut self) -> PluginResult<ActionResult> {
        let resumed = self
            .audio
            .resume_all()
            .map_err(|error| PluginError::other(error.to_string()))?;
        let (active, paused) = self
            .audio
            .playback_state()
            .map_err(|error| PluginError::other(error.to_string()))?;
        Ok(
            ActionResult::summary(format!("resumed {resumed} player(s)")).result(json!({
                "resumed": resumed,
                "activePlayers": active,
                "pausedPlayers": paused,
            })),
        )
    }

    fn stop_audio(&mut self) -> PluginResult<ActionResult> {
        let stopped = self
            .audio
            .stop_all()
            .map_err(|error| PluginError::other(error.to_string()))?;
        Ok(
            ActionResult::summary(format!("stopped {stopped} player(s)")).result(json!({
                "stopped": stopped,
            })),
        )
    }

    fn engine_state(&self) -> PluginResult<EngineState> {
        Ok(self
            .state
            .lock()
            .map_err(|_| PluginError::other("engine state lock poisoned"))?
            .clone())
    }

    fn start_preparation(&mut self, provider: &str) -> PluginResult<()> {
        validate_provider(provider)?;
        if self
            .engines
            .lock()
            .map_err(|_| PluginError::other("engines lock poisoned"))?
            .contains_key(provider)
        {
            return Ok(());
        }
        {
            let state = self
                .state
                .lock()
                .map_err(|_| PluginError::other("engine state lock poisoned"))?;
            if state_provider(&state) == Some(provider)
                && matches!(
                    *state,
                    EngineState::Downloading { .. } | EngineState::Loading { .. }
                )
            {
                return Ok(());
            }
        }
        let base_model_dir = self.data_dir()?.join("models");
        let model_dir = if provider == reverb::PROVIDER_ID {
            base_model_dir.join("reverb-tts")
        } else {
            base_model_dir
        };
        let provider_owned = provider.to_owned();
        let worker_state = Arc::clone(&self.state);
        let worker_engines = Arc::clone(&self.engines);
        let turn = Arc::clone(&self.prepare_turn);
        let spawn_result = thread::Builder::new()
            .name(format!("tts-{provider}-preparation"))
            .spawn(move || {
                // Serialize preparations: a second provider waits here until
                // the first one finishes downloading and loading, so both can
                // be resident without racing each other's progress state.
                let _turn = turn.lock();
                // Another worker may have loaded this provider while we waited.
                if let Ok(engines) = worker_engines.lock() {
                    if engines.contains_key(provider_owned.as_str()) {
                        return;
                    }
                }
                let progress_state = Arc::clone(&worker_state);
                let progress_provider = provider_owned.clone();
                if let Ok(mut state) = worker_state.lock() {
                    *state = EngineState::Downloading {
                        provider: provider_owned.clone(),
                        progress: 0.0,
                    };
                }
                let result = if provider_owned == reverb::PROVIDER_ID {
                    reverb::ensure_models(&model_dir, move |progress| {
                        if let Ok(mut state) = progress_state.lock() {
                            *state = if progress >= 1.0 {
                                EngineState::Loading {
                                    provider: progress_provider.clone(),
                                }
                            } else {
                                EngineState::Downloading {
                                    provider: progress_provider.clone(),
                                    progress,
                                }
                            };
                        }
                    })
                    .and_then(|_| ReverbEngine::load(&model_dir))
                    .map(|engine| LoadedEngine::Reverb(Arc::new(engine)))
                } else {
                    TtsEngine::prepare(&model_dir, move |progress| {
                        if let Ok(mut state) = progress_state.lock() {
                            *state = if progress >= 1.0 {
                                EngineState::Loading {
                                    provider: progress_provider.clone(),
                                }
                            } else {
                                EngineState::Downloading {
                                    provider: progress_provider.clone(),
                                    progress,
                                }
                            };
                        }
                    })
                    .map(|engine| LoadedEngine::Supertonic(Arc::new(engine)))
                };
                match result {
                    Ok(engine) => {
                        if let Ok(mut engines) = worker_engines.lock() {
                            engines.insert(provider_owned.clone(), engine);
                        }
                        if let Ok(mut state) = worker_state.lock() {
                            *state = EngineState::Ready {
                                provider: provider_owned.clone(),
                            };
                        }
                    }
                    Err(error) => {
                        set_preparation_failed(&worker_state, provider_owned, error.to_string())
                    }
                }
            });
        if let Err(error) = spawn_result {
            let message = format!("could not start model preparation worker: {error}");
            set_preparation_failed(self.state.as_ref(), provider.to_owned(), message.clone());
            return Err(PluginError::other(message));
        }
        Ok(())
    }

    fn data_dir(&self) -> PluginResult<PathBuf> {
        self.data_dir
            .clone()
            .ok_or_else(|| PluginError::other("plugin data directory is not initialized"))
    }
}

/// Some hosts pass the shared plugin-data root while newer hosts pass the
/// plugin-specific directory. Accept both without creating `tts/tts`; when an
/// old nested directory already has data, keep reading it instead of
/// orphaning downloaded models.
fn scoped_data_dir(base: &Path) -> PathBuf {
    if base.file_name().and_then(|name| name.to_str()) != Some("tts") {
        return base.join("tts");
    }
    let nested = base.join("tts");
    let direct_populated = [
        "models",
        "generated",
        "references",
        "settings.json",
        "storage.json",
    ]
    .iter()
    .any(|name| base.join(name).exists());
    if direct_populated || !nested.exists() {
        base.to_path_buf()
    } else {
        nested
    }
}

fn asr_models_cached(model_dir: &Path) -> bool {
    asr::manifest::FILES.iter().all(|(path, size, _)| {
        let path = model_dir.join("asr").join(path);
        path.is_file()
            && fs::metadata(&path)
                .map(|metadata| metadata.len() == *size)
                .unwrap_or(false)
    })
}

fn validate_provider(provider: &str) -> PluginResult<()> {
    match provider {
        "supertonic" | reverb::PROVIDER_ID => Ok(()),
        other => Err(PluginError::invalid_request(format!(
            "unsupported provider '{other}'; use supertonic or reverb-tts"
        ))),
    }
}

/// Supertonic preset voices. Static because the catalog ships with the
/// engine and the dropdown must list voices before any model is resident.
const SUPERTONIC_PRESETS: [&str; 10] = ["F1", "F2", "F3", "F4", "F5", "M1", "M2", "M3", "M4", "M5"];

fn provider_name(config: &Map<String, Value>, default: &str) -> PluginResult<String> {
    let provider = optional_string(config, "provider").unwrap_or_else(|| default.to_owned());
    validate_provider(&provider)?;
    Ok(provider)
}

fn provider_models_cached(provider: &str, model_dir: &Path) -> bool {
    if provider == reverb::PROVIDER_ID {
        reverb::models_cached_complete(&model_dir.join("reverb-tts"))
    } else {
        engine::models_cached_complete(model_dir)
    }
}

fn set_preparation_failed(state: &Mutex<EngineState>, provider: String, error: String) {
    if let Ok(mut state) = state.lock() {
        *state = EngineState::Failed { provider, error };
    }
}

/// Chooses the single most relevant preparation state for the host progress
/// surface. In-progress work wins over failures, failures over steady ready
/// states, and the speech engine over ASR so the primary download is never
/// hidden behind a secondary one.
fn select_progress_report(
    engine: &EngineState,
    asr: &AsrState,
) -> Option<(&'static str, Option<f32>, String)> {
    match engine {
        EngineState::Downloading { provider, progress } => {
            return Some((
                "downloading",
                Some(*progress),
                format!("Downloading {provider} model"),
            ))
        }
        EngineState::Loading { provider } => {
            return Some(("loading", None, format!("Loading {provider} model")))
        }
        _ => {}
    }
    match asr {
        AsrState::Downloading { progress } => {
            return Some((
                "downloading",
                Some(*progress),
                "Downloading ASR model".to_owned(),
            ))
        }
        AsrState::Loading => return Some(("loading", None, "Loading ASR model".to_owned())),
        _ => {}
    }
    if let EngineState::Failed { provider, error } = engine {
        return Some((
            "failed",
            None,
            format!("{provider} model preparation failed: {error}"),
        ));
    }
    if let AsrState::Failed(error) = asr {
        return Some(("failed", None, format!("ASR preparation failed: {error}")));
    }
    if let EngineState::Ready { provider } = engine {
        return Some(("ready", Some(1.0), format!("{provider} model is ready")));
    }
    if matches!(asr, AsrState::Ready(_)) {
        return Some(("ready", Some(1.0), "ASR model is ready".to_owned()));
    }
    None
}

fn preparation_summary(state: &EngineState) -> String {
    match state {
        EngineState::Idle => "model preparation has not started".to_owned(),
        EngineState::Downloading { provider, progress } => format!(
            "downloading {provider} model ({progress:.0}%)",
            progress = progress * 100.0
        ),
        EngineState::Loading { provider } => format!("loading {provider} model"),
        EngineState::Ready { provider } => format!("{provider} model is ready"),
        EngineState::Failed { provider, error } => {
            format!("{provider} model preparation failed: {error}")
        }
    }
}

fn preparation_result(state: &EngineState) -> Value {
    json!({
        "provider": state_provider(state),
        "status": match state {
            EngineState::Idle => "idle",
            EngineState::Downloading { .. } => "downloading",
            EngineState::Loading { .. } => "loading",
            EngineState::Ready { .. } => "ready",
            EngineState::Failed { .. } => "failed",
        },
        "progress": match state {
            EngineState::Downloading { progress, .. } => Some(*progress),
            EngineState::Ready { .. } => Some(1.0),
            _ => None,
        },
        "error": match state {
            EngineState::Failed { error, .. } => Some(error.clone()),
            _ => None,
        },
    })
}

fn asr_preparation_summary(state: &AsrState) -> String {
    match state {
        AsrState::Idle => "ASR preparation has not started".to_owned(),
        AsrState::Downloading { progress } => format!(
            "downloading ASR model ({progress:.0}%)",
            progress = progress * 100.0
        ),
        AsrState::Loading => "loading ASR model".to_owned(),
        AsrState::Ready(_) => "ASR model is ready".to_owned(),
        AsrState::Failed(error) => format!("ASR preparation failed: {error}"),
    }
}

fn asr_preparation_result(state: &AsrState) -> Value {
    json!({
        "status": match state {
            AsrState::Idle => "idle",
            AsrState::Downloading { .. } => "downloading",
            AsrState::Loading => "loading",
            AsrState::Ready(_) => "ready",
            AsrState::Failed(_) => "failed",
        },
        "progress": match state {
            AsrState::Downloading { progress } => Some(*progress),
            AsrState::Ready(_) => Some(1.0),
            _ => None,
        },
        "error": match state {
            AsrState::Failed(error) => Some(error.clone()),
            _ => None,
        },
    })
}

fn render_templates(value: &mut Value, event: &Value) {
    match value {
        Value::String(text) if text.contains("{{") => *text = render_string(text, event),
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| render_templates(item, event)),
        Value::Object(map) => map
            .values_mut()
            .for_each(|item| render_templates(item, event)),
        _ => {}
    }
}

fn render_string(source: &str, event: &Value) -> String {
    let mut output = String::new();
    let mut rest = source;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let expression = &rest[start + 2..];
        let Some(end) = expression.find("}}") else {
            output.push_str(&rest[start..]);
            return output;
        };
        if let Some(text) = resolve_expression(event, expression[..end].trim()) {
            output.push_str(&text);
        }
        rest = &expression[end + 2..];
    }
    output.push_str(rest);
    let mut end = (8 * 1024).min(output.len());
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    output.truncate(end);
    output
}

/// Resolves one template expression with `||` fallback chaining:
/// `{{ intel.comment.language.top || 'es' }}` tries each path in order and
/// uses the first value that exists and is neither null nor an empty string;
/// a quoted segment is a literal default. Detection data is optional (no
/// processor may be installed), so chat automations always need the literal
/// tail instead of hoping one provider ran.
fn resolve_expression(event: &Value, expression: &str) -> Option<String> {
    for segment in split_fallbacks(expression) {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        if let Some(literal) = unquote_literal(segment) {
            if !literal.is_empty() {
                return Some(literal.to_owned());
            }
            continue;
        }
        if let Some(value) = read_event_path(event, segment) {
            match value {
                Value::Null => {}
                Value::String(text) => {
                    if !text.is_empty() {
                        return Some(text.clone());
                    }
                }
                other => return Some(other.to_string()),
            }
        }
    }
    None
}

/// Splits an expression on top-level `||` separators. Pipes inside quoted
/// literals stay literal text.
fn split_fallbacks(expression: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut quote: Option<u8> = None;
    let mut start = 0;
    let bytes = expression.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if byte == active {
                quote = None;
            }
        } else if byte == b'\'' || byte == b'"' {
            quote = Some(byte);
        } else if byte == b'|' && bytes.get(index + 1) == Some(&b'|') {
            segments.push(&expression[start..index]);
            index += 2;
            start = index;
            continue;
        }
        index += 1;
    }
    segments.push(&expression[start..]);
    segments
}

fn unquote_literal(segment: &str) -> Option<&str> {
    let bytes = segment.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        if (first == b'\'' || first == b'"') && bytes[bytes.len() - 1] == first {
            return Some(&segment[1..segment.len() - 1]);
        }
    }
    None
}

fn read_event_path<'a>(event: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = event;
    for part in path.strip_prefix("event.").unwrap_or(path).split('.') {
        current = current.get(part)?;
    }
    Some(current)
}

fn strip_prefix(text: &str, prefix: Option<&str>) -> String {
    let Some(prefix) = prefix.map(str::trim).filter(|value| !value.is_empty()) else {
        return text.to_owned();
    };
    // Automation filters match prefixes case-insensitively; the strip must
    // agree or a command typed in another case would be spoken verbatim.
    if text.len() >= prefix.len() && text[..prefix.len()].eq_ignore_ascii_case(prefix) {
        return text[prefix.len()..].trim_start().to_owned();
    }
    text.to_owned()
}

fn file_reference(config: &Map<String, Value>) -> Option<Value> {
    ["fileRef", "filePath", "file", "path"]
        .into_iter()
        .find_map(|key| config.get(key))
        .and_then(|value| (value.is_string() || value.is_object()).then(|| value.clone()))
}

fn required_string(config: &Map<String, Value>, key: &str) -> PluginResult<String> {
    config
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| PluginError::invalid_request(format!("missing or empty {key}")))
}

fn optional_string(config: &Map<String, Value>, key: &str) -> Option<String> {
    config
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn hash_file_hex(path: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Deterministic reference name keyed by input content and trim: retries of the
/// same conversion overwrite identical output, while replaced recordings get a
/// new file so saved speak configurations never silently change meaning.
fn reference_name(content_hash: &str, start: f64, duration: Option<f64>) -> String {
    let digest =
        Sha256::digest(format!("{content_hash}|{start}|{}", duration.unwrap_or(-1.0)).as_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn quickstart_speak_config(
    reference_result: &Value,
    config: &Map<String, Value>,
) -> PluginResult<Map<String, Value>> {
    let mut speak_config = reference_result
        .get("speakConfig")
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| PluginError::other("reference preparation did not return speakConfig"))?;
    let text = optional_string(config, "text")
        .unwrap_or_else(|| "Hello, this is my cloned voice test.".to_owned());
    speak_config.insert("text".to_owned(), Value::String(text));
    for key in ["inferenceSteps", "volume", "overlap", "seed"] {
        if let Some(value) = config.get(key) {
            speak_config.insert(key.to_owned(), value.clone());
        }
    }
    Ok(speak_config)
}

fn optional_bool(config: &Map<String, Value>, key: &str) -> Option<bool> {
    config.get(key).and_then(|value| match value {
        Value::Bool(value) => Some(*value),
        Value::String(value) => match value.as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        },
        Value::Number(value) => value.as_u64().map(|value| value != 0),
        _ => None,
    })
}

fn optional_u64(config: &Map<String, Value>, key: &str) -> Option<u64> {
    config.get(key).and_then(|value| match value {
        Value::Number(value) => value.as_u64(),
        Value::String(value) => value.parse().ok(),
        _ => None,
    })
}

fn optional_f64(config: &Map<String, Value>, key: &str) -> Option<f64> {
    config.get(key).and_then(|value| match value {
        Value::Number(value) => value.as_f64(),
        Value::String(value) => value.parse().ok(),
        _ => None,
    })
}

fn optional_f32(config: &Map<String, Value>, key: &str) -> Option<f32> {
    config.get(key).and_then(|value| match value {
        Value::Number(value) => value.as_f64().map(|value| value as f32),
        Value::String(value) => value.parse().ok(),
        _ => None,
    })
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = u32::from(chunk[0]);
        let b = u32::from(*chunk.get(1).unwrap_or(&0));
        let c = u32::from(*chunk.get(2).unwrap_or(&0));
        let value = (a << 16) | (b << 8) | c;
        out.push(ALPHABET[(value >> 18) as usize & 63] as char);
        out.push(ALPHABET[(value >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(value >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[value as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn write_wav(generated_dir: &Path, bytes: &[u8]) -> PluginResult<PathBuf> {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let path = generated_dir.join(format!("{id}.wav"));
    let temporary = generated_dir.join(format!("{id}.wav.tmp"));
    fs::write(&temporary, bytes)
        .map_err(|error| PluginError::other(format!("could not write generated audio: {error}")))?;
    fs::rename(&temporary, &path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        PluginError::other(format!("could not finalize generated audio: {error}"))
    })?;
    Ok(path)
}

fn prune_generated(generated_dir: &Path) {
    let Ok(entries) = fs::read_dir(generated_dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut files = Vec::new();
    let mut total_bytes = 0_u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) == Some("tmp") {
            let stale = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .map(|modified| {
                    now.duration_since(modified).unwrap_or_default() > GENERATED_MAX_AGE
                })
                .unwrap_or(false);
            if stale {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        if path.extension().and_then(|value| value.to_str()) != Some("wav") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let modified = metadata.modified().unwrap_or(now);
        if now.duration_since(modified).unwrap_or_default() > GENERATED_MAX_AGE {
            let _ = fs::remove_file(&path);
            continue;
        }
        total_bytes += metadata.len();
        files.push((path, modified, metadata.len()));
    }
    if total_bytes <= GENERATED_MAX_BYTES {
        return;
    }
    files.sort_by_key(|(_, modified, _)| *modified);
    for (path, _, bytes) in files {
        if total_bytes <= GENERATED_MAX_BYTES {
            break;
        }
        if fs::remove_file(path).is_ok() {
            total_bytes = total_bytes.saturating_sub(bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_prefix_only_removes_a_matching_command() {
        assert_eq!(
            strip_prefix("!voice hello world", Some("!voice")),
            "hello world"
        );
        assert_eq!(strip_prefix("hello world", Some("!voice")), "hello world");
        assert_eq!(strip_prefix("!voice", Some("!voice")), "");
        assert_eq!(strip_prefix("!voice hello", Some("")), "!voice hello");
        assert_eq!(strip_prefix("!VOICE hello world", Some("!voice")), "hello world");
    }

    #[test]
    fn write_wav_finalizes_through_a_temporary_file() {
        let root = std::env::temp_dir().join(format!("tts-test-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&root).unwrap();
        let path = write_wav(&root, b"RIFFtest").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"RIFFtest");
        assert!(path.extension().is_some_and(|value| value == "wav"));
        assert!(fs::read_dir(&root)
            .unwrap()
            .flatten()
            .all(|entry| entry.path().extension().is_none_or(|value| value != "tmp")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn event_templates_render_before_speech_config_is_read() {
        let mut value = json!({"text":"{{ event.intel.comment.tts.text }}","voice":"F1"});
        render_templates(
            &mut value,
            &json!({"intel":{"comment":{"tts":{"text":"!voice hola"}}}}),
        );
        assert_eq!(value["text"], "!voice hola");
        assert_eq!(value["voice"], "F1");
    }

    #[test]
    fn template_fallback_uses_the_first_resolved_path() {
        let event = json!({"intel":{"comment":{"language":{"top":"pt"}}}});
        assert_eq!(
            resolve_expression(&event, "intel.comment.language.top || 'es'"),
            Some("pt".to_owned())
        );
    }

    #[test]
    fn template_fallback_chain_covers_language_detection_absent() {
        // No processor installed: the intel namespace is missing entirely and
        // the literal default keeps the action speaking in a known language.
        let event = json!({"data":{"comment":"hola"}});
        assert_eq!(
            resolve_expression(&event, "intel.comment.language.top || 'es'"),
            Some("es".to_owned())
        );
    }

    #[test]
    fn template_fallback_skips_empty_strings_and_nulls() {
        let event = json!({"intel":{"comment":{"language":{"top":""}}},"data":{"nick":null}});
        assert_eq!(
            resolve_expression(&event, "data.nick || intel.comment.language.top || 'en'"),
            Some("en".to_owned())
        );
    }

    #[test]
    fn template_fallback_keeps_pipes_inside_literals() {
        let event = json!({"data":{}});
        assert_eq!(
            resolve_expression(&event, "data.missing || 'a||b'"),
            Some("a||b".to_owned())
        );
    }

    #[test]
    fn template_fallback_without_matches_renders_empty() {
        let event = json!({"data":{}});
        assert_eq!(resolve_expression(&event, "data.missing"), None);
    }

    #[test]
    fn event_template_truncation_never_splits_unicode() {
        let mut value = json!({"text":"{{ event.intel.comment.tts.text }}"});
        render_templates(
            &mut value,
            &json!({"intel":{"comment":{"tts":{"text":"é".repeat(5000)}}}}),
        );
        let text = value["text"].as_str().unwrap();
        assert!(text.len() <= 8 * 1024);
    }

    #[test]
    fn manifest_is_a_valid_cli_first_process_plugin() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.json");
        let source = fs::read_to_string(path).unwrap();
        // `invokeAction` option sources are a host-side extension not yet in
        // the pinned upstream validator, which requires a declarative HTTP
        // `path`. Validate everything else through the upstream parser with
        // the extended entries stripped, then check the extension shape
        // itself against the rules the host applies (exactly one transport,
        // action-id charset, declared target).
        let mut manifest_json: Value = serde_json::from_str(&source).unwrap();
        let mut invoke_sources = Vec::new();
        for action in manifest_json["actionTypes"].as_array_mut().unwrap() {
            let Some(sources) = action.get_mut("optionSources").and_then(Value::as_object_mut)
            else {
                continue;
            };
            let keys: Vec<String> = sources
                .iter()
                .filter(|(_, source)| source.get("invokeAction").is_some())
                .map(|(key, _)| key.clone())
                .collect();
            for key in keys {
                invoke_sources.push(sources.remove(&key).unwrap());
            }
            if sources.is_empty() {
                action.as_object_mut().unwrap().remove("optionSources");
            }
        }
        assert!(
            !invoke_sources.is_empty(),
            "the speak action should declare invokeAction option sources"
        );
        let action_ids: Vec<String> = manifest_json["actionTypes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|action| action["id"].as_str().map(str::to_owned))
            .collect();
        for source in &invoke_sources {
            let target = source["invokeAction"].as_str().unwrap();
            assert!(source.get("path").is_none(), "exactly one transport");
            assert!(
                target.bytes().all(|byte| byte.is_ascii_alphanumeric()
                    || matches!(byte, b'.' | b'-' | b'_')),
                "invokeAction id charset: {target}"
            );
            assert!(
                action_ids.iter().any(|id| id == target),
                "invokeAction target `{target}` must be a declared action type"
            );
        }
        let stripped = serde_json::to_string(&manifest_json).unwrap();
        let manifest = tiktools_plugin_api::manifest::PluginManifest::from_json_str(&stripped)
            .unwrap_or_else(|error| panic!("manifest should parse: {error}"));

        assert_eq!(manifest.id, "tts");
        assert_eq!(manifest.schema_version, 3);
        assert_eq!(
            manifest.runtime,
            tiktools_plugin_api::manifest::PluginRuntimeKind::Process
        );
        assert_eq!(manifest.cli_commands.len(), 17);
        assert!(manifest
            .capabilities
            .iter()
            .any(|value| value == "ui.progress"));
        assert_eq!(
            manifest.capability_provider("audio.play"),
            Some("tts.audio-play")
        );
        assert_eq!(manifest.templates.len(), 1);
        assert!(manifest.http.is_none());
        assert!(!manifest
            .capabilities
            .iter()
            .any(|value| value == "http.request"));
        assert!(!manifest
            .permissions
            .iter()
            .any(|value| value == "network.bind"));
        assert!(!source.contains("serverUrl"));
        assert!(!source.contains("apiToken"));
    }

    #[test]
    fn quickstart_speak_config_merges_reference_and_user_overrides() {
        let reference = json!({
            "speakConfig": {
                "provider": "reverb-tts",
                "referenceAudio": "/tmp/ref.wav",
                "referenceTranscript": "hello world",
                "language": "en",
            }
        });
        let config: Map<String, Value> = serde_json::from_value(json!({
            "text": "custom test",
            "inferenceSteps": 4,
        }))
        .unwrap();
        let merged = quickstart_speak_config(&reference, &config).unwrap();
        assert_eq!(merged["text"], "custom test");
        assert_eq!(merged["inferenceSteps"], 4);
        assert_eq!(merged["referenceAudio"], "/tmp/ref.wav");
        assert_eq!(merged["provider"], "reverb-tts");
    }

    #[test]
    fn quickstart_speak_config_defaults_text_when_empty() {
        let reference = json!({"speakConfig": {"provider": "reverb-tts"}});
        let config = Map::new();
        let merged = quickstart_speak_config(&reference, &config).unwrap();
        assert_eq!(merged["text"], "Hello, this is my cloned voice test.");
    }

    #[test]
    fn quickstart_speak_config_errors_without_speak_config() {
        let err = quickstart_speak_config(&json!({}), &Map::new()).unwrap_err();
        assert!(err.to_string().contains("speakConfig"));
    }

    #[test]
    fn reference_name_is_stable_for_same_content_and_trim() {
        assert_eq!(
            reference_name("abc", 1.0, Some(6.0)),
            reference_name("abc", 1.0, Some(6.0))
        );
    }

    #[test]
    fn reference_name_changes_with_content_or_trim() {
        let base = reference_name("abc", 0.0, Some(6.0));
        assert_ne!(base, reference_name("def", 0.0, Some(6.0)));
        assert_ne!(base, reference_name("abc", 1.0, Some(6.0)));
        assert_ne!(base, reference_name("abc", 0.0, None));
    }

    #[test]
    fn shell_quote_escapes_apostrophes_for_bash() {
        assert_eq!(shell_quote("hello"), "'hello'");
        assert_eq!(shell_quote("don't stop"), "'don'\\''t stop'");
    }

    #[test]
    fn progress_report_prefers_in_progress_engine_over_asr() {
        let engine = EngineState::Downloading {
            provider: "supertonic".to_owned(),
            progress: 0.4,
        };
        let asr = AsrState::Downloading { progress: 0.9 };
        let (status, progress, message) = select_progress_report(&engine, &asr).unwrap();
        assert_eq!(status, "downloading");
        assert_eq!(progress, Some(0.4));
        assert!(message.contains("supertonic"));
    }

    #[test]
    fn progress_report_falls_back_to_asr_and_failures() {
        let engine = EngineState::Idle;
        let asr = AsrState::Loading;
        assert_eq!(select_progress_report(&engine, &asr).unwrap().0, "loading");
        let asr = AsrState::Failed("network".to_owned());
        let (status, _, message) = select_progress_report(&engine, &asr).unwrap();
        assert_eq!(status, "failed");
        assert!(message.contains("ASR"));
        let engine = EngineState::Failed {
            provider: "reverb-tts".to_owned(),
            error: "checksum".to_owned(),
        };
        let (status, _, message) = select_progress_report(&engine, &asr).unwrap();
        assert_eq!(status, "failed");
        assert!(message.contains("reverb-tts"));
    }

    #[test]
    fn progress_report_is_none_when_nothing_started() {
        assert!(select_progress_report(&EngineState::Idle, &AsrState::Idle).is_none());
    }

    #[test]
    fn scoped_data_dir_accepts_root_and_plugin_specific_hosts() {
        let root = std::env::temp_dir().join(format!(
            "tts-data-dir-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        assert_eq!(scoped_data_dir(&root), root.join("tts"));
        let specific = root.join("tts");
        fs::create_dir_all(&specific).unwrap();
        assert_eq!(scoped_data_dir(&specific), specific);
        fs::create_dir_all(specific.join("tts")).unwrap();
        assert_eq!(scoped_data_dir(&specific), specific.join("tts"));
        fs::create_dir_all(specific.join("models")).unwrap();
        assert_eq!(scoped_data_dir(&specific), specific);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn progress_event_is_edge_triggered_per_percent() {
        let mut plugin = LocalTtsPlugin::default();
        assert!(plugin.progress_event().unwrap().is_none());
        *plugin.state.lock().unwrap() = EngineState::Downloading {
            provider: "supertonic".to_owned(),
            progress: 0.1,
        };
        let first = plugin.progress_event().unwrap().expect("first emission");
        assert_eq!(first.event_type, "plugin.progress");
        assert_eq!(first.data["status"], "downloading");
        assert!(
            plugin.progress_event().unwrap().is_none(),
            "same percent must not repeat"
        );
        *plugin.state.lock().unwrap() = EngineState::Downloading {
            provider: "supertonic".to_owned(),
            progress: 0.2,
        };
        assert!(
            plugin.progress_event().unwrap().is_some(),
            "a new percent emits again"
        );
    }

    #[test]
    fn progress_event_resets_when_preparation_goes_idle() {
        let mut plugin = LocalTtsPlugin::default();
        *plugin.state.lock().unwrap() = EngineState::Downloading {
            provider: "supertonic".to_owned(),
            progress: 0.1,
        };
        assert!(plugin.progress_event().unwrap().is_some());
        *plugin.state.lock().unwrap() = EngineState::Idle;
        assert!(plugin.progress_event().unwrap().is_none());
        // A fresh download of the same percent after a reset reports again.
        *plugin.state.lock().unwrap() = EngineState::Downloading {
            provider: "supertonic".to_owned(),
            progress: 0.1,
        };
        assert!(plugin.progress_event().unwrap().is_some());
    }

    #[test]
    fn optional_bool_parses_bool_string_and_number() {
        let config: Map<String, Value> = serde_json::from_value(json!({
            "a": true, "b": "false", "c": 1,
        }))
        .unwrap();
        assert_eq!(optional_bool(&config, "a"), Some(true));
        assert_eq!(optional_bool(&config, "b"), Some(false));
        assert_eq!(optional_bool(&config, "c"), Some(true));
        assert_eq!(optional_bool(&config, "missing"), None);
    }
}

tiktools_process_plugin!(LocalTtsPlugin);
