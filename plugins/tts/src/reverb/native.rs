//! ONNX Runtime graphs for Reverb-TTS, adapted from SonicBoom's native
//! provider without its server or job-control machinery. GPU execution
//! (Vulkan via the WebGPU EP) follows the upstream default.

use std::path::{Path, PathBuf};
use std::thread;

use anyhow::{anyhow, Context, Result};
use ort::session::{Session, SessionInputValue};
use ort::value::{Tensor, TensorRef};
use rand::rngs::StdRng;

use super::audio;
use super::sampler::{self, SamplerConfig, CODEBOOKS, CODES};

const LAYERS: usize = 24;
const KV_HEADS: usize = 6;
const HEAD_DIM: usize = 128;
const HIDDEN: usize = 1024;
pub const SAMPLES_PER_FRAME: usize = 960;
pub const SAMPLE_RATE: u32 = 24_000;

type Inputs<'a> = Vec<(&'static str, SessionInputValue<'a>)>;

fn fail(context: &str, error: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("reverb-tts {context}: {error}")
}

fn base_builder(threads: usize) -> Result<ort::session::builder::SessionBuilder> {
    let environment = crate::engine::environment()?;
    Session::builder(&environment)
        .map_err(|error| fail("session setup", error))?
        .with_intra_threads(threads.clamp(1, 32))
        .map_err(|error| fail("thread setup", error))
}

fn session(path: PathBuf, threads: usize, gpu: bool) -> Result<Session> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if !gpu {
        // The Higgs codec graphs stay on the CPU pinned: SonicBoom bisected
        // the decoder's silence on the WebGPU EP to one stride-3 ConvTranspose
        // node (Dawn computes strides 3/6/7/12 wrong), and the encoder adds
        // risk without meaningful gain. Buffer-cache modes do not change it.
        eprintln!("reverb-tts: {name} on CPU (pinned)");
        let mut builder = base_builder(threads)?;
        return builder
            .commit_from_file(&path)
            .map_err(|error| fail(&format!("load {}", path.display()), error));
    }
    // Dawn faults when GPU sessions are created or run concurrently, and the
    // sibling sessions load in parallel scoped threads below, so creation is
    // serialized through the process-wide GPU lock.
    let _gpu = crate::gpu::gpu_lock();
    let candidate = crate::gpu::with_gpu(base_builder(threads)?);
    eprintln!(
        "reverb-tts: {name} on {}",
        if candidate.gpu {
            "Vulkan (WebGPU EP)"
        } else {
            "CPU"
        }
    );
    let mut builder = candidate.builder;
    match builder.commit_from_file(&path) {
        Ok(session) => Ok(session),
        Err(error) if candidate.gpu => {
            eprintln!("reverb-tts: GPU session for {name} failed ({error}); retrying on CPU");
            let mut cpu = base_builder(threads)?;
            cpu.commit_from_file(&path)
                .map_err(|error| fail(&format!("load {}", path.display()), error))
        }
        Err(error) => Err(fail(&format!("load {}", path.display()), error)),
    }
}

fn joined<T>(handle: thread::ScopedJoinHandle<'_, Result<T>>) -> Result<T> {
    handle
        .join()
        .unwrap_or_else(|_| Err(anyhow!("reverb-tts load worker panicked")))
}

/// Reference codec codes `[8, frames]` in row-major order.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceCodes {
    pub codes: Vec<i64>,
    pub frames: usize,
    pub speech_frames: usize,
}

impl VoiceCodes {
    pub fn pace_frames(&self) -> usize {
        self.speech_frames.clamp(1, self.frames.max(1))
    }
}

/// Keys and values of the prompt prefix, reused by every diffusion pass.
pub struct Prefix {
    k: Vec<f32>,
    v: Vec<f32>,
    len: usize,
    reference_frames: usize,
}

pub struct ReverbNative {
    tokenizer: tokenizers::Tokenizer,
    embed_prefix: Session,
    core: Session,
    embed_target: Session,
    heads: Session,
    encoder: Session,
    decoder: Session,
}

impl ReverbNative {
    pub fn open(dir: &Path, threads: usize) -> Result<Self> {
        let onnx = |name: &str| dir.join("onnx").join(name);
        let (tokenizer, embed_prefix, core, embed_target, heads, encoder, decoder) =
            thread::scope(|scope| {
                let encoder = scope.spawn(|| session(onnx("codec_encoder.onnx"), threads, false));
                let decoder = scope.spawn(|| session(onnx("codec_decoder.onnx"), threads, false));
                let tokenizer = scope.spawn(|| {
                    tokenizers::Tokenizer::from_file(dir.join("model/tokenizer.json"))
                        .map_err(|error| anyhow!("reverb-tts tokenizer: {error}"))
                });
                let core = scope.spawn(|| session(onnx("core.onnx"), threads, true));
                let embed_prefix =
                    scope.spawn(|| session(onnx("embed_prefix.onnx"), threads, true));
                let embed_target =
                    scope.spawn(|| session(onnx("embed_target.onnx"), threads, true));
                let heads = scope.spawn(|| session(onnx("heads.onnx"), threads, true));
                (
                    joined(tokenizer),
                    joined(embed_prefix),
                    joined(core),
                    joined(embed_target),
                    joined(heads),
                    joined(encoder),
                    joined(decoder),
                )
            });
        Ok(Self {
            tokenizer: tokenizer?,
            embed_prefix: embed_prefix?,
            core: core?,
            embed_target: embed_target?,
            heads: heads?,
            encoder: encoder?,
            decoder: decoder?,
        })
    }

    pub fn tokenize(&self, prompt: &str) -> Result<Vec<i64>> {
        let encoding = self
            .tokenizer
            .encode(prompt, false)
            .map_err(|error| fail("tokenizer", error))?;
        Ok(encoding.get_ids().iter().map(|&id| i64::from(id)).collect())
    }

    /// Encode 24 kHz mono reference PCM to codec codes.
    pub fn encode_reference(&mut self, pcm24: &[f32]) -> Result<VoiceCodes> {
        let mut wav = audio::raise_quiet(pcm24);
        let padded = wav.len().div_ceil(SAMPLES_PER_FRAME) * SAMPLES_PER_FRAME;
        wav.resize(padded, 0.0);
        let wav16 = crate::engine::resample_reference(&wav, SAMPLE_RATE, 16_000);
        let speech = audio::speech_length(&wav, SAMPLE_RATE);
        let frames = wav.len() / SAMPLES_PER_FRAME;
        let wav24_t = TensorRef::from_array_view(([1usize, 1, wav.len()], &*wav))
            .map_err(|error| fail("reference input", error))?;
        let wav16_t = TensorRef::from_array_view(([1usize, wav16.len()], &*wav16))
            .map_err(|error| fail("reference input", error))?;
        let inputs: Inputs = vec![("wav24", wav24_t.into()), ("wav16", wav16_t.into())];
        let outputs = self
            .encoder
            .run(inputs)
            .map_err(|error| fail("reference encoding", error))?;
        let (shape, data) = outputs["codes"]
            .try_extract_tensor::<i64>()
            .map_err(|error| fail("reference codes", error))?;
        if shape.len() != 3 || shape[1] as usize != CODEBOOKS || shape[2] as usize != frames {
            return Err(anyhow!(
                "reverb-tts reference codes: unexpected shape {shape:?}, expected [1, 8, {frames}]"
            ));
        }
        if data.iter().any(|&code| !(0..CODES as i64).contains(&code)) {
            return Err(anyhow!("reverb-tts reference codes: code out of range"));
        }
        Ok(VoiceCodes {
            codes: data.to_vec(),
            frames,
            speech_frames: ((speech * 25.0).round_ties_even() as usize).clamp(1, frames),
        })
    }

    /// Run the prompt prefix once and keep its keys and values.
    pub fn run_prefix(&mut self, text_ids: &[i64], voice: &VoiceCodes) -> Result<Prefix> {
        let ids_t = TensorRef::from_array_view(([1usize, text_ids.len()], text_ids))
            .map_err(|error| fail("prefix input", error))?;
        let codes_t =
            TensorRef::from_array_view(([1usize, CODEBOOKS, voice.frames], &*voice.codes))
                .map_err(|error| fail("prefix input", error))?;
        let inputs: Inputs = vec![("text_ids", ids_t.into()), ("ref_codes", codes_t.into())];
        let outputs = self
            .embed_prefix
            .run(inputs)
            .map_err(|error| fail("prefix embedding", error))?;
        let (shape, x) = outputs["x"]
            .try_extract_tensor::<f32>()
            .map_err(|error| fail("prefix embedding", error))?;
        let len = shape[1] as usize;
        let x = x.to_vec();
        drop(outputs);
        let (_, kv) = self.core_run(&x, len, 0, &[], &[], &vec![0.0; len * len], true)?;
        let (k, v) = kv.context("reverb-tts prefix did not return keys and values")?;
        Ok(Prefix {
            k,
            v,
            len,
            reference_frames: voice.frames,
        })
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn core_run(
        &mut self,
        x: &[f32],
        s: usize,
        past: usize,
        past_k: &[f32],
        past_v: &[f32],
        bias: &[f32],
        want_kv: bool,
    ) -> Result<(Vec<f32>, Option<(Vec<f32>, Vec<f32>)>)> {
        let kv_shape = [LAYERS, 1, KV_HEADS, past, HEAD_DIM];
        let inputs: Inputs = vec![
            (
                "x",
                TensorRef::from_array_view(([1usize, s, HIDDEN], x))
                    .map_err(|error| fail("core input", error))?
                    .into(),
            ),
            (
                "past_k",
                TensorRef::from_array_view((kv_shape, past_k))
                    .map_err(|error| fail("core input", error))?
                    .into(),
            ),
            (
                "past_v",
                TensorRef::from_array_view((kv_shape, past_v))
                    .map_err(|error| fail("core input", error))?
                    .into(),
            ),
            (
                "bias",
                TensorRef::from_array_view(([s, past + s], bias))
                    .map_err(|error| fail("core input", error))?
                    .into(),
            ),
        ];
        let outputs = self
            .core
            .run(inputs)
            .map_err(|error| fail("core pass", error))?;
        let hidden = outputs["hidden"]
            .try_extract_tensor::<f32>()
            .map_err(|error| fail("core output", error))?
            .1
            .to_vec();
        let kv = if want_kv {
            let k = outputs["new_k"]
                .try_extract_tensor::<f32>()
                .map_err(|error| fail("core output", error))?
                .1
                .to_vec();
            let v = outputs["new_v"]
                .try_extract_tensor::<f32>()
                .map_err(|error| fail("core output", error))?
                .1
                .to_vec();
            Some((k, v))
        } else {
            None
        };
        Ok((hidden, kv))
    }

    /// One pass over the target: tokens `[8, F]` -> log-probabilities `[8, F, 1024]`.
    #[allow(clippy::too_many_arguments)]
    fn target_pass(
        &mut self,
        tokens: &[i64],
        frames: usize,
        past: usize,
        past_k: &[f32],
        past_v: &[f32],
        bias: &[f32],
    ) -> Result<Vec<f32>> {
        let tokens_t = TensorRef::from_array_view(([1usize, CODEBOOKS, frames], tokens))
            .map_err(|error| fail("target input", error))?;
        let inputs: Inputs = vec![("tokens", tokens_t.into())];
        let outputs = self
            .embed_target
            .run(inputs)
            .map_err(|error| fail("target embedding", error))?;
        let x = outputs["x"]
            .try_extract_tensor::<f32>()
            .map_err(|error| fail("target embedding", error))?
            .1
            .to_vec();
        drop(outputs);
        let (hidden, _) = self.core_run(&x, frames, past, past_k, past_v, bias, false)?;
        let hidden_t = Tensor::from_array(([1usize, frames, HIDDEN], hidden))
            .map_err(|error| fail("heads input", error))?;
        let inputs: Inputs = vec![("hidden", hidden_t.into())];
        let outputs = self
            .heads
            .run(inputs)
            .map_err(|error| fail("heads pass", error))?;
        let log_probs = outputs["log_probs"]
            .try_extract_tensor::<f32>()
            .map_err(|error| fail("heads output", error))?
            .1
            .to_vec();
        Ok(log_probs)
    }

    /// Run masked diffusion sampling over `frames` target frames.
    pub fn generate_codes(
        &mut self,
        prefix: &Prefix,
        frames: usize,
        config: &SamplerConfig,
        rng: &mut StdRng,
    ) -> Result<Vec<i64>> {
        let stride = prefix.len + frames;
        let plain = vec![0.0f32; frames * stride];
        let mut polish = plain.clone();
        for row in 0..frames {
            for col in prefix.len - prefix.reference_frames..prefix.len {
                polish[row * stride + col] = config.polish_bias;
            }
        }
        sampler::sample(frames, config, rng, |tokens, books, polishing| {
            let bias = if polishing { &polish } else { &plain };
            let all = self.target_pass(tokens, frames, prefix.len, &prefix.k, &prefix.v, bias)?;
            let row = frames * CODES;
            Ok(all[books.start * row..books.end * row].to_vec())
        })
    }

    /// Decode `[8, frames]` codes to 24 kHz mono samples.
    pub fn decode(&mut self, codes: &[i64], frames: usize) -> Result<Vec<f32>> {
        let codes_t = TensorRef::from_array_view(([1usize, CODEBOOKS, frames], codes))
            .map_err(|error| fail("decoder input", error))?;
        let inputs: Inputs = vec![("codes", codes_t.into())];
        let outputs = self
            .decoder
            .run(inputs)
            .map_err(|error| fail("codec decoding", error))?;
        let (_, samples) = outputs["audio"]
            .try_extract_tensor::<f32>()
            .map_err(|error| fail("codec output", error))?;
        Ok(samples.to_vec())
    }
}
