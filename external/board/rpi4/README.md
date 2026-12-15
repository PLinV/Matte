# Raspberry Pi 4 board

For the Raspberry Pi 4 Model B (any memory size), the Pi 400 and the Compute
Module 4. Booted by the Pi's own firmware from the SD card or a USB drive;
no bootloader of ours. Raspberry Pi's kernel, not mainline
([decision 0042](../../../docs/decisions/0042-raspberry-pi-4.md)).

```sh
just image rpi4                  # output/rpi4/images/disk.img
just flash rpi4 /dev/sdX         # write it to an SD card or USB drive
```

Development variant, for when something doesn't work:

```sh
just image rpi4-dev              # output/rpi4-dev/images/disk.img
just flash rpi4-dev /dev/sdX
```

It has a root shell on the serial console (GPIO 14 TX, GPIO 15 RX, ground on
pin 6: `ttyS0`, 115200 8N1, 3.3 V, no password; the kernel log goes there
too), shows the kernel and every service's log on screen, and keeps each
boot's logs on the card's data partition (`log/boot-N/`, as on the PC
boards: `just hw-logs` copies them with the card plugged into a PC).

## The disk

GPT, four partitions (decision 0054): `boot` (FAT, 256 MiB: the VideoCore firmware `start4.elf` and `fixup4.dat`, `common.txt`, from
[`config.txt`](config.txt), the settings; `config.txt`, which includes it
and names the system that starts with `os_prefix`; and each system's
folder, `a/` and `b/`: the kernel `Image`, the device trees, the KMS
overlay, `cmdline.txt`), `system_a` and `system_b` (squashfs, read-only,
2 GiB each; B is empty until the first update) and `data` (ext4, settings
and apps, grown to the end of the card or drive on first boot). The Pi 4's bootloader reads GPT; a board that has never had its EEPROM updated may need that first (Raspberry Pi Imager, "Bootloader"). An update is tried with the firmware's tryboot (`tryboot.txt`, one boot).

The command line is the slot's `cmdline.txt` (`a/cmdline.txt`,
`b/cmdline.txt`), made from the kernel's built-in one: what the firmware
puts in front of it is kept, and its `cgroup_disable=memory` (which would
break the app sandbox's limits) is undone by `cgroup_enable=memory` at
the end. Not yet checked on hardware.

## What works, what doesn't

Built and configured, not yet run on hardware:

| | |
| --- | --- |
| Display | Both HDMI ports through vc4 (KMS), up to 4Kp60 on HDMI 0 (`hdmi_enable_4kp60`). The UI draws on the GPU (v3d, Mesa; decision 0044), on the CPU if the GPU can't. |
| Sound | HDMI audio (vc4), the 3.5 mm jack (`snd_bcm2835`, through the firmware), USB audio, Bluetooth A2DP. |
| HDMI-CEC | Built into vc4: `/dev/cec0` (HDMI 0) and `/dev/cec1` (HDMI 1). No adapter needed. |
| Network | Gigabit Ethernet (GENET), Wi-Fi (CYW43455, `brcmfmac`), firmware built into the kernel. |
| Bluetooth | The same chip, on the PL011 UART (`hci_uart`, BCM protocol). |
| Storage | The SD card, USB drives (the VL805 USB 3 controller, whose firmware the kernel has the VideoCore load). |
| Video decoding | **HEVC on the SoC's decoder, not yet seen on hardware.** `rpi-hevc-dec` (up to 4Kp60, 10-bit) through Raspberry Pi's FFmpeg patches; its frames go on a vc4 plane ([0045](../../../docs/decisions/0045-raspberry-pi-decoding.md)). H.264 is decoded on the CPU (1080p keeps up); the firmware's H.264 decoder (`bcm2835-codec`) is built in but unused. HEVC the decoder can't take isn't decoded by the CPU unless Software video decoding is Allowed ([0063](../../../docs/decisions/0063-software-video-decoding.md), [`video-decoders.toml`](rootfs-overlay/etc/matte/policy/video-decoders.toml)). |

App Store apps are built per architecture: one published for `x86_64` only
(Jellyfin, Encore so far) isn't offered here.

QEMU's `raspi4b` machine has no PCIe (so no USB) and no HDMI: it can only
show the kernel starting.

## Kernel

`raspberrypi/linux`, branch `rpi-7.3.y`, pinned to a commit in
[`matte_rpi4_defconfig`](../../configs/matte_rpi4_defconfig). Configured
like the other boards: `tinyconfig`, then
[`board/common/linux.fragment`](../common/linux.fragment), then
[`linux.fragment`](linux.fragment), firmware from
[`firmware.list`](firmware.list). After moving the pin:

```sh
just kernel-config rpi4          # regenerates linux.config from the pinned tarball
```
