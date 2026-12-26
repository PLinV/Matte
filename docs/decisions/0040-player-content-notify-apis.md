# 0040: Player, Home content and notifications for sandboxed apps

**Decision.** Three more interfaces, served by the shell like `ui` and
`lifecycle` (decision 0039), each on its own socket in the container,
given only to an app whose manifest's `min_api` names it:

- `dev.mattetv.player.v1`: `Play` an http(s) URL with the system player,
  `Events` for progress and the end;
- `dev.mattetv.content.v1`: `Publish` and `Unpublish` rows on Home;
- `dev.mattetv.notify.v1`: `Notify`, a toast.

They are what Jellyfin needs to leave the old app system (the phase 0
inventory), and they carry the same requests as the old protocol's `Play`,
`Publish`, `Unpublish` and `Notify`: the bridge (`apps/sandbox_apis.rs`)
checks a call and hands the shell the same request, so the player, Home
and the toasts don't know which kind of app asked.

**The system player, not the app's.** Asked before phase 5: the shell
plays a URL for the app rather than the app decoding video. Decoding in
the sandbox would need the GPU and DRM devices in it (no `/dev/dri` today,
decision 0037), duplicate the player's HDR, refresh-rate switching and
audio passthrough, and give every app a large attack surface for
untrusted media. The cost is that an app plays only what FFmpeg in the
player opens from a URL.

**Only http and https.** The player runs on the host: a `file://` or
`dvd://` URL from an app would have it read the box's files or drives for
the app. Headers are limited to ones that don't change what is fetched
(no `Host`, `Range`, ...): they carry tokens, and are never logged or
shown, as decision 0026's.

**Pictures are copied when the call comes.** The old protocol names
pictures by path, and the shell (root) reads them whenever it needs them.
For a sandboxed app that would let it point the shell at any file, or swap
a picture for a symlink after the call. So a picture is a path inside the
container under `/data` or `/cache`; the shell opens it beneath the app's
own folder with `openat2` (`RESOLVE_BENEATH`, no symlinks, no magic links,
no other filesystem), takes a regular file of 4 MiB at most, and keeps a
copy named by its SHA-256 in `<data>/app-pictures/<id>/`. The request
names the copy. A call names at most 64 files for the player (a poster
and trickplay sheets) and 120 for a row.

**Bounds.** Rows: 8 per app, 40 items each (the old protocol's, checked
again by the shell). Toasts: 200 characters, 6 a minute (`TooOften`).
`Play` while the app isn't on screen is ignored, as before.

**Why not in v1's first four.** Nothing sandboxed needed them until
Jellyfin's move; the plan's API list (section 4) ends with "more system
APIs as apps need them".

**Not here.** Live TV providers (decision 0034) and the old protocol's
system API stay with system apps.

**App-fed video.** A foreground app that demuxes its own media
can give the player read ends of IVF and ADTS pipes with `OpenStream`.
The shell owns playback and stops it when the app leaves the foreground.
If the video decoder gives up, the player stops both tracks and reports
an error. A clean end of one pipe still lets the other play out.
The app can use `StreamBounds` to position its own stream under the UI.
Coordinates are ten-thousandths of the stage so UI resolution can change
independently of video resolution. The shell checks that the rectangle
fits the stage and applies it to the video layer. The default is full screen.
The rectangle is a frame, not a shape to take: the video is as large as
fits in it, in its own shape (its sample aspect included), centred.
IVF doesn't say a video's frame rate, so `OpenStream` takes it as an option
(`frame_rate`), and the display then follows it (decision 0004), never to
HDR: the app's UI is drawn over it. A system older than the option refuses
the call; the SDK's `open_stream_at` opens the stream without it there.
Only streams that request bounds receive the optional `dropped_frames`
count on progress events. This keeps the event format unchanged for older
clients that reject unknown fields.

While a foreground app plays video, each advance in playback position
resets the screen saver timer. Paused or stalled video and audio-only
streams let the timer run; sound that plays only holds off the sleep
that follows (decision 0069). The separate sleep timer still applies.
