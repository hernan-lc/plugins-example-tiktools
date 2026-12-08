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

When `text` contains a legacy bang-style command, the plugin removes the
leading `!` token before searching: `!play vaundy`, `!randomkey Daft Punk`,
`!sonora Beethoven` and `!number 42` all search for the text after the command,
not for the command itself (otherwise a track literally named `!play` could be
played). For other host-supported prefixes prefer the parsed `event.data.args`,
or set the optional `stripPrefix` field — any string is accepted, e.g. `play`,
`/play`, `!p` or `song:` — and only that exact prefix will be removed.

`position` is a 1-based queue position: `1` puts the hit right after the playing
track, `2` leaves one upcoming track ahead, and so on. Leave it empty to add the
hit after the tracks queued by hand. To play the hit now, use `sonora.search-play`.
The bundled command templates already pass `event.data.args`, so they do not
depend on the compatibility prefix stripping above.

Only these six actions are shipped. The wider WebDeck reference integration
also exposes queue/lyrics/provider reads, seek, volume, mute, shuffle, repeat,
like, provider switching and link queueing; they are intentionally omitted
here.

## Rule templates

The schema-v3 manifest ships four automation templates, available from the
Automations gallery while the plugin is installed, enabled and available:
**Song request to Sonora queue**, **Chat command to Skip to next track in
Sonora**, **Chat command to Pause playback in Sonora** and **Chat command to
Resume playback in Sonora**. TikTools namespaces them as
`sonora/<template-id>`; they do not become user-owned copies, and they
disappear from the next snapshot when the plugin is disabled or uninstalled.
Their default command names are `play` (queue), `skip`, `stop` (pause) and
`play` (resume); review those parameters before applying several templates
together, because the queue and resume defaults collide unless changed.

The song-request template uses a `live.chat` trigger and the host-parsed
command envelope: `event.data.command` equals the template's **Command name**
parameter (`play` by default, without any prefix) and `event.data.args` must
not be empty. It passes those arguments directly to `sonora.search-add` as
`text` with `kind` set to `song`, so `!play Daft Punk`, `/play Daft Punk` and
the other supported chat prefixes all queue `Daft Punk` without using
`stripPrefix`. The event carries a 15-second per-viewer cooldown so one viewer
cannot flood the queue; tune or remove it in the event editor after applying.
The skip, pause and resume templates use the same parsed-command match and a
3-second per-viewer cooldown.

The same song-request wiring done by hand is two records: an action of type
`sonora.search-add` with `text` set to `{{ event.data.args }}` and `kind` set
to `song`, plus an event with trigger `live.chat`, an `eq` filter on
`event.data.command` for `play`, a `neq` filter on `event.data.args` for an
empty value and the action in `actionIds`.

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

## Portable template copy

`templates.json` mirrors the same four templates for manual/CLI import or older
hosts. On current TikTools prefer the gallery entries because they are managed
with the plugin; importing the file creates user-owned copies instead. To stage
the portable copy disabled for review, point the TikTools control CLI at this
repository checkout:

```sh
bun run tiktools template import /path/to/plugins-example-tiktools/plugins/sonora/templates.json --disabled
```

Each rule matches the parsed `event.data.command` envelope field, so any chat
prefix such as `!`, `/`, `-`, `.`, `$`, `>` or `?` triggers it. Do not apply one shared
`--param command=...` override to the whole file unless you intentionally want
every playback control to use the same command word.
