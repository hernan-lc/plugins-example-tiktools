# Local TTS

A clean, CLI-first local text-to-speech plugin for TikTools.

This package implements the local Supertonic speech pipeline directly inside a
TikTools process plugin. It is self-contained: installing TikTools and this
`.plugin` package is enough, with no separate TTS application, server project,
or service to install. It does **not** use the older server integration path:

- no HTTP server;
- no WebSocket transport;
- no admin account, bearer token, or `serverUrl` setting;
- no server-side playback queue.

The package ships an optional plugin page (**Local TTS** under plugin pages)
with live model progress, a voice tester, the voice-reference store, playback
controls and the doctor report. Everything it does is also available through
CLI actions, so agents can script the same flows end-to-end.

The first `prepare` action downloads the verified Supertonic model into the
plugin data directory. `speak` synthesizes a WAV there and returns an
`audio-play` host intent. The package also provides `audio.play` itself, so a
single installation can play speech locally without installing a separate audio
provider; if another provider is installed, TikTools may route playback to it.

## CLI flow

After installing the `.plugin` package in TikTools, with the normal app host
running (or `tiktools host --ipc` in a separate terminal for headless use):

```bash
tiktools plugin enable tts
tiktools plugin start tts
tiktools plugin tts prepare --live
tiktools plugin tts status --live
tiktools plugin tts speak --live --params '{"text":"hola","voice":"F1","language":"es"}'
```

Without `--live`, the CLI only prints the dry-run action it would execute.
The equivalent generic action form is:

```bash
tiktools plugin action tts.speak --live \
  --config '{"text":"hola","voice":"F1","language":"es","volume":"1","overlap":"allow"}'
```

`prepare` starts model download/loading in the plugin process and returns its
current state instead of blocking past the action timeout. On the first run,
repeat `status --live` until it reports `ready`; large model downloads can take
several minutes on slow connections. Later runs reuse the verified files in the
plugin-local model directory. While a download or load is in progress the
plugin reports `plugin.progress` events (the `ui.progress` capability), so the
TikTools window shows the same global progress toast any plugin can use.

## Voice references (reverb-tts)

Cloning needs a 2-30 second reference WAV plus the exact words spoken in it.
References are stored by name inside the plugin data directory, so speak
configurations select them by id instead of inlining paths:

```bash
# Upload with a manual transcript (no ASR model needed):
tiktools plugin tts reference-upload --live --params '{
  "name": "My voice",
  "path": "/home/me/recording.mp3",
  "transcript": "exact words spoken in the audio",
  "language": "en",
  "startSeconds": "0",
  "durationSeconds": "8"
}'

# Or let the local ASR transcribe (run asr-prepare first):
tiktools plugin tts reference-upload --live --params '{"name":"My voice","url":"https://example.com/sample.wav"}'

tiktools plugin tts reference-list --live
tiktools plugin tts speak --live --params '{"text":"hola","provider":"reverb-tts","reference":"my-voice-1a2b3c4d"}'
tiktools plugin tts reference-delete --live --params '{"id":"my-voice-1a2b3c4d"}'
```

`reference` accepts the id from `reference-list`; inline `referenceAudio` /
`referenceTranscript` parameters still work and override the store entry when
both are present. The plugin page upload form uses the host-native file picker
and runs the same `reference-upload` action the CLI uses.

## Automation template

The manifest includes one template, **Chat command to local speech**. Its default
trigger is a TikTok chat message starting with `!voice`; the plugin removes the
prefix and speaks the remaining message locally. No custom backend observer or
server policy is involved.

## Build

Linux development builds need a C++ toolchain, CMake, `pkg-config`,
`libssl-dev` and `libasound2-dev` for the native TLS/audio dependency graph.
From this repository root:

```bash
cargo build --release --locked --manifest-path plugins/tts/Cargo.toml
```

From a TikTools checkout, package it with the normal plugin tooling:

```bash
bun scripts/task.ts plugins --plugin tts
```

The archive contains only the manifest and executable. Model weights are not
bundled; they are downloaded and hash-verified at runtime by the embedded engine.

## Providers and licensing

`supertonic` is the lightweight default provider with preset voices (`F1`-`F5`,
`M1`-`M5`). The optional `reverb-tts` provider performs voice cloning from a
2-30 second mono-compatible WAV plus the exact transcript of that reference:

```bash
tiktools plugin tts prepare --live --params '{"provider":"reverb-tts"}'
tiktools plugin tts speak --live --params '{"provider":"reverb-tts","language":"es","text":"hola","referenceAudio":"/path/reference.wav","referenceTranscript":"palabras exactas del audio"}'
```

Reverb-TTS supports `de`, `en`, `es`, `fr`, `it`, `pl` and `pt`. Its model
download is much larger than Supertonic's; weights are CC BY-NC 4.0
(non-commercial) and the codec follows the Higgs Audio 2 Community License.
Only one provider is active in a plugin process at a time; restart the plugin
process to switch providers.

## Reference audio and ASR CLI

The plugin can prepare a cloning reference without manual audio tooling. It
accepts either a local `path` or a direct HTTP(S) media `url`, decodes common
audio containers/codecs with Symphonia, trims the selection, mixes it to mono,
and writes a 24 kHz PCM WAV. Fluid Speech Pro then transcribes up to 30 seconds
locally (model download is about 800 MB, CC BY 4.0):

```bash
# One-time ASR model preparation; repeat status until ready.
tiktools plugin tts asr-prepare --live
tiktools plugin tts asr-status --live

# Download/convert/transcribe in one command.
tiktools plugin tts reference-prepare --live --params '{"url":"https://example.com/voice.mp3","startSeconds":10,"durationSeconds":6,"language":"es"}'

# Or use local media that is already on disk.
tiktools plugin tts reference-prepare --live --params '{"path":"/tmp/voice.mp3","durationSeconds":6,"language":"en"}'
```

`reference-prepare` returns `referenceAudio`, `referenceTranscript` and a
ready-to-copy `speakConfig`. The modular actions are also available:
`audio-download`, `audio-convert`, `asr-transcribe`. URLs must point directly
to media bytes; webpage URLs that require a separate extractor are outside the
plugin's scope. Reverb reference input remains WAV-only after conversion.

## Quickstart and doctor

`quickstart` chains the whole setup in one action: it prepares the ASR model
when needed, converts and transcribes the reference, loads Reverb-TTS, and
synthesizes a first cloned-voice sample. It returns the ready-to-copy
`speakConfig` plus an example `speak` command:

```bash
tiktools plugin tts quickstart --live --params '{"path":"/tmp/voice.mp3","durationSeconds":6,"language":"en","text":"Hello, this is my cloned voice."}'
```

Pass `"play": false` to prepare everything without synthesizing the test
sample. The first run can take several minutes because it downloads both the
ASR and Reverb-TTS models. Action calls time out after three minutes, but the
downloads continue in the background: re-run the same `quickstart` command
until it completes. Later runs reuse the verified cache.

`doctor` reports, in one JSON document: the data/model/generated/references
directories, cached state of both TTS providers and the ASR model, the active
provider, available reference WAVs, and suggested next steps:

```bash
tiktools plugin tts doctor --live
```

## Scope

Text normalization and sentence segmentation use the `textintel` library, while
the plugin keeps the final TTS-specific punctuation/tag handling. Voice-cloning
is embedded locally; remote/shared servers and the advanced HTTP integration
intentionally remain outside this package. Reverb reference input is WAV-only.
