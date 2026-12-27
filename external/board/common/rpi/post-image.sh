#!/bin/sh
# The Raspberry Pis' boot partition and disk (decision 0054), for
# board/<board>/post-image.sh:
#
#   common/rpi/post-image.sh <board> "<overlay.dtbo>..." <device tree>...
#
# The boot partition holds the firmware, common.txt (board/<board>/
# config.txt: the settings), config.txt (written here, later by
# matte-updated: `include common.txt` and `os_prefix=a/`), and each
# system's boot files in its folder: a/Image, a/*.dtb, a/overlays/,
# a/cmdline.txt. tryboot.txt, written by matte-updated, names b/ for one
# boot.
#
# cmdline.txt is the kernel's built-in command line (CONFIG_CMDLINE, which
# names slot A) with the slot's root and name in place of slot A's, and
# cgroup_enable=memory after what the firmware puts first
# (cgroup_disable=memory would break the app sandbox's limits).
#
# kernel.tar is the same folder with @ROOT@ in cmdline.txt: the kernel
# layer of a system update, which matte-updated unpacks into a/ or b/.
set -eu
BINARIES_DIR="${BINARIES_DIR:?}"
BOARD="$1"; OVERLAYS="$2"; shift 2

if [ ! -f "$BINARIES_DIR/data.ext4" ]; then
    dd if=/dev/zero of="$BINARIES_DIR/data.ext4" bs=1M count=256 status=none
    "$HOST_DIR/sbin/mkfs.ext4" -q -L data -b 4096 -O verity,quota,project "$BINARIES_DIR/data.ext4"
fi

# The kernel's built-in command line, from the kernel that was built.
CMDLINE=""
for c in "$BUILD_DIR"/linux-*/.config; do
    [ -f "$c" ] || continue
    l=$(sed -n 's/^CONFIG_CMDLINE="\(.*\)"$/\1/p' "$c")
    [ -n "$l" ] && CMDLINE="$l"
done
test -n "$CMDLINE"
TEMPLATE=$(printf '%s\n' "$CMDLINE" | sed -e 's/root=[^ ]*//' -e 's/matte\.slot=[^ ]*//' -e 's/  */ /g' -e 's/^ //' -e 's/ $//')
TEMPLATE="@ROOT@ $TEMPLATE cgroup_enable=memory"
case "$BOARD" in
    rpi3) ROOT_A="root=PARTUUID=7476f533-02 matte.slot=a" ;;
    *)    ROOT_A="root=PARTLABEL=system_a matte.slot=a" ;;
esac

SLOT="$BINARIES_DIR/boot-slot"
rm -rf "$SLOT"
mkdir -p "$SLOT/overlays"
cp "$BINARIES_DIR/Image" "$SLOT/Image"
for dtb in "$@"; do
    cp "$BINARIES_DIR/$dtb" "$SLOT/$dtb"
done
for overlay in $OVERLAYS; do
    cp "$BINARIES_DIR/$overlay" "$SLOT/overlays/$overlay"
done
# The firmware loads overlays from the os_prefix folder (a/overlays/) only
# if a README is there; without it, it looks in /overlays/ and the display
# overlay is silently skipped: no KMS, a black screen.
printf '%s\n' "Overlays of this system (os_prefix): the firmware reads them from here because this file exists." \
    > "$SLOT/overlays/README"
printf '%s\n' "$TEMPLATE" > "$SLOT/cmdline.txt"
tar -C "$SLOT" --owner=0 --group=0 --numeric-owner --sort=name --mtime=@0 \
    -cf "$BINARIES_DIR/kernel.tar" .
printf '%s\n' "$TEMPLATE" | sed "s|@ROOT@|$ROOT_A|" > "$BINARIES_DIR/cmdline-a.txt"

cat > "$BINARIES_DIR/config-a.txt" <<CONFIG
# Written by matte-updated: the system that starts (decision 0054).
# The settings are in common.txt; the kernel, device trees, overlays
# and cmdline.txt in a/.
include common.txt
os_prefix=a/
CONFIG

# Post-image scripts run from Buildroot's top directory.
exec support/scripts/genimage.sh -c "$BR2_EXTERNAL_MATTE_PATH/board/$BOARD/genimage.cfg"
