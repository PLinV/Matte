# Matte tasks. `just --list` shows them all.

export BR2_DL_DIR := justfile_directory() / "dl"
br := "make -C buildroot BR2_EXTERNAL=" + justfile_directory() / "external"
run_dir := env_var_or_default("XDG_RUNTIME_DIR", "/tmp") / "matte"

# Compact output for coding agents: with MATTE_AGENT=true in the environment,
# builds, tests, images and boot tests print a summary (errors, failing tests,
# warnings) and keep their full output in a log: see tools/agent-run.sh.
q := if env_var_or_default("MATTE_AGENT", "") =~ '^(0?|false)$' { "" } else { justfile_directory() / "tools/agent-run.sh " }

default:
    @just --list

# Unit tests for the whole Rust workspace, and the committed EDID of the
# QEMU board's simulated TV still matches tools/make-edid.py.
# Arguments go to cargo test instead of --workspace: `just test -p matte-ipc`.
# They reach cargo as "$@", never through the shell.
[positional-arguments]
test *args:
    [ $# -gt 0 ] || set -- --workspace; cd src && {{q}}cargo test "$@"
    mkdir -p {{run_dir}}
    tools/make-edid.py {{run_dir}}/matte-tv.bin && cmp {{run_dir}}/matte-tv.bin external/board/qemu/firmware/edid/matte-tv.bin

# Build the userspace for this PC (desktop backend included).
[positional-arguments]
build *args:
    [ $# -gt 0 ] || set -- --workspace; cd src && {{q}}cargo build "$@"

# Run every service on this PC: shell in a window, daemons observe-only.
# Apps installed from the App Store go to target-data/apps.
run-desktop: build
    mkdir -p {{run_dir}} target-data
    MATTE_RUN_DIR={{run_dir}} MATTE_DATA_DIR={{justfile_directory()}}/target-data \
    MATTE_POLICY_DIR={{justfile_directory()}}/policy \
    MATTE_FEATURED_DIR={{justfile_directory()}}/assets/featured \
    MATTE_APPS_DIRS={{justfile_directory()}}/src/apps:{{justfile_directory()}}/target-data/apps \
        src/target/debug/matte-init --config tools/dev-services.toml

# Render UI screenshots headlessly (no services) into shots/: the shell's
# screens, then the apps on their own (they run without the shell too).
screenshots: build
    mkdir -p shots
    MATTE_POLICY_DIR={{justfile_directory()}}/policy MATTE_DATA_DIR={{justfile_directory()}}/target-data MATTE_RUN_DIR={{run_dir}} \
    MATTE_FEATURED_DIR=assets/featured MATTE_APPS_DIRS={{justfile_directory()}}/src/apps \
    {{q}}src/target/debug/matte-shell --backend headless --script \
      "shot:shots/splash.png boot shot:shots/home.png down hold shot:shots/home-moving.png back menu shot:shots/quick.png back \
       up right right right right ok wait:1500 shot:shots/settings.png"
    MATTE_POLICY_DIR=policy MATTE_DATA_DIR=target-data \
    {{q}}src/target/debug/matte-settings --headless --script \
      "tv net-demo audio-demo apps-demo shot:shots/settings-display.png left down down down down right shot:shots/settings-apps.png \
       search:hdr shot:shots/settings-search.png"
    MATTE_POLICY_DIR=policy MATTE_DATA_DIR=target-data \
    {{q}}src/target/debug/matte-settings --headless --script \
      "tv net-demo input-demo audio-demo open:settings:setup shot:shots/setup-welcome.png ok ok ok shot:shots/setup-time-zone.png"

# Configure a board's Buildroot output directory: qemu, amd, intel, nvidia,
# rpi3, rpi4, rpi5, or a development variant (amd-dev, intel-dev,
# nvidia-dev, rpi3-dev, rpi4-dev, rpi5-dev).
configure board="qemu":
    {{q}}tools/configure.sh {{board}}

# Build a board image. Configures it first if it never was, or if the
# config fragments, the board's defconfig, one of our packages' Config.in
# or the Buildroot version (its Makefile) changed since: a new package
# turned on there would otherwise never reach an existing build. (A package
# already built whose options changed still needs `make -C output/<board>
# <package>-dirclean`: Buildroot doesn't track options per package.)
image board="qemu":
    #!/bin/sh
    set -eu
    base="{{board}}"; base="${base%-dev}"
    cfg=output/{{board}}/matte.defconfig
    if [ ! -f output/{{board}}/.config ] || [ ! -f "$cfg" ] || \
       [ -n "$(find external/configs/common.fragment external/configs/x86.fragment external/configs/aarch64.fragment \
               external/configs/dev.fragment "external/configs/matte_${base}_defconfig" \
               $(ls "external/configs/matte_${base}_dev.fragment" 2>/dev/null) \
               external/package/*/Config.in buildroot/Makefile -newer "$cfg" 2>/dev/null)" ]; then
        just configure {{board}}
    fi
    {{q}}make -C output/{{board}}

# Rebuild only the Matte userspace into an existing image.
image-userspace board="qemu":
    {{q}}make -C output/{{board}} matte-rebuild all

# Regenerate a board's full kernel config from its fragments, with a clean
# copy of the kernel Buildroot downloaded (its build trees aren't clean):
# the board's pinned tarball (rpi3, rpi4, rpi5: Raspberry Pi's kernel), or the latest
# mainline one.
kernel-config board="qemu":
    #!/bin/sh
    set -eu
    pinned=$(sed -n 's|^BR2_LINUX_KERNEL_CUSTOM_TARBALL_LOCATION=".*/\(linux-[^/"]*\)"$|\1|p' "external/configs/matte_{{board}}_defconfig")
    if [ -n "$pinned" ]; then
        tarball=$(ls "dl/linux/$pinned" "buildroot/dl/linux/$pinned" 2>/dev/null | head -1)
    else
        tarball=$(ls dl/linux/linux-[0-9]*.tar.xz buildroot/dl/linux/linux-[0-9]*.tar.xz 2>/dev/null | sort -V | tail -1)
    fi
    [ -n "$tarball" ] || { echo "no kernel tarball: build an image first"; exit 1; }
    name=$(basename "$tarball"); name=${name%.tar.*}
    src="output/kernel-src/$name"
    [ -d "$src" ] || { mkdir -p output/kernel-src; tar -xf "$tarball" -C output/kernel-src; }
    # A GitHub tarball unpacks to <repo>-<commit>, not to its own name.
    [ -d "$src" ] || src=$(ls -d output/kernel-src/*-"${name#linux-}" | head -1)
    {{q}}tools/kernel-config.sh {{board}} "$src"

# Boot the QEMU image in a window (`just run-qemu --cpus 4 --mem 4G`;
# `--gpu virgl`: with 3D, the UI drawn by the GPU).
run-qemu *args:
    output/qemu/images/run-qemu.sh {{args}}

# Wipe the `just run-qemu` VM's data partition (settings, Wi-Fi, apps):
# the next boot is a new box, setup first. Refused while a VM has it open.
reset-qemu:
    #!/bin/sh
    set -eu
    data=output/qemu/images/data.ext4
    [ -f "$data" ] || { echo "$data: not built yet (just image)" >&2; exit 1; }
    if find /proc/[0-9]*/fd -lname "$(realpath "$data")" 2>/dev/null | grep -q .; then
        echo "$data is in use: stop the VM first" >&2; exit 1
    fi
    size=$(stat -c %s "$data")
    rm "$data"
    truncate -s "$size" "$data"
    output/qemu/host/sbin/mkfs.ext4 -q -L data -b 4096 -O verity,quota,project "$data"
    echo "$data wiped: the next boot starts as a new box"

# Press keys in the running `just run-qemu` VM, for those the host keeps
# (volumeup, volumedown, audiomute...): QEMU qcodes, one press each.
key +qcodes:
    @for k in {{qcodes}}; do \
        printf '%s\n' '{"execute":"qmp_capabilities"}' \
            "{\"execute\":\"send-key\",\"arguments\":{\"keys\":[{\"type\":\"qcode\",\"data\":\"$k\"}]}}" \
            | socat -t1 - UNIX-CONNECT:output/qemu/images/qmp.sock | grep -q error && echo "$k: not sent" >&2; \
    done; true

# Copy the QEMU image to libvirt and define the 'matte' VM for virt-manager.
libvirt:
    tools/libvirt-install.sh

# A root shell on a development build over the network (decision 0065),
# once Settings > Diagnostics > Debug bridge is on: `just bridge connect
# 192.168.1.20`, `just bridge connect 192.168.1.20 -- dmesg`. Interactive.
[positional-arguments]
bridge *args:
    cd src && cargo run -q -p matte-bridge --bin matte-bridge -- "$@"

# Copy a development stick's logs (plugged into this PC) into shots/hw-logs/.
hw-logs:
    #!/bin/sh
    set -eu
    dev=/dev/disk/by-label/data
    [ -e "$dev" ] || { echo "no partition labelled 'data': plug the Matte stick in"; exit 1; }
    mnt=$(findmnt -n -o TARGET --source "$dev" | head -n1 || true)
    mounted_here=no
    if [ -z "$mnt" ]; then
        udisksctl mount -b "$dev" -o ro >/dev/null
        mounted_here=yes
        mnt=$(findmnt -n -o TARGET --source "$dev" | head -n1)
    fi
    [ -d "$mnt/log" ] || { echo "$mnt has no log/: not a development stick (matte.dev)?"; [ $mounted_here = no ] || udisksctl unmount -b "$dev" >/dev/null; exit 1; }
    out=shots/hw-logs/$(date +%Y%m%d-%H%M%S)
    mkdir -p "$out"
    cp -r "$mnt/log/." "$out/"
    [ $mounted_here = no ] || udisksctl unmount -b "$dev" >/dev/null
    echo "logs in $out, latest boot: $(cat "$out/latest" 2>/dev/null || echo '?')"

# Options go to the test: `just smoke --jellyfin "address user password"`.
# Boot headless, drive it with remote keys, check it, keep screenshots:
# without 3D (the CPU draws the UI), then with virgl (the GPU does).
smoke *args:
    {{q}}tools/qemu-smoke.py output/qemu/images shots/qemu {{args}}
    {{q}}tools/qemu-smoke.py output/qemu/images shots/qemu-virgl --gpu virgl {{args}}

# Options go to the test: `just efi-test intel --ovmf-code PATH`.
# Boot a UEFI board image (amd, intel, nvidia, intel-dev, ...) from an emulated USB
# stick under OVMF and check it.
efi-test board="intel" *args:
    {{q}}tools/efi-boot-test.py {{board}} shots/{{board}} {{args}}

# Development images (logs on screen and saved on the data partition):
# `just image intel-dev`, `just flash intel-dev /dev/sdX`.

# Write a board image to a disk, e.g. `just flash amd /dev/sdX`.
flash board device:
    tools/flash.sh output/{{board}}/images/disk.img {{device}}
