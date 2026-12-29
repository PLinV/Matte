# API specifications

What each API has, call by call. What the ideas behind them are (the
manifest, intents, an app's life) is in [the parent folder](../README.md).

- **Sandboxed apps** call the Varlink interfaces below. Their definitions
  are the `.varlink` files of [`api/`](../../../api), which the system is
  built from.
- **System apps** call the `matte-app` crate:

| Page | What it covers |
|---|---|
| [Video player](player.md) | `play`, `PlaybackProgress`, `PlaybackEnded`, resuming, servers |
| [Music player](music.md) | `play_music`, its queue, `MusicEvent` |
| [Sound](audio.md) | `audio_start`: sound the app makes itself |
| [Content for Home](content.md) | `publish`: featured titles, Continue watching, rows |
| [Live TV](live-tv.md) | Channel providers: `publish_lineup`, `publish_guide`, resolving a channel |
| [Storing data](storage.md) | `local_storage`, `cache_storage` |
| [Notifications](notifications.md) | `flash`, `notify` |
| [System API](system.md) | What only system apps may ask |
| [Protocol](protocol.md) | The messages under the crate |

# System APIs of sandboxed apps (Varlink)

A sandboxed app reaches the system through Varlink interfaces, one Unix
socket each in `/run/matte/` inside its container ([decision
0039](../../decisions/0039-varlink-system-apis.md)). A permission it doesn't
have is a socket that isn't there. The system knows which app is calling
by the socket; an app never sends its id. The `.varlink`
files in [`api/`](../../../api) are the reference; `varlinkctl introspect
unix:/run/matte/ui.sock dev.mattetv.ui.v1` prints one from inside an app.

Use [`matte-sdk`](../sdk-quickstart.md) rather than the protocol by hand.

| Socket | Interface | Who has it |
|---|---|---|
| `lifecycle.sock` | `dev.mattetv.lifecycle.v1` | every app |
| `ui.sock` | `dev.mattetv.ui.v1` | every app |
| `storage.sock` | `dev.mattetv.storage.v1` | `storage.shared.media:ro` / `:rw` |
| `apps.sock` | `dev.mattetv.apps.v1` | `apps.install` (an app store) |
| `player.sock`, `content.sock`, `notify.sock`, `music.sock` | `dev.mattetv.player.v1`, `dev.mattetv.content.v1`, `dev.mattetv.notify.v1`, `dev.mattetv.music.v1` | `min_api` names it |
| `audio.sock` | `dev.mattetv.audio.v1` | `min_api` names it |

`gpu` adds no socket: the render node and the box's GPU drivers
([decision 0037](../../decisions/0037-app-sandbox.md)), for `GetRenderNode`
and `AttachDmabuf` below.

The protocol: JSON objects ended by a NUL byte. File descriptors travel
with the message they belong to (`SCM_RIGHTS`). Bounds, per connection: a
message is at most 64 KiB and carries at most 8 fds. Past either, the
connection is closed. An `Events` call with `"more": true` turns its
connection into an event stream: make calls on another connection.

## dev.mattetv.lifecycle.v1

See [An app's
life](../lifecycle.md) and [Intents](../intents.md).

| Method | |
|---|---|
| `Ready()` | The first frame is coming. An update's first launch must call it within 15 s, or it is rolled back. |
| `Events()` (more) | `open` (with its `intent`: `{"kind": "launch"}`, the start screen, or a `uri` one), `suspend`, `resume`, `stop` (save and exit). One stream per app. |
| `RequestQuit()` | Leave, as Back on the first screen. |
| `SendIntent(intent)` | Have the system open the app that accepts it. `intent` is `{"kind": "uri", "uri": "tmdb://movie/1003596"}`. `InvalidIntent` if it isn't well formed, or is a `launch`, the system's; if no app accepts it, the viewer is told, not the sender. |

## dev.mattetv.ui.v1

The app draws into its own buffers: memfds sized for the surface,
sealed with `F_SEAL_SHRINK | F_SEAL_GROW` (an unsealed one is refused), in
`rgba8888-premultiplied` (bytes R, G, B, A). The shell maps them
read-only and copies each committed frame at once, so `released` follows
each commit. `frame` comes once that frame is on screen (after the
display's refresh): draw one frame per `frame` event, and an app draws at
the refresh rate at most, not at all while the screen is off.

| Method | |
|---|---|
| `CreateSurface(width, height, format, scale_hint)` | One surface, at most 3840x2160. Smaller ones are scaled to the screen. |
| `AttachBuffer(surface, buffer_index, buffer_fd, offset, stride, width, height)` | Up to 3 buffers, once each. `stride` in bytes, `offset + stride * height` within the memfd. |
| `GetRenderNode()` | The render node (`/dev/dri/renderD128`) when the app has `gpu` and the shell draws with the GPU; null otherwise (draw into memfds). |
| `AttachDmabuf(surface, buffer_index, plane_fds, width, height, fourcc, modifier, offsets, pitches)` | With `gpu`: one GPU buffer (at most 3), 1 to 4 planes, `plane_fds` indices into the call's fds. Composed without a copy; `released` once the shell no longer reads it. |
| `Commit(surface, buffer_index, damage)` | Show it. `damage` is the changed rectangles (empty: all). |
| `GetLanguage()` | The viewer's language, a BCP 47 tag (`en`, `fr`, `pt-BR`): show the app's text in it if it can. Once asked, `Events` also sends `language` when the viewer chooses another. The container starts with it as `MATTE_LANGUAGE`, and as `LANGUAGE` (`pt_BR`) for gettext. |
| `RequestText(title, max_length, secret, subtitle, initial, min_length, done_label, layout)` | The system keyboard (`layout: address` for a server address). The text comes back as a `text` event; keys never reach the app. |
| `Events()` (more) | `resize` (first), `frame` (draw now), `released` (buffer free again), `action` (`up`, `ok`, `back`, ...), `text`, `visible`, and `language` after `GetLanguage`. |

Errors are typed: `TooLarge`, `BadFormat`, `BadBuffer` (with the reason),
`NoSuchSurface`, `NoSuchBuffer`, `TooManyBuffers`, `Busy`.

## dev.mattetv.storage.v1

The viewer's drives, by opaque handles: never paths.

| Method | |
|---|---|
| `Locations()` | The root handles (`media`: the drives). |
| `List(handle, offset)` | Up to 1000 entries (files and folders; links aren't shown), and whether there are more. |
| `Open(handle, write)` | The file's fd comes with the reply. `write` needs `:rw`. |
| `Create(directory, name)` | A new file (`:rw`), its fd with the reply. |

## dev.mattetv.player.v1, dev.mattetv.content.v1, dev.mattetv.notify.v1, dev.mattetv.music.v1

Each on its own socket when `min_api` names it (`"player": 1`,
`"content": 1`, `"notify": 1`, `"music": 1`); decisions
[0040](../../decisions/0040-player-content-notify-apis.md) and
[0061](../../decisions/0061-music-player.md).

| Method | |
|---|---|
| `player.Play(url, title, subtitle, start_ms, headers, about, chapters, trickplay, audio, subtitles, skip, audio_stream, subtitle_stream, subtitle_external)` | The system player plays `url` full screen (http or https only); ignored while the app isn't on screen. `headers` (a token) are sent with each request and never logged or shown. `audio`: sound tracks at URLs of their own, `url` being the video alone (adaptive streaming); `subtitles`: WebVTT, SRT or ASS at URLs of their own; `skip`: parts passed over as playback reaches them, a seek into one plays it ([decision 0052](../../decisions/0052-separate-sources-and-skips.md)). `audio_stream`, `subtitle_stream` (-1: none) and `subtitle_external`: the tracks it starts with, by container stream index or place in `subtitles` ([decision 0062](../../decisions/0062-starting-tracks.md)). A system older than these answers `InvalidParameter` naming the first: call again without them. |
| `player.OpenStream(video_fd, audio_fd, audio_offset_ms)` | Play app-fed video under the UI. A fatal video decode error stops both tracks and produces an `ended` event with an error. |
| `player.Events()` (more) | `progress` (opened, started, paused, every 10 s), then `ended` (`finished`, or `error` for the viewer). |
| `player.Decoders()` | What the player decodes on this box, as the settings are now: `video` and `audio` codecs (FFmpeg's names), each with its `hardware` decoders (`api`, `profiles`, largest picture) and `software` (the CPU decodes what they don't). A codec left out doesn't play ([decision 0067](../../decisions/0067-what-the-box-decodes.md)). A system older than it answers `MethodNotFound`. |
| `content.Publish(id, kind, title, items)` | A row on Home (`featured`, `continue_watching`, `up_next`, `trending`, `other`), kept until replaced, whether the app runs or not. 8 rows, 40 items each. |
| `content.Unpublish(id)` | |
| `notify.Notify(text, tone, history)` | A toast, 200 characters, 6 a minute. `history`: kept in Quick settings. |
| `music.Play(items, start, start_ms, headers)` | The system's music player plays `items` in order (http or https only), and goes on once the app is left ([Music](music.md)); ignored while the app isn't on screen. |
| `music.Events()` (more) | `progress` (which item, where), then `ended`. |

Pictures (a poster, trickplay sheets, cards, backdrops) are paths inside
the container under `/data` or `/cache`. The shell copies each when it
is called: a regular file, 4 MiB at most, no symlink on the way. Write
it before the call; changing it after does nothing.

## dev.mattetv.apps.v1

For app stores, with the `apps.install` permission; [decision
0060](../../decisions/0060-installing-apps.md). The system installs: the
store asks and can quit, Home shows the progress. The store is the
installer of what it installs, and the only one (with Settings) that
updates or uninstalls it.

| Method | |
|---|---|
| `SetRepositoryKeys(repository, text)` | Your repository's file (`matte-repo.toml`, format 2): the keys of its apps ([decision 0036](../../decisions/0036-app-signatures.md)). Your installs are checked with these only, at install and at every launch. Hand it over again after each refresh. |
| `Inspect(reference)` | `manifest` (the config blob, JSON), `digest`, `payload_size` of an artifact, a tag or a digest, signature checked, payload not downloaded. `NotForThisBox` when it is published for other architectures only: say so before offering to install. |
| `Install(reference)` | `registry/repository@sha256:…`: a digest, not a tag. Queued; the reply is the job's number. An app you installed already is updated, its data kept. Another store's app is refused (in the job). |
| `Jobs()` (more) | Your jobs, all first, then each change: `queued`, `downloading` (`downloaded` of `total` bytes), `installing`, `done`, `failed` with `error`. Ended jobs stay listed an hour. |
| `Uninstall(id)` | An app you installed, with its data. `NotYours` for another's. |
| `List()` | The sandboxed apps installed; `mine` for yours. |

## dev.mattetv.audio.v1

Sound the app makes itself (a music service's player, a synthesiser),
played by the system player while the app stays on screen, when `min_api`
names it (`"audio": 1`); [decision 0041](../../decisions/0041-encore.md),
[Sound](audio.md).

| Method | |
|---|---|
| `Events()` (more) | `started`, with the pipe to write into as the reply's fd once the player reads it; `ended`, with `error` for the viewer when it couldn't play. What the shell says before the app listens waits for it. |
| `Start(rate, channels)` | A stream of interleaved S16LE samples, 8 to 192 kHz, 1 to 8 channels (else `BadFormat`), in place of the app's own. For the app on screen only: else `ended` with why. |
| `Pause()`, `Resume()` | Hold the sound at once, and go on. A skip or a seek is a new `Start`. |
| `Stop()` | End it; closing the pipe does too. |

The pipe takes a WAV header (`matte_api::audio::wav_header`), then the
samples. Writes block while the player holds enough, which paces the app;
a write that fails (`EPIPE`) means the stream is over. The stream ends
when the app leaves the top (Back, Home, another app) or anything else
plays.

## Not in v1

Live TV providers and the system API of the old protocol
([the protocol](protocol.md)) have no Varlink interface: they are for system
apps, which don't run sandboxed (decision 0037).
