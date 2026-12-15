# Raspberry Pi 3 board

For the Raspberry Pi 3 Model B, B+ and A+. Booted by the Pi's own firmware
from the SD card or a USB drive; no bootloader of ours. Raspberry Pi's
kernel, the Pi 4's pin
([decision 0053](../../../docs/decisions/0053-raspberry-pi-3.md)).

```sh
just image rpi3                  # output/rpi3/images/disk.img
just flash rpi3 /dev/sdX         # write it to an SD card or USB drive
```

Development variant, for when something doesn't work:

```sh
just image rpi3-dev              # output/rpi3-dev/images/disk.img
just flash rpi3-dev /dev/sdX
```

It has a root shell on the serial console (GPIO 14 TX, GPIO 15 RX, ground on
pin 6: `ttyS0`, 115200 8N1, 3.3 V, no password; the kernel log goes there
too), shows the kernel and every service's log on screen, and keeps each
boot's logs on the card's data partition (`log/boot-N/`, as on the other
boards: `just hw-logs` copies them with the card plugged into a PC).

## The disk

MBR, four partitions (decision 0054): `boot` (FAT, 256 MiB: `bootcode.bin`, the VideoCore firmware `start.elf` and `fixup.dat`, `common.txt`, from
[`config.txt`](config.txt), the settings; `config.txt`, which includes it
and names the system that starts with `os_prefix`; and each system's
folder, `a/` and `b/`: the kernel `Image`, the device trees, the KMS
overlay, `cmdline.txt`), `system_a` and `system_b` (squashfs, read-only,
2 GiB each; B is empty until the first update) and `data` (ext4, settings
and apps, grown to the end of the card or drive on first boot). Not GPT as on the other boards: the Pi 3's boot ROM reads MBR only. With no partition labels, the kernel finds root by `PARTUUID=7476f533-02` for A, `-03` for B (the disk signature in [`genimage.cfg`](genimage.cfg)).

The Pi 3 has no tryboot: an update switches `config.txt` to the other system directly, with no automatic rollback. A system that doesn't start means flashing the card again.

The 3 B+ and 3 A+ boot from USB out of the box; a 3 B needs its USB boot
bit set once (`program_usb_boot_mode=1` in `config.txt`, from Raspberry
Pi OS).

The command line is the slot's `cmdline.txt` (`a/cmdline.txt`,
`b/cmdline.txt`), made from the kernel's built-in one: what the firmware
puts in front of it is kept, and its `cgroup_disable=memory` (which would
break the app sandbox's limits) is undone by `cgroup_enable=memory` at
the end. Not yet checked on hardware.

## What works, what doesn't

Built and configured, not yet run on hardware:

| | |
| --- | --- |
| Display | HDMI through vc4 (KMS), up to 1080p60. vc4 is also the GPU: the UI draws on it with OpenGL ES 2 (Mesa's vc4; decisions 0044, 0053), on the CPU if it can't. Video the planes refuse is composed by the GPU too, 8-bit only. |
| Sound | HDMI audio (vc4), the 3.5 mm jack (`snd_bcm2835`, through the firmware), USB audio, Bluetooth A2DP. |
| HDMI-CEC | Built into vc4: `/dev/cec0`. No adapter needed. |
| Network | Ethernet on the board's USB hub: LAN9514 on the B (100 Mbit/s), LAN7515 on the B+ (Gigabit over USB 2, about 300 Mbit/s); the A+ has none (common USB adapters work: AX88179, CDC). Wi-Fi: BCM43438 on the B, CYW43455 on the B+ and A+ (`brcmfmac`), firmware built into the kernel. |
| Bluetooth | The Wi-Fi chip's, on the PL011 UART (`hci_uart`, BCM protocol). |
| Storage | The SD card, USB drives (the SoC's USB 2 controller, `dwc_otg`). |
| Video decoding | **H.264 on the firmware's decoder, not yet seen on hardware.** `bcm2835-codec` (up to 1080p, 8-bit) through FFmpeg's `h264_v4l2m2m`, its frames on a vc4 plane as they are ([0053](../../../docs/decisions/0053-raspberry-pi-3.md)); listed in [`video-decoders.toml`](rootfs-overlay/etc/matte/policy/video-decoders.toml). Everything else on the CPU: HEVC, VP9 and AV1 at 720p at most, MPEG-2 (DVDs) without trouble. No HDR output: HDR video is tone-mapped by the CPU. |

1 GB of memory: 256 MB of it is the contiguous memory the display, the GPU
and the decoder share, 128 MB the VideoCore's own (`gpu_mem`).

App Store apps are built per architecture: one published for `x86_64` only
(Jellyfin, Encore so far) isn't offered here.

## Kernel

`raspberrypi/linux`, branch `rpi-7.3.y`, the commit
[`matte_rpi4_defconfig`](../../configs/matte_rpi4_defconfig) pins too (keep
the three Pi boards together). Configured like the other boards:
`tinyconfig`, then [`board/common/linux.fragment`](../common/linux.fragment),
then [`linux.fragment`](linux.fragment), firmware from
[`firmware.list`](firmware.list). Its version ends in `-rpi`
(`7.3.8-rpi` in `uname -r` and Settings > System), from
`CONFIG_LOCALVERSION` in [`linux.fragment`](linux.fragment). After moving
the pin:

```sh
just kernel-config rpi3          # regenerates linux.config from the pinned tarball
```
