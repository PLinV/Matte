# 0067: Apps ask what the box decodes, and whether hardware or software does

**Decision.** `dev.mattetv.player.v1` has a method `Decoders()`. It answers
with the video and audio codecs the system player decodes on this box,
as the settings are now. Each codec comes with its hardware decoders, in
the order the player tries them, and `software`: whether the CPU decodes
what they don't take. A codec that isn't listed doesn't play. The SDK
calls it with `App::decoders`.

**Why.** An app that chooses between streams (a Jellyfin server offering
direct play or transcoding, a service with H.264, HEVC and AV1
renditions) has to know what will play, and what will play well, before
it calls `Play`. It shouldn't have to guess from the board's name. HEVC
in software on a small PC plays, but stutters. With software decoding
off for it (decision 0063), it doesn't play at all.

**What is said.**

- *Codecs*: FFmpeg's names. Video: the codecs Settings lists (H.264, HEVC,
  VP9, AV1, VP8, MPEG-2, MPEG-4, VC-1). Audio: AAC, MP3, MP2, AC-3,
  E-AC-3, DTS, TrueHD, FLAC, ALAC, Opus and Vorbis. Only those FFmpeg's
  build has a decoder for are listed.
- *Hardware* (`api`, `profiles`, `max_width`, `max_height`), the way
  `tav.c` chooses:
  - "V4L2 M2M" first, for the codecs the board's `video-decoders.toml`
    lists, when FFmpeg has the decoder and a V4L2 device takes the codec
    (decision 0053). Its profiles are the codec's 8-bit 4:2:0 ones, the
    only streams it is given. Its size is the smaller of the policy's and
    the device's.
  - Then the device titles open on: VA-API on the shell's render node
    (decision 0044), with the profiles the driver decodes
    (`vaQueryConfigProfiles`, with the VLD entrypoint) and its largest
    picture. Where VA-API doesn't open, FFmpeg's DRM device: "V4L2
    request", for a codec whose FFmpeg decoder uses it and a V4L2
    stateless device takes it (the Raspberry Pis' HEVC, decision 0045).
    Its profiles aren't said (`null`).
- *Software*: FFmpeg's default decoder runs on the CPU, and the CPU may
  decode the codec under Settings > Picture > Advanced > Software video decoding
  and the board's list (decision 0063). Sound is always decoded by the
  CPU.

**How.** The player process links FFmpeg and libva, and the shell
doesn't. The shell serves the call on the app's `player.sock` (so
`min_api` naming `player` is the permission). It asks `matte-player` on
a connection of its own (`PlayerCommand::Decoders`, answered with
`PlayerEvent::Decoders`), which opens no playback. The player probes the
hardware once per render node and keeps the result. The software part
is read from the settings at each call. If the player can't be asked
(it is restarting), the error is `PlayerUnavailable`.

**Not done.**
- Passthrough of sound to a receiver: it depends on what is plugged in,
  and audiod knows it.
- Containers and subtitle formats.
- A size limit on software decoding: the CPU is listed whatever the
  picture's size (as in decision 0063).
- System apps (`matte-app`) have no method of their own. They ask the
  player directly, the same way (`matte_ipc::ask_decoders`).
