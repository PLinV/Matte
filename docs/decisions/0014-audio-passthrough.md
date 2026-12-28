# 0014: Audio passthrough (IEC 61937) over HDMI

**Decision.** A sound track in a format the output decodes, and that is
on for it (Settings > Sound > the device: Surround sound Auto and the
format's switch, decision 0010), is sent to it untouched: Dolby Digital,
Dolby Digital Plus (Atmos included), Dolby TrueHD (Atmos included), DTS
(the core) and DTS-HD (MA or HRA, whole). The receiver or TV decodes it.
Everything else is decoded to PCM as before.

**How.** The player (`tav.c`) feeds the track's packets to FFmpeg's
`spdif` muxer instead of the decoder; its IEC 61937 bursts are 16-bit
frames that go through the same sound queue, clock and lip-sync delay as
PCM:

| Format | Burst rate | Channels |
| --- | --- | --- |
| Dolby Digital, DTS core | content rate (48 kHz) | 2 |
| Dolby Digital Plus | 4 × content rate (192 kHz) | 2 |
| TrueHD (MAT), DTS-HD (`dtshd_rate` 768 kHz) | 192 kHz (176.4 for 44.1 kHz content) | 8, high bit rate |

On HD-Audio the device is opened as `hw:` (bit exact, no plug conversion), S16_LE,
with its channel status ("IEC958 Playback Default", the index N of its
"HDMI N" PCM) set to non-audio, consumer, at the burst rate (768 kHz for
high bit rate) while it is open, and put back on close. That is what
alsa-lib's `hdmi:` PCM does, done directly so the device's own `hw:` name
from audiod is enough.

A Raspberry Pi's HDMI (vc4) takes IEC958 subframes only, and its channel
status control belongs to the PCM, not the mixer. There the card's `hdmi:`
PCM is opened, with the same non-audio status and burst rate: alsa-lib packs
the 16-bit words, still without resampling or a volume. With eight channels
and non-audio set, vc4 sends high bit rate packets.

**Timing.** A burst is stamped with the time of the first packet in it:
TrueHD's muxer holds 24 packets (20 ms) per burst. The muxer gets its own
increasing packet count as timestamps (Matroska's millisecond times repeat
for TrueHD's 0.83 ms units, and the muxer would drop those packets). The
muxer's output is flushed after each packet, so the queue only ever holds
whole bursts, and a seek never cuts one: bursts ending before the target
are dropped, the one across it plays whole. A pause takes back whole
bursts too (a few ms may be heard twice).

**Following the output.** audiod's report of the active output (every
2 s) decides: another device (headphones plugged in, the TV picked in
Quick settings) or other settings for it (a format switched off,
Surround sound changed, PCM settings) make the player choose passthrough
or PCM again and pick up from where it is, as an audio track change does.

If opening the bitstream fails, the player retries after half a second
to allow for an HDMI mode change. If that fails too, it decodes the
selected track to PCM and discards any queued bursts. A movie resumes at
the current position. Live TV continues with the next packets. The next
track or output change uses the device’s advertised formats again.

**Not done.** UI sounds are never mixed into a bitstream (there are none
yet; `ui_sounds_during_passthrough` in audio-formats.toml). MPEG-H, AAC
and DTS:X Pro passthrough aren't offered. An output that takes bitstreams
keeps its volume on the receiver; one that gets PCM only has ours
(decision 0015).
