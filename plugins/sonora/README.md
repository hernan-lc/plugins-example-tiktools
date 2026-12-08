# Sonora

Control a running [Sonora](https://github.com/sonorahq/sonora) music player from
TikTools. The plugin is a small Rust `process` plugin that speaks Sonora's own
control socket — the same line-oriented protocol 2 its CLI uses — so no host
changes and no additional TikTools capability are required.

## Actions

| Action id | Action | Arguments | Sonora request |
| --- | --- | --- | --- |
| `sonora.search-play` | Sonora: Search and play | `text`, `stripPrefix` (optional), `kind` (`song` / `album` / `artist` / `playlist`) | `{"queue":{"play":[{"search":{...}}]}}` |
| `sonora.search-add` | Sonora: Search and add to queue | `text`, `stripPrefix` (optional), `kind` (`song` / `album` / `artist` / `playlist`), `position` (optional) | `{"queue":{"add":[{"search":{...}}]}}` or `{"queue":{"at":{"items":[...],"position":N}}}` |
| `sonora.play` | Sonora: Play | — | `{"playback":"play"}` |
| `sonora.pause` | Sonora: Pause | — | `{"playback":"pause"}` |
| `sonora.next` | Sonora: Next track | — | `{"playback":"next"}` |
| `sonora.previous` | Sonora: Previous track | — | `{"playback":"previous"}` |

`text` supports TikTools event placeholders, so a song request can be driven
directly by a chat comment, e.g. `{{ event.data.comment }}`.

When `text` comes from a chat command, the plugin removes the leading command
token before searching: `!play vaundy`, `!randomkey Daft Punk`, `!sonora Beethoven`
and `!number 42` all search for the text after the command, not for the command
itself (otherwise a track literally named `!play` could be played). Set the
optional `stripPrefix` field to override this — any string is accepted, e.g.
`play`, `!p` or `song:` — and only that exact prefix will be removed.

`position` is a 1-based queue position: `1` puts the hit right after the playing
track, `2` leaves one upcoming track ahead, and so on. Leave it empty to add the
hit after the tracks queued by hand. To play the hit now, use `sonora.search-play`.

Only these six actions are shipped. The wider WebDeck reference integration
also exposes queue/lyrics/provider reads, seek, volume, mute, shuffle, repeat,
like, provider switching and link queueing; they are intentionally omitted
here.

## Rule template

The manifest ships the **Song request to Sonora queue** automation template
(schema v3), importable from the Automations gallery in one click. It wires a
`tiktok.chat` trigger filtered to comments starting with a command prefix
(default `!play`, configurable through the template's **Command prefix**
parameter) to `sonora.search-add` with `text` set to `{{ event.data.comment }}`
and `stripPrefix` set to the command — a comment like `!play Daft Punk` queues
`Daft Punk`. The event carries a 15-second per-viewer cooldown so one viewer
cannot flood the queue; tune or remove it in the event editor after applying.

The same wiring done by hand is two records: an action of type
`sonora.search-add` with the config above, plus an event with trigger
`tiktok.chat`, a `starts-with` filter on `event.data.comment` for `!play `
(note the trailing space, so bare `!play` and lookalikes such as `!playlist`
do not fire) and the action in `actionIds`.

## Connection

The socket is discovered in this order:

1. The plugin setting **Socket path** (`socketPath`), configurable in the
   TikTools plugin settings UI. This is the reliable override under TikTools:
   the launcher clears the plugin process environment, so arbitrary variables
   are not forwarded.
2. `SONORA_SOCKET` environment variable, when the plugin is launched directly
   with it in its environment.
3. `$XDG_RUNTIME_DIR/sonora.sock` (the default Sonora location; the host does
   forward `XDG_RUNTIME_DIR` to plugins).
4. `$XDG_CACHE_HOME/sonora/sonora.sock`, or
   `$HOME/.cache/sonora/sonora.sock` when `XDG_CACHE_HOME` is unset.

Sonora must already be running; otherwise the action reports that the socket
could not be reached.

Linux and macOS use Sonora's Unix socket. On Windows Sonora listens on the named
pipe `\\.\pipe\sonora.sock`, which is the default there; the **Socket path** setting
can override it. The same protocol 2 request and reply lines are used on every
platform.

## Security

Each action sends exactly one request and validates it first. Streaming
(`watch`) requests and local file paths are rejected, replies are size-bounded,
and the 20-second answer timeout stays below the host's default action timeout.
Refusals from Sonora are surfaced as readable action errors.

## Build and test

```bash
cargo test -p tiktools-sonora-plugin
```

## Chat command templates

`templates.json` ships four ready automation rules: queue a song plus
skip/pause/resume playback control. Import them into TikTools with the
control CLI (inside the TikTools repo):

```sh
bun run tiktools template import plugins/sonora/templates.json --param command=play
```

Or import a single rule straight from the template gallery once the host
learns to merge plugin-shipped templates (work in progress). Each rule
matches the parsed `event.data.command` envelope field, so any chat
prefix (`!`, `/`, `-`, `.`) triggers it.
