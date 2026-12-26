# 0013: HDR video switches the TV to HDR

**Decision.** With HDR set to Auto, HDR video (HDR10 / PQ, HLG) switches
the TV to that signal for as long as it plays, and the picture is sent as
it is: no tone mapping. Menus stay SDR; leaving the video switches back
at once. The TV must declare the transfer in its EDID, and the GPU driver
must offer `HDR_OUTPUT_METADATA`, `Colorspace` and a `max bpc` of at
least 10 on the output; otherwise, or with HDR Off, the video is
tone-mapped into SDR (decision 0012) and Settings says why Auto can't
work.

**The switch** (`KmsDisplay::set_hdr`, legacy property sets, each one a
commit the kernel may turn into a mode set):

- `max bpc` 10, `Colorspace` BT2020_RGB;
- `HDR_OUTPUT_METADATA`: a static metadata type 1 infoframe (CTA-861-G)
  with the EOTF (ST 2084 or HLG) and the content's mastering display
  (ST 2086) and light levels (MaxCLL, MaxFALL), from the container or,
  when it has none and the input is seekable, from the first frame's SEI
  (the player decodes it at open, then rewinds). On a pipe, reading ahead
  would lose packets. Missing values are sent as zeros (unknown);
- new scanout buffers in XRGB2101010.

Going back restores `max bpc`, `Colorspace` Default, no metadata, and
XRGB8888 buffers.

**One switch.** When a video needs both another refresh rate (decision
0004) and HDR, both go to the display in one atomic commit (the mode, `max
bpc`, `Colorspace`, the HDR metadata and the new 10-bit buffers), so the TV
resyncs once. Done one after the other, they were two modesets a second
apart, and the TV went black twice. Without the atomic API, or if the
driver refuses the commit, they are still done one after the other. There
is no waiting for the TV afterwards: HDMI says nothing about when it shows
a picture again, and a fixed pause would only guess.

**The picture.** The shell tells the player the signal with the screen
size (`PlayerCommand::Output { signal }`); the player makes a new frame
ring and sends frames in that transfer as 10-bit BT.2020 RGB (swscale
straight to XRGB2101010, full chroma interpolation for exact values),
subtitles converted into the signal. The UI over the
video (controls, toasts, panels) is SDR: it is converted as it is blended,
BT.709 to BT.2020 with SDR white at HDR reference white (BT.2408: 203
nits in PQ, 75% in HLG), as a TV shows SDR in HDR mode.

**Cost.** On a display plane (decision 0017), nothing: the frame goes up
as decoded. Converted by the CPU instead (subtitles shown, or no plane), a
4K HEVC Main 10 frame decoded by the GPU (i915, Tiger Lake, 8 cores)
takes about 20 ms to reach the ring: 9 ms
mapping the VA surface, 4 ms copying it out with streaming loads (GPU
memory is mapped uncached), 7 ms in swscale. That fits 24 fps with
little room; a slower CPU can't keep up. Frames already late are then
skipped before conversion (counted in the information panel), so the
decode thread keeps reading sound and passthrough never starves.

**Not done.** Dolby Vision (its HDR10 base layer plays, as HDR10) and
HDR10+ dynamic metadata. HLG video on a TV that accepts only HDR10 is
tone-mapped rather than converted to PQ. The whole path is on the CPU;
the plane path (decision 0003) will put frames on a KMS plane instead.

**Since.** [Decision 0044](0044-rendering.md): where the GPU draws the UI,
it also makes the 10-bit HDR frame (video in the signal as it is, the UI
converted by a shader) and the UI plane's buffer above video; the CPU
conversion stays for the software renderer.
