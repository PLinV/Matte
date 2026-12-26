# Video player

This is the Video Player API: what an app calls. Underneath it the Video
Playback API (`matte-playback`, no UI, [decision 0027](../../decisions/0027-playback-and-player-apis.md))
does the decoding, sound and display decisions; the player adds the screen.

Apps play with the system's player: the same screen, controls, audio and
subtitle tracks, Info panel, refresh rate and HDR switching as everywhere
on Matte ([decisions 0003, 0004, 0013, 0026](../../decisions/)). The app says
what to play, and optionally what it is (About), its chapters and its
trickplay pictures; the player takes the screen until the viewer stops.

```rust
app.play(PlayRequest {
    url: "file:///run/media/sda1/Holidays.mkv".into(),  // anything FFmpeg reads, or a disc's title
    title: "Holidays".into(),
    subtitle: "MOVIES · 2024".into(),
    start_ms: 0,        // where the viewer stopped last time
    headers: vec![],    // sent to a server with every request (below)
    ..Default::default()  // no About, no chapters, no trickplay
});
```

A title of a DVD or Blu-ray mounted at a path plays from
`dvd:///run/media/sr0?title=1` (the title number) or
`bluray:///run/media/sr0?title=800` (the playlist number): its tracks'
languages and its length come from the disc ([decision 0033](../../decisions/0033-discs.md)).
`matte_disc::Location` makes and reads these URIs.

## About and chapters

The player's buttons are About, Subtitles, Audio, Chapters and Info.
Subtitles, Audio and Info come from the file itself. About and Chapters
come from the app: leave them out and their buttons aren't there (and the
progress bar is one piece).

```rust
app.play(PlayRequest {
    url, title: "Big Buck Bunny".into(),
    about: Some(PlayAbout {
        year: Some(2008),
        runtime_min: Some(10),
        score: Some(6.8),                       // out of 10: "★ 6.8"
        rating: None,                           // age rating: "12", "PG-13"
        genres: vec!["Animation".into(), "Short".into()],
        overview: "A giant rabbit…".into(),
        credits: vec![("Director".into(), "Sacha Goedegebure".into())],
        poster: Some(path),                     // 2:3, a file in the app's data folder
        title: String::new(),                   // an episode's own name, under its show's
    }),
    chapters: vec![
        Chapter { title: "Intro".into(), start_ms: 0 },
        Chapter { title: String::new(), start_ms: 15_000 },  // shown "Chapter 2"
    ],
    ..Default::default()
});
```

Every About field is optional: what's missing isn't shown. The poster is
read by the shell like Home's pictures (PNG, JPEG or WebP, an absolute
path). Picking a chapter seeks there; the one playing is checked.

## Trickplay

While the viewer moves the playhead (Left and Right on the progress bar;
the seek follows when they stop, [decision 0030](../../decisions/0030-seeking-and-trickplay.md)),
the player can show what the title looks like there. Give it pictures of
the title over time; leave them out and only the time is shown.

```rust
app.play(PlayRequest {
    url, title,
    trickplay: vec![
        // One file a picture…
        TrickplayImage { start_ms: 0, path: "/…/trick/0.jpg".into(), crop: None },
        // …or a sheet of tiles: the same file, each tile's [x, y, width, height].
        TrickplayImage { start_ms: 10_000, path: "/…/trick/sheet0.jpg".into(), crop: Some([320, 0, 320, 180]) },
    ],
    ..Default::default()
});
```

A picture shows from its `start_ms` until the next one's. Paths are
absolute and read by the shell like the poster (PNG, JPEG or WebP), when
the playhead gets there: the files can still be downloading when `play` is
called. Shown in a 384 × 216 box, their shape kept.

Only the app on screen can play. While the player is up the app gets
`Visible(false)`; Stop, or Back once the player's controls are hidden, ends
playback and the app is on screen
again, with:

```rust
Event::PlaybackEnded(PlaybackResult {
    url,            // what was played
    position_ms,    // where it stopped
    duration_ms,    // the title's length; 0 for a stream
    finished,       // played to the end
    error,          // it couldn't play: why (the viewer was told already)
})
```

Home during playback stops it too: the app gets `PlaybackEnded`, then
`Stop` (Home stops every app).

While it plays, the app that asked also hears where it is, for a server
that keeps the viewer's place itself:

```rust
Event::PlaybackProgress(PlaybackProgress {
    url,            // what plays
    position_ms,
    duration_ms,    // 0 for a stream
    paused,         // just opened, or paused
})
```

It comes when the title has opened (the first, at `start_ms`), whenever
it starts or pauses, and every 10 s while it plays.

## From a server

`http://` and `https://` URLs are read by the player itself (FFmpeg has no
network of its own): by byte range, read ahead, reconnecting after a stall
([decision 0024](../../decisions/0024-jellyfin.md)). Credentials go in
`headers`, sent with every request for the title, never in the URL: the
URL is logged and shown on the player's information panel, the headers
never are.

```rust
headers: vec![("Authorization".into(), format!("MediaBrowser Token=\"{token}\""))],
```

Jellyfin ([DimMarr/matte-jellyfin](https://github.com/DimMarr/matte-jellyfin),
installed from the App Store) plays this way, and tells its server where
the viewer is from `PlaybackProgress` and `PlaybackEnded`. It fetches the
title's genres, people, chapters and poster first, for About and Chapters
(its `src/playing.rs`).

## Sound and subtitles of their own; parts to skip

Adaptive streaming keeps the video and each language's sound apart, and
captions in files of their own. Give the video as `url` and the rest as
sources: the player reads each with `headers`, offers the sound tracks
and subtitles in Audio and Subtitles, and keeps them in sync
([decision 0052](../../decisions/0052-separate-sources-and-skips.md)).

```rust
app.play(PlayRequest {
    url: video_only_url,
    title,
    audio: vec![
        PlayAudio { url: english, language: Some("en".into()), name: "English, original".into(), default: true },
        PlayAudio { url: french, language: Some("fr".into()), name: "French, dubbed".into(), default: false },
    ],
    subtitles: vec![PlaySubtitle { url: captions_vtt, language: Some("en".into()), ..Default::default() }],
    skip: vec![SkipRange { start_ms: 61_000, end_ms: 95_500, label: "Sponsor skipped".into() }],
    ..Default::default()
});
```

`skip` lists parts the player passes over by itself: when playback reaches
one it goes on from its end and shows the label. A seek into one plays it,
so the viewer can always go back and watch. Sandboxed apps give the same in
`dev.mattetv.player.v1`'s `Play` (`audio`, `subtitles`, `skip`); a system
older than them answers `InvalidParameter`, and the app plays what it can
without them.

## Starting with a track

A server often knows which sound and subtitles the viewer wants. `audio_stream`
and `subtitle_stream` pick them, so the title starts with them
([decision 0062](../../decisions/0062-starting-tracks.md)):

```rust
app.play(PlayRequest {
    url,
    title,
    // Streams are numbered as they are in the container (Jellyfin's `MediaStream.Index`).
    audio_stream: Some(2),
    subtitle_stream: SubtitleChoice::Stream(4), // or Off, External(i), Auto
    ..Default::default()
});
```

Sandboxed apps give the same in `dev.mattetv.player.v1`'s `Play`:
`audio_stream`, `subtitle_stream` (-1: no subtitles) and `subtitle_external`
(a place in `subtitles`); a system older than them answers `InvalidParameter`,
and the app calls again without them.

`Auto` (the default) and None leave it to the player. A number that is not
an audio (or subtitle) stream of the file is ignored, not an error, and
`audio_stream` is ignored when `audio` is given. `External(i)` is the `i`th of
`subtitles`.

## App-fed video

With `OpenStream`, the app feeds IVF video and ADTS audio through separate
pipes. A clean end of either pipe lets the other play out. If video decoding
fails after repeated errors, playback stops for both tracks. Handle the
error in `PlaybackEnded` before opening another stream.

## What the box decodes

Before choosing a stream (direct play or a transcode, H.264 or HEVC), an
app can ask what plays here and how
([decision 0067](../../decisions/0067-what-the-box-decodes.md)):

```rust
let d = app.decoders()?;  // dev.mattetv.player.v1.Decoders
let hevc = d.video.iter().find(|c| c.codec == "hevc");
// None: HEVC doesn't play here (no hardware decoder, software decoding off for it).
// hardware non-empty: decoded by the GPU or the SoC, for the profiles listed
//   ("main10" for 10-bit HDR) up to max_width x max_height.
// software: the CPU decodes what the hardware doesn't (it may not keep up with 4K).
```

The answer follows the viewer's settings (Settings > Picture > Advanced > Software
video decoding), so ask again before each choice rather than once. Sound
is always decoded in software. Whether it passes through to a receiver
isn't said.

## Resuming

Keep `position_ms` per title in the app's local storage ([storing data](storage.md)) and give it back as
`start_ms`: the player seeks there before it starts. Files does this
(`src/apps/files/src/progress.rs`): under 30 s nothing is kept, near the
end the title counts as watched, and what is kept is also its Continue
watching row on Home ([content](content.md)).
