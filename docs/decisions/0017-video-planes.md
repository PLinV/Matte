# 0017: Video decoded on the GPU goes on a display plane

**Decision.** A frame the GPU decoded (VA-API) is never copied: the
decoder's surface goes to the screen on a KMS plane, which scales it and
converts it from YCbCr to RGB, with the UI on a plane above it. One atomic
commit per refresh changes both. Frames converted by the CPU (decision
0003) remain for everything that can't go on a plane.

**Why.** A 4K HDR10 frame costs about 30 ms of the CPU to reach the screen
the other way (measured on Meteor Lake: 18 ms just to copy the P010 frame
out of GPU memory, uncached; swscale to 10-bit RGB on top; then the shell
copies it again under the UI), and converting on the GPU first is slower
still (85 ms: reading RGB back costs more). Decoding alone takes 4 ms of
the GPU. Over 8 s of 4K HDR10, the player used 9.6 s of CPU converting
frames, 0.4 s on planes.

**How.**

- *Player.* Each decoder surface is exported once as a DMA-BUF
  (`vaExportSurfaceHandle`, composed layers: P010 or NV12, with its
  modifier), listed in the frame ring's surface table. The table holds a
  reference to the pool it is for, so a new pool made at the old one's
  address can't be mistaken for it. A slot of a plane
  ring (`matte_media::video::Kind::Planes`) holds no pixels: the surface's
  index, the picture's rectangle in it, where it goes on the screen
  (letterboxed), its YCbCr matrix and range. The player keeps the frame
  referenced until the slot is free again, so the decoder never writes
  into a surface the screen shows; the pool has room for that
  (`extra_hw_frames`).
- *Hand-off.* The shell takes the DMA-BUFs from the player's process with
  `pidfd_getfd`; the player names the shell (its socket's peer) as allowed
  to, for kernels with Yama. Each becomes a framebuffer once.
- *Shell.* At start it asks for atomic modesetting and looks for the
  primary plane taking YCbCr and an overlay plane above it taking
  ARGB8888. While a plane ring plays, the frame due goes on the primary
  plane (`COLOR_ENCODING`, `COLOR_RANGE` from the frame), the UI on the
  overlay: premultiplied ARGB8888, in the TV's HDR signal while in HDR,
  redrawn only on the rows that changed, the plane off when the UI shows
  nothing. A frame stays the screen's until the flip past it.
- *Subtitles.* A plane frame can't be drawn into, so its subtitles are a
  layer of their own: the player lays them out for each frame, and when
  they change draws them (premultiplied ARGB8888, in the TV's HDR signal)
  into one of the ring's subtitle buffers that no frame names; each frame
  names its buffer, the rows it covers and which drawing it is, as the next
  subtitles often take the same buffer and rows. The shell puts them on the
  UI plane under the UI, redrawing only those rows when they change.
- *Safety.* Each new kind of picture (format, size, place) is tried with a
  test-only commit first. If the display refuses it (a scaler limit, a
  format), or anything else fails, the shell says so and the player makes
  frames on the CPU for the rest of the title. Worst case, playback is as
  before.

**Which path.** Planes when the shell offers them (a real GPU, the atomic
API, the two planes) and the frame was decoded on the GPU and needs no
tone mapping on the CPU: SDR video, HDR video in the TV's own HDR signal,
or HDR10 the GPU tone-maps for an SDR screen (decision 0012; it goes up as
the NV12 surface the GPU made). Otherwise the CPU, and the information
panel says why ("Filmic tone mapping is done by the CPU", "decoded in
software", or what the display refused). Where the shell composes with
the GPU (decision 0044), the CPU then only scales HDR for an SDR screen:
its shader tone-maps it.
On the CPU path, the UI is converted into the HDR signal once when it is
drawn, not on every frame: a 4K HDR frame under a large panel went from
70 ms of blending to 14 ms for the whole frame.

**On a real TV.** The first test, a UHD disc whose forced subtitles kept
it on the CPU path, played smoothly until the UI showed (the shell blended
it into every frame and dropped half of them). That is what moved
subtitles onto the UI plane and the UI conversion out of the frame loop.

**Not done yet.** Tone mapping curves other than the driver's on the GPU
(decision 0012). The UI is
drawn at the screen's size (4K) by the CPU, which an animation over video
still feels. The QEMU board has neither VA-API nor planes and stays on the
CPU path.

**Since.** [Decision 0044](0044-rendering.md): YCbCr may go on any plane
under the UI plane whose `IN_FORMATS` take it, not only the primary, and a
frame the planes refuse is composed by the GPU before the CPU is tried.
Where the GPU draws the UI, it draws the UI plane's buffer too (the UI
over the subtitles, in the HDR signal when the TV is in one): the UI no
longer goes through the CPU.

Software-decoded 4:2:0 YCbCr frames (`YUV420P`/`NV12` as `YU12`/`NV12`,
10-bit `YUV420P10LE`/`P010LE` as `S010`/`P010`) also go on a display plane
when the shell reports its KMS card node and matching video-plane fourccs
in `DisplayCaps`. `tav.c` allocates one linear dumb buffer per ring slot
through DRM ioctls, exports it as a DMA-BUF, copies the planar YCbCr bytes
with `DMA_BUF_IOCTL_SYNC`, and keeps ~100 ms buffered ahead (up to
`HOLD_BANK`). When a stream changes resolution or pixel format mid-playback
(adaptive bitrate streams), the decoder drains earlier queued frames before
replacing the surface table (`tav_plane_needs_drain`). In SDR, when the UI
plane accepts the window's ARGB8888 modifier, the shell renders the UI and
subtitles straight into the window's GBM surface instead of running the
final-pass copy (`render_post`), falling back to `render_post` in HDR or
when modifiers differ.
