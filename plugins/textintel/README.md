# Text Intelligence

Text Intelligence analyzes comments and viewer names locally with the
upstream `textintel` engine and returns structured evidence under
`event.intel`. It also carries one deliberately narrow decision-stage
processor: repeated comments and repetitive flooding patterns can propose
**TTS suppression only**.

It is still **not** a general moderation engine:

- it does not block messages in the feed;
- it does not own spam or bad-word policy;
- it does not mutate raw event fields;
- it does not execute enforcement itself.

The host validates and applies the typed decision. Broader moderation decisions
belong to TikTools host rules (`core.decision`) or to another decision-stage
plugin/agent. The host is the only enforcement boundary.

## Pipeline

```text
chat event
  → TextIntel evidence processor
  → event.intel evidence merge
  → host core.decision rules / decision processors
  → central enforcement for feed, automation, TTS and points
```

Evidence processors run in parallel over the original event. Decision-stage
processors run after evidence has merged and may only propose a typed decision.

## Evidence exposed

Stable, provider-neutral fields are promoted under `event.intel` when valid:

- `event.intel.comment.normalized`, `nfc`, `nfkc`, `casefolded`
- `event.intel.comment.language`
- `event.intel.comment.composition`
- `event.intel.comment.unicode`
- `event.intel.comment.obfuscation`
- `event.intel.comment.spam.score`
- `event.intel.comment.rebus`
- `event.intel.comment.tts`
- `event.intel.user.nickname.tts`

Provider-native detail remains under:

```text
event.intel.providers.textintel
```

Depending on the input this can include calibrated spam labels/features,
entities, transformations, transliterations, lexicon coverage, diagnostics and
spoken candidates. These fields are evidence inputs for rules, not verdicts.

## Using evidence in a host decision

Create an ordinary automation event rule, filter on evidence, and attach the
built-in `core.decision` action. Example intent:

```text
trigger: tiktok.chat
filter:  event.intel.comment.spam.score >= 0.8
action:  core.decision {
  action: suppress,
  targets: feed,tts,automation,points,
  reason: high-spam-score
}
```

`core.decision` never executes as a normal action. TikTools evaluates it as a
control-plane decision and applies it centrally. Use automation dry-run/sample
events to inspect the resulting `event.intel.decisions`.

## Settings

The settings schema controls extraction only:

- which channels are analyzed;
- Unicode/language/rebus/obfuscation/spam extraction;
- spoken-candidate selection and emoji treatment;
- engine mode and input/cache bounds.

There are intentionally no `filterSpam`, `spamThreshold`, `filterBadWords`,
or `badWords` settings. The only built-in policy is the narrow repetition
filter (`repetitionFilter`, `repetitionWindowSeconds`, `repetitionMinCount`),
which targets TTS and leaves feed/automation/points untouched. Its structured
evidence is exposed at
`event.intel.providers.textintel.comment.repetitionEvidence`.

## Failure semantics

Processor failure, timeout, overload or invalid output fails open for the raw
event and marks processing as degraded where applicable. Missing evidence is
not evidence of a clean message. If evidence processing degrades before a
decision exists, the host records an explicit degraded decision state rather
than treating the message as allowed.

## Development

Build and test against a local TikTools checkout containing the decision
contract:

```bash
cargo test --manifest-path plugins/textintel/Cargo.toml --lib \
  --config 'patch."https://github.com/nglmercer/TikTools-app".tiktools-plugin-sdk.path="/path/to/TikTools/crates/tiktools-plugin-sdk"' \
  --config 'patch."https://github.com/nglmercer/TikTools-app".tiktools-plugin-api.path="/path/to/TikTools/crates/tiktools-plugin-api"'
```

The upstream `textintel` revision is pinned deliberately in `Cargo.toml`.
Review upstream diffs and repeat latency measurements before bumping it.
