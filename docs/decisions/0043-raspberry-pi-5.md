# 0043: Raspberry Pi 5, on the same kernel as the Pi 4

**Decision.** Matte has a `rpi5` board: the Raspberry Pi 5 Model B, Pi 500
and Compute Module 5 (on its IO board), 64-bit. Its kernel is Raspberry
Pi's fork at the same pinned `rpi-7.3.y` commit as the `rpi4` board
(decision 0042), with its own configuration.

## Why the fork, again

Mainline 7.3 runs the Pi 5's SoC (BCM2712) but not well enough for a TV:
RP1, the chip behind Ethernet, USB and the GPIO header, has only partial
upstream support, and the HEVC decoder (`rpi-hevc-dec`) is the fork's.
One pin for both Pi boards keeps a single extra kernel to move: moving it
means changing both defconfigs and running `just kernel-config` for each.

## How it differs from the Pi 4

- **No H.264 decoder in hardware.** The Pi 5 dropped the VideoCore's
  codecs, so there is no `bcm2835-codec`, no VCHIQ and nothing in staging.
  Its Cortex-A76 cores decode H.264 at 1080p on the CPU; HEVC (up to 4Kp60,
  10-bit) has the stateless decoder, used as on the Pi 4 ([decision
  0045](0045-raspberry-pi-decoding.md)).
- **No firmware on the boot partition.** The bootloader and the
  VideoCore's firmware are in the EEPROM; the boot partition holds
  `config.txt`, the kernel, the device trees, the KMS overlay
  (`vc4-kms-v3d-pi5`) and `bcm2712d0`, which the firmware applies by itself
  on the SoC's D0 stepping (seen on a Rev 1.1 board): without it the kernel
  panics as it sets pins. Buildroot's `rpi-firmware` package is kept only to
  install `config.txt`, with no firmware variant.
- **Its own serial console.** The kernel logs to the 3-pin debug UART
  (`ttyAMA10`). The development variant needs that port for its shell too,
  so a board can now add a `matte_<board>_dev.fragment` after `dev.fragment`
  (here: its kernel command line and the serial shell's port).
- **More of the board is the kernel's.** RP1 on PCIe (`MFD_RP1`, its
  clocks and pins), Ethernet on RP1's Cadence GEM, USB on RP1's two DWC3
  controllers, the fan on RP1's PWM (driven by the device tree's trip
  points), the RTC, the power button (`KEY_POWER`, already mapped to
  "power" in `policy/keymaps/evdev.toml`), NVMe on the PCIe connector.
- **4 KiB pages**, like every other board, not the 16 KiB of Raspberry
  Pi's own `bcm2712_defconfig`: the same userspace, no page-size surprises
  in third-party apps.

Unchanged from the Pi 4: GPT disk with root by `PARTLABEL`, the forced
kernel command line (the firmware's `cgroup_disable=memory` would break
the app sandbox's limits), built-in firmware (the CYW43455's Wi-Fi and
Bluetooth files are the Pi 4's), vc4 for both HDMI ports with CEC and
audio, the UI drawn on the GPU with v3d (decision 0044; the CPU if it
can't).

Not tested on hardware when written.
