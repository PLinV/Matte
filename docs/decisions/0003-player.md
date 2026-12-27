# 0003: One player, built from libraries

**Decision.** The OS has one media player: the `matte-player` service, with
the shell's single player screen (two layers since decision 0027: the Video
Playback API, `matte-playback`, and the Video Player API on top). Everything that plays goes through it:
the Files app's videos and music today, and any app later. Decoding is FFmpeg (libavformat, libavcodec, VA-API on the GPU when
it can, dav1d for AV1 when it can't); sound is alsa-lib. The clock, A/V sync, frame
pacing, letterboxing decisions and track choice are our own code. libmpv
was rejected: its sync and presentation logic would be mpv's, which is
exactly the part we want to own.

## How it fits together

- **`matte-av`** (`src/lib/av`): a small C layer (`csrc/tav.c`) over FFmpeg
  and alsa-lib, so Rust sees plain functions and buffers, never FFmpeg's
  struct layouts (the image has FFmpeg 9.0, desktops as new or newer). Mechanics
  only: demux, decode, scale to the screen with black bars, convert audio
  to interleaved S16 in ALSA's channel order, seek, ALSA writes.
- **The playback** (`src/lib/playback`, run by `src/bin/player`): a decode thread fills the video frame
  ring and an audio queue (2 s ahead at most); the audio thread writes to
  the active output's ALSA device (from audiod) and is the master clock:
  the media time heard now is what was written minus what the device still
  holds, shifted by the device's lip-sync delay. Without sound (no stream,
  no output) the clock is the system's. Times are from the file's start
  (an MPEG-TS clock starts anywhere: its start time is taken off every
  timestamp and put back on seeks).
- **Play, pause, seek.** A title opens paused with the ring and the audio
  queue filling; Play starts from what is decoded already, no seek: the
  audio thread starts the clock from the first sound it writes. When that
  sound is later than the picture, or there is none from here on (a track
  that starts late or ends early, a seek to where it has none), the system
  clock runs until the sound is due: one thread reads both, so with the ring
  full, waiting for sound would never end. A pause
  stops the clock and takes back from the device the sound it hadn't
  played yet (all that was written lately is kept a moment for that);
  resume writes it first, so sound and picture carry on together without
  decoding anything twice. A seek decodes from the keyframe before the
  target, skipping the frames nothing refers to (`skip_frame`) until a
  packet near the target; from there every frame is decoded whole. The
  in-loop filter is never skipped: reference frames decoded without it
  would carry their errors into the frame shown.
- **Damaged files.** A packet or frame a decoder refuses is skipped and
  counted (logged at most once a second, and in `tav_info`); the decoder
  conceals it. A title is given up on ("Can't play this") only when the
  file can't be read further or a decoder fails 100 times in a row.
- **The audio queue** holds chunks of at least 20 ms: decoders that give
  tiny frames (TrueHD: 40 samples) would otherwise cost the audio thread
  a write, a delay query and a clock update 1200 times a second. Pieces
  are joined only where their times follow on; a chunk is stamped with
  its first piece's time, so the clock is the same as before.
- **Titles on a server** (`http`, `https`) are read by the player itself
  (`matte-http`) and handed to FFmpeg, which has no network of its own
  (decision 0024).
- **The frame ring** (`matte_media::video`): a memory-mapped file of frames
  at the screen's size (BGRX), each with its presentation time, plus the
  clock. The player writes frames, the shell shows them; slots change
  hands with atomics, a seek bumps a generation so old frames are never
  shown.
- **The shell** owns the display (decision 0002), so it presents: at each
  refresh it takes the frame due by the clock half a refresh ahead, drops
  late ones, and draws the UI over it. While video plays, Slint renders
  the UI into a transparent overlay (still only what changed), blended
  only on rows where the UI paints something (`platform/video.rs`).
  Nothing is composed when neither the frame nor the UI changed.
- **Tracks**: every audio and subtitle track of the file (subtitle files
  next to it are not read). The player's Audio and Subtitles
  buttons (decision 0026; a remote's Subtitle key opens Subtitles) list
  them. A switch is a
  seek to the current position, so the new sound starts where the picture
  is. Audio starts on FFmpeg's choice (the file's default); subtitles start
  off, except a forced track (flagged so, or named so: discs often only say
  "forcés" in the title) in the sound's language.
- **Subtitles are drawn into the frames** by the player, at the frame's
  time, so they are exactly in sync and cost the shell nothing. Text
  (SRT, ASS, WebVTT) is laid out by libass in the UI's font (Inter,
  installed in /usr/share/matte/fonts), with the fonts the file carries;
  it may use the black bars below a wide film. Pictures (PGS, DVD, DVB)
  are scaled from the disc's frame onto the picture.

## Limits of this version

- Frames decoded on the GPU go on a display plane as they are, the UI on
  a plane above (decision 0017), HDR10 for an SDR TV tone-mapped by the
  GPU first. The rest (software decoding, HLG or a tone mapping curve
  other than Natural for an SDR TV) is copied and converted by the CPU:
  fine at 1080p, heavy at 2160p.
- Subtitles have only Inter: Korean, Japanese and Chinese text subtitles
  need a font in the file (the UI falls back to Noto Sans CJK).
- HDR video switches the TV to HDR (decision 0013), or is tone-mapped to
  SDR, on the GPU where it can, else the CPU (decision 0012).
- Sound is decoded to PCM (2, 6 or 8 channels as the output and its
  settings allow), or passed through to a receiver that decodes it
  (decision 0014).
- Subtitle files next to the video (`.srt`, `.ass`, `.vtt`, `.sup`,
  `.idx/.sub`) aren't read (the feature was removed in decision 0027);
  subtitles inside the file are. No language preference yet (each title
  starts on its own defaults).
- The output keeps its channel count if the active device changes during
  playback; a device that can't take it plays nothing until the next title.
