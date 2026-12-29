# 0044: The UI and video are drawn on the GPU, on every board

**Decision.** On every board (Intel, AMD, QEMU, Raspberry Pi 3, 4 and 5, and
later NVIDIA), the shell and the apps draw their Slint UI on the GPU, with
OpenGL ES through EGL on GBM, and video is decoded on the GPU wherever the
hardware can. The CPU paths of today stay, as fallbacks chosen at run
time: Slint's software renderer, CPU composition (decisions 0003, 0007)
and software decoding. Diagram: `0044-rendering.excalidraw`.

```
apps:    Slint ─► FemtoVG ─► EGL on GBM (render node) ─► DMA-BUF + fence + damage ─┐
         (fallback: software renderer ─► memfd)                                     │ app protocol
shell:   Slint ─► FemtoVG ─► EGL on GBM scanout buffers                             │
         app surfaces ◄─ EGLImage import ◄──────────────────────────────────────────┘
         composition: KMS planes (TEST_ONLY) ─► else GL (shaders) ─► else CPU
         (fallback: software renderer + shadow buffer)
player:  decoder backend: VA-API | V4L2 | NVDEC | FFmpeg on the CPU
         ─► frame { DMA-BUF planes, fourcc, modifier, colorimetry } or CPU pixels
kernel:  atomic KMS (IN_FORMATS, IN_FENCE_FD, HDR metadata, VRR), one GPU for all
```

**Why.** The software renderer's cost grows with the screen and with what
the UI draws: 4K is four times the pixels of 1080p, and every fade, scrim
and scroll is redrawn by the CPU, then copied into scanout memory
(decision 0007). Over video it is worse: the UI is blended into frames by
the CPU (decision 0017's "Not done yet"). The Pi's four small cores feel
it first. The GPU does that work for little power and leaves the CPU to
the player and the services.

## What was chosen

1. **OpenGL ES 3 through EGL on GBM is the one GPU API** (ES 2 accepted:
   FemtoVG needs no more). Every target has it: Mesa's iris (Intel),
   radeonsi (AMD), v3d with vc4 (Pi), virgl (QEMU), nouveau, and NVIDIA's
   own EGL with its GBM backend (driver 495 and later). Not Vulkan:
   virtio-gpu (Venus) and nouveau support it poorly.
2. **Slint's FemtoVG renderer inside our own platform**
   (`slint::platform::femtovg_renderer::FemtoVGRenderer`, given our
   EGL context through `OpenGLInterface`). Not Slint's `linuxkms` backend:
   the shell keeps KMS for HDR, VRR, planes and composition (decision
   0002). Skia could replace FemtoVG later behind the same interface.
3. **The software renderer stays, chosen at run time.** Order: GLES, then
   software. Software when EGL, GBM or a context can't be made, when the
   only OpenGL is a CPU one (llvmpipe, softpipe: Slint's renderer, which
   redraws only what changed, is better), or when policy or the kernel
   command line (`matte.renderer=software`) says so.
4. **GBM buffers replace dumb buffers for scanout on the GPU path**, in a
   format and modifier the plane's `IN_FORMATS` lists. The GPU's fence goes
   to KMS (`sync_file`, `IN_FENCE_FD`) where EGL can make one.
5. **Composition: planes, then GL, then CPU.** Video goes on a KMS plane
   whenever an atomic test takes it; otherwise the shell imports the frame
   as an EGLImage and draws it with shaders (YCbCr to RGB, HDR to SDR tone
   mapping) under the UI; the CPU composes only when the renderer is
   software or the import fails.
6. **Decoding behind one interface.** VA-API, V4L2, NVDEC and the CPU each
   hand out the same frame: DMA-BUF planes (up to four, in up to four
   buffers), fourcc, modifier, colorimetry; or CPU pixels. Nothing after
   the decoder knows the vendor.
7. **One GPU, chosen in one place.** The shell picks the card that drives
   the TV (`find_card`); its render node (from sysfs: the same device, or
   on a display-only device like the Pi's vc4 the one render-only GPU next
   to it) draws and decodes, and the shell tells the player and the apps
   which it is. A box with two GPUs decodes on the one driving the screen.
8. **One image per board, one GL userspace per image.** Mesa, built with
   only that board's drivers, on Intel, AMD, QEMU and the Pi; NVIDIA's own
   libraries on the NVIDIA board (decision 0046: there through libglvnd,
   which they need, with Mesa only for libgbm). No libglvnd elsewhere.
   Whether one x86 image should one day cover every vendor is left open.

## How it lands

In order, each step leaving every board building and working:

- **Groundwork.** The `Gpu` type and its render node; a decoder frame
  with several buffers; video on any plane whose `IN_FORMATS` take the
  frame (not only the primary).
- **The shell on GLES.** Mesa with EGL, GLES and GBM in the images; our
  EGL/GBM platform and FemtoVG; the renderer chosen at run time; QEMU with
  virgl (`virtio-gpu-gl-pci`) next to plain QEMU, which keeps the
  software fallback tested.
- **GL composition of video.** Frames the planes refuse are imported as
  EGLImages and drawn under the UI; HDR to SDR tone mapping as a shader
  (the curves of `tonemap.c`, decision 0012) on every vendor.
- **Apps on the GPU.** A DMA-BUF surface in the app protocol, beside the
  memfd one, modelled on Wayland's `linux-dmabuf` and explicit sync; apps
  render with FemtoVG on the render node; a per-app setting forces
  software (memory on the Pi).
- **New platforms.** AMD's VA-API; the Pi's V4L2 decoders through FFmpeg
  (`DRM_FORMAT_MOD_BROADCOM_SAND128` frames: fine for planes and EGL, the
  CPU path needs untiling); an NVIDIA board (open kernel modules, loaded by
  matte-init without udev; NVDEC).

## Where it stands

Done:

- **One GPU** (`matte_display::gpu`): the render node from sysfs, sent to
  the player in `DisplayCaps` (VA-API opens it) and to apps in `Welcome`.
- **Decoder surfaces in up to four DMA-BUFs**, one fd per plane, through
  the player, the frame ring and the display's import.
- **Decoding behind one interface** (`struct hw_backend` in `tav.c`):
  FFmpeg decodes; a backend says what differs between kinds of hardware
  (the device it opens on the render node, its frames' format, the
  driver's description, copying frames out, exporting them as DMA-BUFs,
  syncing before scanout, tone mapping, whether the shader can import
  them). Two: VA-API (Intel, AMD, NVIDIA through nvidia-vaapi-driver,
  decision 0046) and DRM-PRIME (the Pis' V4L2 request decoder, decision
  0045). The first whose device opens is used; none, software. A third,
  V4L2 M2M (the Pi 3's firmware decoder, decision 0053), is a decoder of
  its own, chosen by codec from `policy/video-decoders.toml` before them. Another
  kind of hardware is one more backend: nothing else in the player
  changes.
- **Video on any plane** whose formats take YCbCr, under one for the UI
  (`zpos` set when both can move); the primary plane is turned off when
  neither is it.
- **The shell on GLES** (`matte-gl`: libEGL and libgbm opened at run time;
  `platform/gpu.rs`): FemtoVG draws into a GBM surface on the display's
  card, whose buffers are flipped to as they are (`KmsDisplay::present_gpu`;
  without framebuffer modifiers where the driver has none, virtio-gpu).
  `display-modes.toml` `renderer` (`gpu`, `software`) and
  `matte.renderer=` choose; the CPU draws when EGL, GBM, a context or a
  surface fails, or the only OpenGL runs on the CPU. Settings >
  Diagnostics says which draws. Sync is explicit: each GPU frame (the
  surface's, or the final pass's) ends with a `sync_file` fence
  (`EGL_ANDROID_native_fence_sync`), which the display waits on: as the
  plane's `IN_FENCE_FD` in an atomic commit where the driver takes it (the
  primary plane, the UI plane over video), else the CPU waits on it before
  the legacy flip. Without the EGL extension, the kernel's implicit fences
  on the buffer do it, as every Mesa driver allows. A driver that refuses
  the fenced commit gets the CPU's wait from then on.
- **Video composed by the GPU** (`matte_gl::compose`): frames no plane
  takes, under the UI, in the same frame (Slint's `BeforeRendering`):
  CPU frames uploaded, decoder surfaces imported plane by plane (R8/GR88,
  R16/GR1616, and 3-plane R8/R16 for `YU12`/`S010`) and converted by a
  shader; HDR to SDR with the curves of `tonemap.c` (decision 0012). VA-API's own tone mapping still goes first
  where it can (Intel, Natural, PQ): its frames can go on a plane. Measured
  against the CPU on Meteor Lake: the same frame within 3 levels on flat
  colours (`src/lib/gl/tests/tonemap.rs`). HDR the CPU has to make into
  pixels (decoded in software) isn't
  tone-mapped by it either: scaled into XV30 (10-bit Y'CbCr 4:4:4, the
  ring's pixel slot marked so, subtitles a layer as for plane frames),
  uploaded as an RGB10_A2 texture and converted by the same shader
  (`tav_video_ex`). If the GPU can't draw the player's frames, the shell
  stops offering GPU composition for the title and the player sends RGB.
  With OpenGL ES 2 only (the Pi 3's vc4, decision 0053) the same shaders
  run as GLSL ES 1.00 and only 8-bit pictures are composed: HDR for an
  SDR screen is then tone-mapped by the CPU.
- **One video frame ahead**: composing a frame takes a small GPU most of a
  refresh (a Pi 5: 4-5 ms to upload 1080p, 10 ms to draw it), too much to
  then wait for the screen before starting the next one. While only the
  video changes, a frame is committed with its fence and the next one is
  prepared at once (`present_gpu_ahead`); its commit waits for the one
  before. Pixels go into two textures in turn, so that an upload doesn't
  wait for the draw before it. A frame with a change of the UI is still
  waited for: apps are told when theirs is on screen. Measured on a Pi 5,
  1080p H.264 at 60 fps: 368 frames shown and 230 dropped in 10 s before,
  592 and 6 after.
- **Apps on the GPU**: `matte-app` draws with FemtoVG on the render node
  into GBM buffers, sent as DMA-BUFs (`gpu-frame`, `release`; the shell
  takes them with `pidfd_getfd`) and shown by the shell as textures, no
  copy. The memfd surface stays; `policy/apps.toml` `software_renderer`
  keeps apps on the CPU.
- **Images**: Mesa with EGL, GLES and GBM on every board: iris (Intel),
  radeonsi with VA-API (AMD), virgl (QEMU), v3d and vc4 (Pi 4 and 5, with
  v3d in their kernels), vc4 alone (Pi 3). virgl alone adds 18.8 MB
  uncompressed to the QEMU image.
  QEMU runs with 3D (`--gpu virgl`) or without (the default); the smoke test
  runs both.

- **A final pass on the GPU** (`Compositor::begin_target`, `GpuWindow::render_post`)
  where FemtoVG's frame can't be shown as drawn. Its frame isn't swapped:
  it is copied into a texture and drawn, over what goes under it, into
  GBM buffers the display shows as they are (two, a third if the display
  keeps both). Two uses:
  - the UI plane above video on a plane (decision 0017) when the TV is in
    HDR or the UI plane does not accept the window surface's modifier. In
    SDR with a compatible modifier, `GpuWindow::render_ui_plane` draws the
    UI over subtitles directly into the window's ARGB8888 GBM surface
    (avoiding a 45–64 ms `glCopyTexSubImage2D` + linear target stall on
    Raspberry Pi 5's `v3d`), `Kms::lead` selects the frame closest to the
    upcoming refresh (`vblank + period / 2`, preventing audio/HDMI crystal
    phase drift from skipping refreshes on 60 fps streams), and
    `Kms::timeout` wakes immediately when the next frame is already due
    (`Ring::has_due`). On vc4 with 3840×2160 HDR video on a plane, the UI
    window uses its design resolution (1920×1080). The final pass expands
    it over native-resolution subtitles. Video stays on its own plane.
    While playing HDR on vc4 the shell keeps the previous overlay until
    the new buffer’s fence signals, so a slow colour conversion does not
    hold the video flip. Paused playback can wait for the UI as usual;
  - the whole screen while the TV is in HDR (decision 0013): 10-bit, drawn
    as ARGB2101010 (GLES can draw into `RGB10_A2`, not into `RGB10`) and
    shown as XRGB2101010; video in the signal as it is (decoder surfaces,
    or the player's 10-bit pixels), the UI converted into the signal by a
    shader with the maths of `matte_display::hdr::SdrInHdr` (BT.709 to
    BT.2020, SDR white at 203 nits in PQ, 75% in HLG), blended in the
    signal's code values as the CPU did.

  The CPU reads back and converts no pixel of the UI any more, in SDR or
  HDR, with video on a plane or not. Measured against the CPU on Meteor
  Lake: the same colours within 2 codes of 1023
  (`src/lib/gl/tests/post.rs`). Where the GPU can't draw into such a buffer
  or the display won't show it, the pass is given up for the session and
  the frame is read back for the CPU, as before.

- **The UI drawn below the screen's size** (`platform::ui_size`). A small
  GPU can't draw menus at 2160p in a refresh: on an i7-11850H (Tiger Lake
  GT1) frames took 24 to 33 ms, at 350 to 600 MHz: menus draw in bursts too
  short for the driver to raise the clock. Settings > Picture > Advanced >
  Menu sharpness (`menu_sharpness`: `auto`, `1080p`, `1440p`, `native`)
  sets the size of the window's surface; apps draw at its scale.
  - *Scaling*: the primary plane scales the surface (an atomic commit with
    its source and screen rectangles; the drivers that can't refuse it, and
    aren't asked again in that mode), else the final pass draws it, filtered,
    into a buffer of the screen's size. virtio-gpu always takes the pass.
  - *Video* keeps the screen's size: on its plane, or composed by the final
    pass, subtitles too; only the UI over it is scaled. The size doesn't
    change when a video starts, which would make every app draw again.
  - *Auto*: no list of GPUs. The shell times one layer blended over the
    screen (`Compositor::layer_time`): five bursts with rests between them,
    waited for through a fence as the display does, for the clock menus
    really get. (Under a steady load the same GPU is 3.5 times faster and
    would pass for a fast one.) A menu is taken as 9 such layers, which
    gives 27 ms for the GPU above; the largest of the screen's size, 1440p
    and 1080p that stays within 70% of a refresh is used. It takes a
    quarter of a second, once for a GPU, driver and resolution
    (`gpu_layer_us` in the settings).
  - Where the CPU makes the frames (no final pass, a title whose frames the
    GPU refuses), the UI is drawn at the screen's size, as before.

Not done, and why:

- **The Pi's video decoders**: HEVC now goes through Raspberry Pi's FFmpeg
  patches ([decision 0045](0045-raspberry-pi-decoding.md)), its SAND
  frames on a plane or drawn by the shader. The Pi 4's H.264 decoder
  stays unused.
- **NVIDIA**: the `nvidia` board ([decision 0046](0046-nvidia.md)), not
  yet run on an NVIDIA card.
- **Hardware checks.** The GPU paths ran in QEMU (virgl) and on an Intel
  Meteor Lake host (rendering, decoding, tone mapping, buffer sharing);
  none ran on a box with a TV: planes, `present_gpu` on i915/amdgpu/vc4,
  frame times at 4K, FemtoVG's text at three metres.

## Relation to other decisions

- **0007** (present path) still describes the software path: shadow
  buffer, flips or damage. On the GPU path FemtoVG draws into GBM buffers
  that are flipped as they are.
- **0012** (tone mapping): the curves stay; on the GPU path they become a
  shader, so tone mapping no longer depends on the VA-API driver.
- **0017** (video planes): YCbCr may be on any plane under the UI plane,
  not only the primary, and a frame the planes refuse is composed by the
  GPU before the CPU is tried.
- **0022** (apps): the memfd surface stays; the DMA-BUF one is added.

## Risks

- FemtoVG's text and anti-aliasing differ from the software renderer's:
  check the UI on a TV, at three metres, before trusting it.
- Nothing in CI has a real GPU: virgl and llvmpipe cover the GL code, not
  planes or vendor drivers.
- Mesa grows the images (and LLVM, for drivers that need it at run time).
- A GL context per app process costs memory: measure on the Pi.
- NVIDIA is the most expensive target: kernel modules, a pinned kernel,
  closed libraries and their licence.
