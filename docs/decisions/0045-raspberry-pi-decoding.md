# 0045: HEVC decoded by the Raspberry Pis' decoder, with Raspberry Pi's FFmpeg patches

**Decision.** On the `rpi4` and `rpi5` boards, FFmpeg carries Raspberry
Pi's patches (`external/patches/rpi/ffmpeg/`), and the player decodes HEVC
with the SoC's decoder (`rpi-hevc-dec`) through them. Its frames go on a
vc4 display plane as they are; the CPU converts them only when no plane
takes them. The x86 boards keep FFmpeg as Buildroot builds it.

## Why these patches

Both Pis decode HEVC (up to 4Kp60, 10-bit HDR10) in a stateless decoder,
driven through the V4L2 request API: the player parses the stream and
hands the decoder each picture's parameters. Upstream FFmpeg doesn't have
the request API, not even 9.0.3, the version Buildroot builds. Raspberry
Pi's FFmpeg fork does; it is what Raspberry Pi OS ships, and what Kodi
and LibreELEC run on the Pis. It keeps a branch for each FFmpeg release:
`test/9.0.3/main` is 9.0.3 exactly. The patch is that branch's difference
from the `n9.0.3` tag (without its `pi-util/` scripts), and applies after
Buildroot's own patches with no fuzz.

What else was weighed:

- **The generic request API series** proposed for upstream FFmpeg (made
  for other boards): smaller, but it doesn't know the Pi decoder's output
  layout, so the Pi's part would be ours to write.
- **Our own V4L2 request code in `tav.c`**, FFmpeg only demuxing: no patch
  to carry, but every picture's SPS, PPS, slice and reference parameters
  filled in by us. Too much subtle code for one SoC family.
- **GStreamer's `v4l2codecs`**: a second media stack in the player.
- **H.264 through upstream FFmpeg's `h264_v4l2m2m`** (the Pi 4's
  firmware decoder): no patches, but the Pi 4 only, 1080p only, and the
  CPU already decodes 1080p H.264. Not done: H.264 stays on the CPU on
  both Pis.

The cost: the patch is redone whenever Buildroot moves FFmpeg to a release
Raspberry Pi hasn't made a branch for yet (the command is in its header).
The Pis' FFmpeg then differs from the PCs' by these patches only.

## How it works

- **Build** (`external/configs/aarch64.fragment`, which only the Pis use):
  `BR2_GLOBAL_PATCH_DIR` adds the patch; FFmpeg is configured with
  `--enable-v4l2-request --enable-sand --enable-libdrm --enable-libudev`.
  The fork finds the decoder's media device with libudev's API:
  `libudev-zero` gives it by reading sysfs, with no udev daemon (decision
  0006). Buildroot's `ffmpeg.mk` doesn't list libudev, so
  `external/external.mk` makes FFmpeg's configure wait for it.
- **Player** (`src/lib/av/csrc/tav.c`): VA-API first, else a DRM hardware
  device on the shell's render node (decision 0044). FFmpeg's HEVC decoder
  then offers DRM-PRIME frames: DMA-BUFs, NV12 (8-bit) or P030 (10-bit) in
  Broadcom's SAND128 layout, as the modifier says. Without the decoder (a
  PC, a stream it can't take) FFmpeg falls back to software by itself,
  unless the CPU must not decode it (decision 0063).
  The frames' buffers are dup'ed once each into the plane ring's surface
  table, as VA-API's exported surfaces are (decision 0017).
- **Display** (`src/lib/display/src/kms/planes.rs`): video framebuffers
  are made by their fourcc as it is (`drm-fourcc` doesn't name P030);
  vc4's planes scan SAND out directly. The atomic test decides, as for
  every frame.
- **Elsewhere** (no plane takes them, or HDR for an SDR screen): the
  shell's shader draws them (decision 0044). Each plane is imported by
  itself, luma as R16 (R8) and chroma as GR1616 (GR88) with the frame's
  SAND modifier: Mesa's v3d takes these as external textures only
  (`samplerExternalOES`), and untiles them on the GPU before they are
  sampled, P030's 10 bits to the top of 16 as in P010. Nothing is
  copied by the CPU. Where the shell draws without the GPU, or can't
  import them, it asks the player for pixels: FFmpeg converts SAND to
  planar YUV as it copies a frame out (too slow for 4K HDR at 24 fps on
  a Pi 5).

## Not done, and what to check on a Pi

Nothing here ran on a Pi: the patch was built and its configure checked on
a PC (the HEVC request hwaccel is on; with no decoder it falls back to
software), and the player's code builds with and without VA-API. On a Pi:

- that the decoder is found and frames go on a plane (Settings > the
  information panel: "V4L2 request API (hevc)", the plane in use), at 1080p
  and 4K, 8 and 10-bit;
- that the CMA pool (`vc4-kms-v3d` overlay's default) holds a 4K 10-bit
  stream's buffers; if not, `cma-512` on the overlay;
- HDR10 to an HDR TV (P030 on the plane) and to an SDR TV (P030
  sampled by the shell's shader: every frame of 4K at 24 fps is shown on
  a Pi 5; the Pi 4's older V3D is still to be tried).

Later: H.264 on the Pi 4 if the CPU turns out short.

## Software-decoded codecs on Raspberry Pi 5

The Pi 5 has no hardware decoder for VP9, AV1 or H.264: those decode on its
four Cortex-A76 cores. Going through CPU YCbCr-to-RGB conversion (`swscale`)
and GPU composition (`v3d`) left 1080p60 VP9 dropping ~15% of frames and
1440p60 unusable. Exporting software-decoded YCbCr frames as linear `YU12`
(8-bit) and `S010` (10-bit) dumb buffers onto `vc4`'s display plane
([decision 0017](0017-video-planes.md)) moves scaling and YCbCr conversion
to the HVS with zero CMA allocation:

- **1080p60 and 1440p60 VP9 (8-bit SDR)**: sustained with 0 dropped frames
  (pure CPU decode ~206 fps at 1080p60, ~90 fps at 1440p60).
- **4K30 and 4K60 VP9**: CPU-decode-limited (real YouTube 4K30 averages
  ~30 fps with 1 s dips to ~25 fps before plane copy; 4K60 caps at ~38 fps).
- **AV1 (`dav1d`) and 10-bit VP9 HDR**: more than 2× slower than 8-bit VP9
  on the CPU (1440p60 AV1 ~38–43 fps, 1440p60 10-bit VP9 ~53.5 fps).

Apps that query `dev.mattetv.player.v1.Decoders` ([decision 0067](0067-what-the-box-decodes.md))
see `vp9` and `av1` as software-only on the Pi 5 and can cap default
selection to 1440p60 8-bit SDR VP9 while leaving hardware-accelerated PCs
at 4K60 HDR/AV1.
