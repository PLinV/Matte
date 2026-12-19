<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="brand/lockup-chalk.svg">
  <source media="(prefers-color-scheme: light)" srcset="brand/lockup.svg">
  <img src="brand/lockup.svg" width="340" alt="Matte">
</picture>

**A small Linux operating system that turns a mini PC or a Raspberry Pi into a TV box, and decides for itself what every part of it does.**

[![Latest release](https://img.shields.io/github/v/release/RichardDorian/tvos)](https://github.com/RichardDorian/tvos/releases/latest)
![Status: experimental](https://img.shields.io/badge/status-experimental-orange)
![Platforms: x86-64, arm64](https://img.shields.io/badge/platforms-x86--64%20%7C%20arm64-blue)

[Try it](#try-it-in-a-virtual-machine) · [Install it](#install-it-on-a-pc-or-a-raspberry-pi) · [Features](#what-can-you-do) · [How it works](#how-it-works) · [Build it](CONTRIBUTING.md)

![The Matte home screen: a featured film full screen, the apps row below](docs/home.png)

</div>

Plug in a USB drive or put in a disc, pick a film, and the TV switches to
the film's own refresh rate, and to HDR if the film has it. The sound can go
to your receiver bit for bit. There is no desktop underneath: no systemd, no
X11 or Wayland, no PipeWire. A custom kernel, our own init and a handful of
Rust services do the work, in a download of under 80 MB.

> [!WARNING]
> Matte is experimental. It comes with Live TV, Files, CD/DVD/Blu-ray, IPTV, Settings (including how full each drive is) and the App Store;
> the App Store installs the other apps, so far
> [Jellyfin](https://github.com/DimMarr/matte-jellyfin) (your own server's
> films and shows). There are no streaming services' apps yet (apps can be
> written: see [docs/apps](docs/apps/)), no media library of the box's own
> and no automatic updates.

## What can you do

- **Install apps from the App Store:** Jellyfin, Spotify and more.
- **Watch Live TV:** a guide of every channel; pause, rewind and go back to
  live.
- **Play films, shows and music from USB and internal drives.**
- **Play over the network:** from your own Jellyfin server, or live channels
  from IPTV.
- **Play discs:** DVDs, Blu-rays and audio CDs.
- **Get the best picture and sound:** the TV switches to the film's refresh
  rate and to HDR; surround sound goes to your receiver untouched.
- **Use a VPN:** WireGuard, from a file on a USB drive or typed in, with a
  kill switch.
- **Connect:** Ethernet, Wi-Fi; Bluetooth remotes, controllers and
  headphones; your TV's own remote.

![Settings, Display: resolution, refresh rate, HDR, tone mapping and frame rate matching](docs/settings.png)

## Try it in a virtual machine

You need an x86-64 Linux PC with QEMU (`qemu-system-x86_64`, with its GTK
display), zstd and write access to `/dev/kvm`: without KVM the VM is very slow
and may not start. Nothing is installed on the host. Download the QEMU
archive and its `.sha256` from the
[latest release](https://github.com/RichardDorian/tvos/releases/latest), then:

```sh
sha256sum -c matte-*-qemu.tar.zst.sha256
tar --zstd -xf matte-*-qemu.tar.zst
cd matte-*-qemu/
./run-qemu.sh
```

Use the arrows, Enter and Esc. `./run-qemu.sh
--gpu virgl` gives the VM a 3D GPU (drawn by the host's OpenGL), so the UI
is drawn by the GPU as on a box; without it the CPU draws. The virtual
machine has no GPU decoding, so judge playback on a real PC. Its sound goes
through PipeWire (`./run-qemu.sh --audio pa` for PulseAudio). Release images
don't include the artwork shown above: Home has a plain background.

## Install it on a PC or a Raspberry Pi

There is an image for each board: x86-64 PCs (`intel`, `amd`, `nvidia`)
and 64-bit Arm Raspberry Pis (`rpi3`, `rpi4`, `rpi5`).

| Board | Architecture | Hardware | UI drawn by | Video decoding |
| --- | --- | --- | --- | --- |
| `intel` | x86-64 | Intel integrated graphics, Skylake (2015) to Meteor Lake / Arrow Lake | GPU (Mesa iris) | GPU (VA-API) |
| `amd` | x86-64 | Ryzen with a Radeon 780M; other GPUs need their firmware added | GPU (Mesa radeonsi) | GPU (VA-API, Mesa) |
| `nvidia` | x86-64 | NVIDIA graphics card, Turing (GTX 16xx, RTX 20xx) and newer; carries NVIDIA's driver ([notes](external/board/nvidia/README.md)), untested on hardware | GPU (NVIDIA's OpenGL ES) | GPU (NVDEC through VA-API) |
| `rpi3` | arm64 | Raspberry Pi 3 Model B, B+, A+ (SD card or USB drive) | GPU (Mesa vc4, OpenGL ES 2) | H.264 on the firmware's decoder, the rest on the CPU |
| `rpi4` | arm64 | Raspberry Pi 4, Pi 400, Compute Module 4 (SD card or USB drive) | GPU (Mesa v3d) | HEVC on the SoC's decoder (untested on hardware), H.264 on the CPU |
| `rpi5` | arm64 | Raspberry Pi 5, Pi 500, Compute Module 5 (SD card, USB or NVMe drive) | GPU (Mesa v3d) | HEVC on the SoC's decoder (untested on hardware), H.264 on the CPU |
| `qemu` | x86-64 | Virtual machine | GPU with `--gpu virgl` (Mesa virgl), else CPU | CPU |

The UI is drawn by the GPU with OpenGL ES wherever it can, and by the CPU
when it can't (no driver, EGL failing): `renderer` in
[`policy/display-modes.toml`](policy/display-modes.toml) or
`matte.renderer=software` on the kernel command line choose the CPU, and
Settings > System > Diagnostics says which draws. The GPU paths have run in QEMU
on an Intel Meteor Lake PC and on a Raspberry Pi 3; the AMD, Pi 4 and Pi 5
ones haven't run on hardware yet. The `rpi3` board's GPU has OpenGL ES 2 only: it draws the
UI and composes 8-bit video, and HDR is tone-mapped by the CPU.

Wi-Fi works only on the `intel` board, with an Intel AX200, AX201, AX210 or
AX211 card; so does that card's Bluetooth. The `amd` board has no Wi-Fi driver
and no built-in Bluetooth firmware: use Ethernet.
The [Intel board notes](external/board/intel/README.md) list what is and
isn't covered. The `rpi4` board has Wi-Fi, Bluetooth and HDMI-CEC built in
but hasn't run on hardware yet; the player decodes HEVC with the Pi's
decoder through Raspberry Pi's FFmpeg patches, H.264 on the CPU
([notes](external/board/rpi4/README.md)). The same goes for the `rpi5`
board, whose only hardware decoder is HEVC
([notes](external/board/rpi5/README.md)). The `rpi3` board decodes H.264
up to 1080p with the firmware's decoder, which its CPU can't, and has
Wi-Fi, Bluetooth and HDMI-CEC built in; it has run on a Raspberry Pi 3
([notes](external/board/rpi3/README.md)).

Matte runs from the USB stick and installs nothing on the PC's internal disk,
but it mounts the partitions it can read there, read-only, and shows them in
Files. Mounting an ext4 partition that wasn't cleanly unmounted can still
replay its journal, so don't boot the stick on a PC whose Linux is hibernated.

Download the image for your board from the
[latest release](https://github.com/RichardDorian/tvos/releases/latest), then
write it to a stick:

```sh
lsblk                                # find the stick; check its size and name
sudo umount /dev/sdX*                # if any of its partitions are mounted
xz -dc matte-*-intel.img.xz | sudo dd of=/dev/sdX bs=4M conv=fsync status=progress
```

> [!CAUTION]
> This erases everything on `/dev/sdX`. Check the device name twice.

Turn Secure Boot off (the kernel isn't signed) and choose the stick in the
PC's boot menu, often F12, F10 or Esc.

On a Raspberry Pi, write the `rpi3`, `rpi4` or `rpi5` image the same way to
an SD card (or a USB drive) and boot the Pi from it: its own firmware starts
Matte, there is no boot menu or Secure Boot to change. A Pi 4 whose
bootloader EEPROM has never been updated may need that first (Raspberry Pi
Imager, "Bootloader"); the board notes above have the details.

## How it works

```mermaid
flowchart TD
    init["matte-init (PID 1): starts and supervises every service"]
    init --> shell["shell: display, input, UI"]
    init --> player["player: FFmpeg, clock, A/V sync"]
    init --> audiod["audiod: audio outputs"]
    init --> netd["netd: Ethernet, Wi-Fi, VPN"]
    init --> btd["btd: Bluetooth"]
    init --> devd["devd: USB, drives, discs"]
    init --> cecd["cecd: HDMI-CEC"]
    player -. "video frames" .-> shell
```

- **The shell owns the screen.** It drives KMS and reads evdev directly;
  Slint only renders, with the GPU through our own EGL and GBM, or with the
  CPU. Apps draw their own UI, on the
  GPU into buffers the shell shows as they are, or into memory, and get
  actions, never devices.
- **Sound goes straight to ALSA**, with no sound server to resample or
  reroute it; the player resamples only when the output needs it.
- **No kernel modules, no udev, no systemd.** If a driver isn't chosen at
  build time, it isn't there.
- **Policy is data.** Display modes, audio formats, storage, key maps and
  apps are TOML files in [`policy/`](policy/).

[docs/architecture.md](docs/architecture.md) has the whole picture.

## Build it and contribute

Building from source, the development images, the repository layout and how
to send changes are in [CONTRIBUTING.md](CONTRIBUTING.md). Reports from real
hardware are especially welcome: open an
[issue](https://github.com/RichardDorian/tvos/issues).

## License

Matte is free software under the [GNU General Public License, version 3
or later](LICENSE) (`GPL-3.0-or-later`): you may use, change and share it,
and anyone who ships it, changed or not, must offer its source under the
same license. The shell's UI toolkit, [Slint](https://slint.dev), is free
on devices only under the GPL 3.0, which is one reason for this choice.

The bundled Inter and Space Grotesk fonts are under the
[SIL Open Font License](assets/fonts/OFL.txt). Images also contain
third-party software (Linux, FFmpeg, BlueZ and others) under their own
licenses.
