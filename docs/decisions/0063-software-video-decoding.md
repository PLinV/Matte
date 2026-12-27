# 0063: Software video decoding, off for what the CPU can't keep up with

**Decision.** Settings > Picture > Advanced > Software video decoding says whether the
CPU decodes video that no hardware decoder takes (issue #126):

- *Allowed*: always, as before.
- *Partially allowed*, the default: not for the codecs the board's CPU
  can't decode in time.
- *Disallowed*: never: only what a hardware decoder takes plays.

A video the CPU must not decode isn't played. The player stops, and the
viewer reads why and where to change it: "HEVC video can't be decoded in
hardware here, and software decoding is off for it (Settings > Picture > Advanced)."

**Why.** Without a hardware decoder, a 4K HEVC film on a Raspberry Pi 3 or
a small PC plays at a few frames a second, the sound ahead of the picture.
That looks broken; a message that says why, and what to do, doesn't.

**Which codecs.** The board says, in `video-decoders.toml` (`no_software`,
FFmpeg's names), as it says which V4L2 M2M decoder it has (decision 0053):
a board's CPU is known when its image is built. HEVC on every board for
now: the Pi 3 has no HEVC decoder and its CPU manages 720p at most; the
Pi 4 and 5 decode HEVC in hardware, but not all of it (4:2:2, 12-bit,
beyond 4K), and their CPUs don't do better. H.264 isn't listed: the Pi 5
has no H.264 decoder, and its CPU keeps up at 1080p (as the Pi 4's does).
The Pis have their own copy of the file (`board/rpi*/rootfs-overlay`), and
its list is the list.

**The PCs.** Their GPU and CPU are anyone's: the AMD, Intel and NVIDIA
images run on any of them. Their file (`policy/video-decoders.toml`, which
the QEMU board and desktop runs read too) says `viewer_sets_no_software`:
under Partially allowed, Picture > Advanced > Software video decoding lists the codecs (H.264, HEVC,
VP9, AV1, VP8, MPEG-2, MPEG-4, VC-1) with a switch each, on where the
processor may decode it. The board's list is where it starts; the
viewer's, once changed, is saved (`no_software_codecs`) and used instead.

**How.** The player reads the setting and the policy when a title opens,
as it reads the subtitles' look (decision 0050): a change shows from the
next title. A title opened with hardware decoding (`matte-av`'s
`OpenOptions::software_video`) whose video the CPU must not decode fails:

- *at open*, when no hardware decoder opens, when FFmpeg has none for the
  codec on the device that opened, or when HDR video's first frame,
  decoded at open for its metadata, came out of the CPU;
- *at its first frame* otherwise: a GPU that opens but can't take this
  stream (a profile it lacks) leaves it to FFmpeg's software decoder
  (`get_format`), which is stopped there, before it decodes more.

**AV1.** FFmpeg's default decoder for it, dav1d, is software only; the one
that uses the GPU is FFmpeg's own (`av1`), which can't go on without it.
The GPU's opens first, whatever the setting, as for the other codecs. If
the GPU turns the video down (it decodes no AV1, or not this profile or
size), dav1d takes over from that same packet, unless the CPU must not
decode AV1. dav1d alone was the choice at first: on a laptop's Core
i7-1365U a 4K 60 fps HDR video from YouTube then showed 25 to 43 frames a
second, though its GPU decodes such a stream at over 200.

A V4L2 M2M decoder (the Pi 3's H.264) is hardware whatever memory its
frames are in. Music, cover art and what isn't opened with hardware
decoding are never refused. The error carries words for the viewer
(`PlayerEvent::Error`'s `plain`): something they can act on, shown
whatever Show error details says (decision 0062); the technical reason
("software video decoding is off for hevc") goes to the log, and to the
app that asked.

**Not done.** Telling, before it plays, whether a title would be refused
(the Files app could say so; apps can ask which codecs decode how,
decision 0067, but not about one title); a size limit (720p HEVC is fine on a Pi 3,
4K isn't): the codec is all that is looked at.
