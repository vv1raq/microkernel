#!/bin/sh
# Build a GPT disk image with one EXT2 partition named "rootfs".
# Requirements: sgdisk (gdisk), mke2fs (e2fsprogs), debugfs.
set -eu

DIR=${1:-rootfs}
OUT=${2:-rootfs.img}
PART=${3:-rootfs-part.img}
SIZE_MIB=${4:-256}

if [ ! -d "$DIR" ]; then
    echo "mkrootfs: missing directory $DIR"
    exit 1
fi

rm -f "$PART" "$OUT"
truncate -s "${SIZE_MIB}M" "$PART"
# -d copies the rootfs tree, -F forces a fresh filesystem, 4K blocks.
mke2fs -q -t ext2 -b 4096 -F -d "$DIR" "$PART"

# 1 MiB alignment; partition 1 spans the whole filesystem image.
SECTORS=$(( SIZE_MIB * 2048 ))
truncate -s "$(( SIZE_MIB + 2 ))M" "$OUT"
sgdisk -n "1:2048:$(( SECTORS + 2047 ))" -c "1:rootfs" -t "1:8300" "$OUT" >/dev/null
dd if="$PART" of="$OUT" bs=512 seek=2048 conv=notrunc status=none

echo "mkrootfs: $OUT ready (partition rootfs, EXT2, ${SIZE_MIB} MiB)"
