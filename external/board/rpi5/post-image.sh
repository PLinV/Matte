#!/bin/sh
# Raspberry Pi 5: the boot partition (common.txt, config.txt, slot A's
# folder; the firmware is in the EEPROM), two squashfs roots and the ext4
# data partition, assembled by genimage into disk.img
# (board/rpi5/genimage.cfg).
#
# bcm2712d0.dtbo: the firmware applies it by itself on the D0 stepping (seen
# on a Pi 5 Rev 1.1), over bcm2712-rpi-5-b.dtb. Without it the kernel sets
# pins through registers that stepping lacks, and panics (SError) before
# anything is on screen.
exec "$BR2_EXTERNAL_MATTE_PATH/board/common/rpi/post-image.sh" rpi5 \
    "vc4-kms-v3d-pi5.dtbo bcm2712d0.dtbo" \
    bcm2712-rpi-5-b.dtb bcm2712d0-rpi-5-b.dtb bcm2712-rpi-500.dtb \
    bcm2712-rpi-cm5-cm5io.dtb bcm2712-rpi-cm5l-cm5io.dtb
