# 0042: Raspberry Pi 4, on Raspberry Pi's kernel

**Decision.** Matte has a `rpi4` board: the Raspberry Pi 4 Model B, Pi 400
and Compute Module 4, 64-bit. Its kernel is Raspberry Pi's fork
(`raspberrypi/linux`), branch `rpi-7.3.y`, pinned to a commit, not
mainline. The goal is hardware video decoding on the Pi; this decision
covers the board and the kernel it needs, the player's side comes later.

## Why the fork

The Pi 4 decodes video in two places, and mainline has neither driver
(checked in 7.3.7):

| Codec | Driver | Limits | API |
| --- | --- | --- | --- |
| HEVC | `rpi-hevc-dec` (`VIDEO_RPI_HEVC_DEC`), the SoC's HEVC block | 4Kp60, 10-bit (HDR10) | stateless: V4L2 request API |
| H.264 | `bcm2835-codec` (`VIDEO_CODEC_BCM2835`), in the VideoCore firmware through VCHIQ/MMAL | 1080p60 | stateful: V4L2 M2M |

Mainline has the display (vc4), HDMI audio, CEC, Wi-Fi and Bluetooth, but
carrying the HEVC driver as patches on mainline would break as the kernel
moves, and would still leave H.264 to the CPU. The fork has both, and its
`rpi-7.3.y` branch is the same kernel version the other boards run, so
the shared kernel fragment applies unchanged.

What it costs: a second kernel source to move by hand (the pin in
`matte_rpi4_defconfig`, then `just kernel-config rpi4`), and the fork's
own drivers in staging (VCHIQ, `bcm2835-codec`, `snd_bcm2835`).

Its version says so: every Pi's `linux.fragment` sets
`CONFIG_LOCALVERSION="-rpi"`, so `uname -r` and Settings > System show
`7.3.8-rpi`, and a bug report tells the fork from mainline.

## The board

- **Configured like the others.** `tinyconfig`, the shared fragment, the
  board's fragment, built-in firmware (`firmware.list`), no modules. The
  shared fragments were split so an arm64 board can use them: the x86
  boards' kernel options are in `board/common/x86/linux.fragment`, their
  toolchain and kernel image in `configs/x86.fragment`; the Pi's in
  `configs/aarch64.fragment`.
- **The Pi's firmware boots the kernel**, from a GPT disk (the Pi 4's
  bootloader reads it), so root is found by `PARTLABEL` as elsewhere.
  `config.txt` turns on KMS (`vc4-kms-v3d-pi4`), 4Kp60 and the serial
  console, and nothing else.
- **The kernel's command line is forced** (`CONFIG_CMDLINE_FORCE`), as
  the EFI boards build theirs in: the firmware adds its own to
  `cmdline.txt`, and `cgroup_disable=memory` among it would break the app
  sandbox's memory limits.
- **The UI draws on the GPU** (decision 0044): v3d, the 3D GPU, is built
  into the kernel and Mesa's v3d and vc4 drivers into the image; the vc4
  card drives the TV, v3d's render node draws. Not yet seen on hardware:
  if the GPU can't, the CPU draws, as before.
- **HEVC decoded by the SoC** ([decision 0045](0045-raspberry-pi-decoding.md)):
  Raspberry Pi's FFmpeg patches, the V4L2 request API, SAND frames on a
  vc4 plane. H.264 (`bcm2835-codec`) isn't used: the CPU decodes it.

Not tested on hardware when written.
