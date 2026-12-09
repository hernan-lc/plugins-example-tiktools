# Neural Moderation

Chat moderation severity classifier for TikTools: every comment is classified
as **low**, **medium** or **high** severity in one local forward pass of the
[d1-omni-600M decision model](https://huggingface.co/onnx-community/d1-omni-600M-ONNX),
with no generated tokens and no network inference.

## How it works

The plugin is the **decision middleware** of the text-intelligence pipeline.
It is composable by design: it works standalone (the textintel crate is
embedded), alongside the `textintel` plugin, or not at all — evidence from
both middlewares is merged by the host before the sequential decision stage.

1. **textintel fusion** — the crate analyzes the comment locally: unicode
   normalization, language detection, obfuscation features and rebus decode.
   When an obfuscated text decodes confidently (`1d10t` → `idiot`) the decoded
   reading is what gets judged.
2. **Structured decision state** — the model does not receive bare text: the
   state is a JSON object carrying the message plus the deterministic
   textintel signals (language, obfuscation evidence, decode flag), so the
   verdict is rendered with the text AND the evidence together.
3. **d1-omni decision pass** — the state renders as one `choice` question
   with three options (`low` / `medium` / `high`) and the bidirectional trunk
   scores every option's `<mask>` marker in a single forward pass. The
   instruction rubric is calibrated so death threats are high severity even
   without profanity, while positive crude language is not.
3. **Evidence** — published at
   `event.intel.providers.moderation.comment.moderation` with the severity,
   confidence and per-option probabilities, inspectable from automations.
4. **Decision** — the decision processor proposes suppression for severe
   verdicts: feed + TTS for `high` by default, configurable per level
   (`none` / `tts` / `feed-tts`).

## Model

The ONNX build of `LiquidAI/d1-omni-600M` (license `lfm1.0`, non-commercial
terms — review before use) is downloaded from Hugging Face on first use.
Every file is pinned by trusted size and sha256:

| file | size | purpose |
|---|---|---|
| `model_quantized.onnx` | 0.4 MB | q8 text graph: token ids → option logits |
| `model_quantized.onnx_data` | 406 MB | external weights |
| `tokenizer.json` | 4.7 MB | LFM2 BPE tokenizer |

## CLI

```sh
tiktools plugin moderation prepare    # download the verified model files
tiktools plugin moderation status     # readiness and per-file state
tiktools plugin moderation classify --params '{"text":"hola"}'
```

## Settings

- `enabled` (default `true`) — classify comments and publish evidence.
- `maxInputChars` (default `220`) — input truncation bound.
- `useTextintel` (default `true`) — normalize/decode before classifying.
- `decodeConfidence` (default `0.55`) — minimum rebus decode confidence to
  replace the classifier input.
- `highSeverityAction` (default `feed-tts`) — suppression for high verdicts.
- `mediumSeverityAction` (default `none`) — suppression for medium verdicts.

The analyze processor never blocks the chat pipeline: while the model is
missing or still downloading, enrichment passes through silently, and an
inference timeout degrades to pass-through rather than dropping messages.

## Execution provider and timeouts

Inference prefers the WebGPU execution provider (Dawn Vulkan on Linux, D3D12
on Windows) and falls back to CPU when no usable GPU exists or the GPU session
fails to load. `TIKTOOLS_MODERATION_EP=cpu` forces CPU-only inference;
`TIKTOOLS_MODERATION_WEBGPU_BUFFER_CACHE=disabled|lazy|simple|bucket` tunes
the Dawn buffer cache (default `bucket`). On the reference machine a warm
WebGPU classification takes ~140 ms versus ~1 s on CPU, with identical
verdicts; the CPU path is a correctness fallback, not a performance one.

Manifest timeouts cover queueing plus execution, and all calls in this
process are serialized, so they must absorb the analyze ahead of a decision:
`moderation.analyze` allows 2000 ms (one warm CPU pass fits, with queueing
headroom on GPU) and `moderation.decision` 1500 ms (its own work is trivial;
the budget is queueing behind in-flight analyzes). First use is still cold —
session load plus first inference takes several seconds — so the first
message or two sheds to pass-through before the warm path engages.
