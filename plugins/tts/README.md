# Local TTS

A clean, CLI-first local text-to-speech plugin for TikTools.

This package implements the local Supertonic speech pipeline directly inside a
TikTools process plugin. It is self-contained: installing TikTools and this
`.plugin` package is enough, with no separate TTS application, server project,
or service to install. It does **not** use the older server integration path:

- no HTTP server;
- no WebSocket transport;
- no admin account, bearer token, or `serverUrl` setting;
- no server-side playback queue;
- no Vue WebView or browser tour required for normal use.

The first `prepare` action downloads the verified Supertonic model into the
plugin data directory. `speak` synthesizes a WAV there and returns an
`audio-play` host intent. The package also provides `audio.play` itself, so a
single installation can play speech locally without installing a separate audio
provider; if another provider is installed, TikTools may route playback to it.

## CLI flow

After installing the `.plugin` package in TikTools:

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
plugin-local model directory.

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

## Scope

This first version embeds the Supertonic engine only and keeps text preparation
lightweight: punctuation, symbols and language tags are handled in the plugin,
but it does not reproduce the advanced server project's number/date expansion
rules. Voice-cloning providers, remote/shared servers and the advanced HTTP
integration intentionally remain outside this package.
