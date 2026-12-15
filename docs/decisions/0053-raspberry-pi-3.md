# 0053: Raspberry Pi 3, its firmware's H.264 decoder and OpenGL ES 2

**Decision.** Matte has a `rpi3` board: the Raspberry Pi 3 Model B, B+ and
A+, 64-bit, on Raspberry Pi's kernel at the same pinned commit as the Pi 4
and 5 (decisions 0042, 0043). H.264 is decoded by the VideoCore firmware's
decoder (`bcm2835-codec`) through FFmpeg's stateful V4L2 M2M decoder, its
frames on a vc4 plane as they are. The UI is drawn by the GPU (vc4,
OpenGL ES 2), and the shell's GPU composition runs on OpenGL ES 2 too.

## Why the Pi 3 needs both

The Pi 3's four Cortex-A53 cores at 1.2 to 1.4 GHz can't decode 1080p
H.264 in time, and copying and scaling every frame on the CPU would take
what they have left. The Pi 4 and 5 can (decision 0045 leaves the Pi 4's
H.264 decoder unused for that reason); the Pi 3 can't, so here the
firmware's decoder is what makes video play at all:

| Codec | Where | Limits |
| --- | --- | --- |
| H.264 | `bcm2835-codec`, in the VideoCore firmware through VCHIQ/MMAL: stateful V4L2 M2M | 1080p, High profile, 8-bit 4:2:0 |
| MPEG-2, VC-1 | the same, with a licence key for that board | no longer sold: left to the CPU (SD) |
| HEVC, VP9, AV1 | none | the CPU: 720p at most in practice (HEVC not by default: decision 0063) |

The SoC's 3D GPU is the VideoCore IV: Mesa's `vc4`, OpenGL ES 2.0 only.
It is also the display controller, so one device (`vc4`) drives HDMI and
draws, and its render node is the card's own (decision 0044's "one GPU"
needs nothing new).

## What was chosen

- **A V4L2 M2M decoder, chosen by codec.** `policy/video-decoders.toml`
  lists the codecs a stateful V4L2 memory-to-memory decoder decodes first,
  and the largest picture it takes: none in the default policy, H.264 up
  to 1920x1088 in the Pi 3's (`board/rpi3/rootfs-overlay`). The player
  (`tav.c`, `open_m2m`) opens FFmpeg's `h264_v4l2m2m` for a listed codec
  whose stream fits (coded size, 8-bit 4:2:0) before trying the GPU's
  decoders; if the decoder doesn't open (no device takes the codec), the
  title is opened as if it weren't listed. Not automatic: the Pi 4 has the
  same decoder and keeps H.264 on its CPU (1080p only, and the CPU keeps
  up), and a policy line is how a board says what it wants.
- **Its frames go where the other decoders' do.** Raspberry Pi's FFmpeg
  (already carried for the Pi 4 and 5, decision 0045) gives the V4L2 M2M
  decoder DRM-PRIME output; we ask it for linear NV12 (its
  `pixel_format`), which vc4's planes scan out and the shader imports.
  A fourth `hw_backend`, `m2m_backend`, describes it ("V4L2 M2M
  (h264_v4l2m2m)" in the information panel) and exports its buffers with
  the DRM-PRIME code the request API's frames use. No device of ours:
  FFmpeg opens the V4L2 device and its own DRM context.
- **VCHIQ's bus registered before its drivers** (a kernel patch,
  `external/patches/rpi/linux/0001-*`). Built in, as every Matte kernel
  driver is, `bcm2835-codec` (in `drivers/staging/`, linked first)
  registered at the same initcall level as the VCHIQ core that creates
  its bus (in `drivers/platform/raspberrypi/`), before it: "unable to
  register with bus_type 'vchiq-bus'", no `/dev/video10`, and every title
  on the CPU (found on a Pi 3). VCHIQ now registers at `subsys_initcall`.
  Raspberry Pi's own configuration builds these as modules, which load in
  order. The Pi 4 has the same drivers built in and gets the same patch.
- **GPU composition on OpenGL ES 2** (`matte_gl::compose`). It needed
  ES 3, so on vc4 video the planes refused, and the UI plane over video,
  went through the CPU (read back). The same shaders now also run as
  GLSL ES 1.00, made from the ES 3 source (`glsl_100`): `texture2D`,
  `varying`, `gl_FragColor`, high precision where the GPU has it; the
  quad's corners come from a buffer on an attribute of their own (ES 2
  has no `gl_VertexID`), the last one, which FemtoVG doesn't use. ES 2
  draws 8-bit pictures only: BGRX, NV12 surfaces, subtitles, the final
  pass of the UI plane. P010, XV30 and the HDR final pass are refused
  (`Compositor::ten_bit`), and the shell doesn't offer to tone-map HDR
  for the player (`gpu_tone_map`): the CPU does that, as before. The Pi 3
  has no HDR output anyway.
- **An MBR disk.** The Pi 3's boot ROM reads no GPT. An MBR has no
  partition labels, so the kernel finds root by `PARTUUID`: a fixed disk
  signature (`genimage.cfg`) and the partition's number, in the board's
  own command line (and its development variant's). The data partition is
  found by its filesystem label, as on every board.
- **The firmware on the boot partition.** No EEPROM: `bootcode.bin`,
  then `start.elf` and `fixup.dat`. `gpu_mem=128` for the decoder's own
  working memory in the VideoCore; its pictures are in the kernel's
  contiguous memory (256 MB, the `vc4-kms-v3d` overlay's default).

## Not done, and what to check on a Pi 3

Nothing here ran on a Pi 3: the kernel's configuration was made from the
pinned tree, the shaders were compiled as GLSL ES 1.00 (glslang, and
Mesa's compiler), and the player falls back to the CPU without a V4L2
device (`src/lib/av` tests). On a Pi 3:

- that `h264_v4l2m2m` finds `bcm2835-codec` and its frames go on a plane
  (Settings > the information panel: "V4L2 M2M (h264_v4l2m2m)", the plane
  in use), at 1080p24 to 1080p60;
- that the capture queue (the decoder's 20 buffers, plus 10 for the
  display) fits in the contiguous memory with the display's; if not,
  fewer, or `cma-320` on the overlay;
- that a stream the decoder takes at open but can't decode (level 5.1,
  say) fails visibly rather than silently; the coded-size limit should
  keep those out;
- the UI on vc4: FemtoVG's frame rate at 1080p, the final pass over
  video, apps' buffers shown as textures;
- the USB Ethernet (LAN9514 on the B, LAN7515 on the B+) and Wi-Fi of
  both chips (BCM43438 on the B, CYW43455 on the B+ and A+).

Later: MPEG-2 and VC-1 for boards that have the key (a policy line, once
someone can test it); deinterlacing (the firmware's ISP can, through
FFmpeg's `deinterlace_v4l2m2m`), for broadcast H.264 in 1080i.
