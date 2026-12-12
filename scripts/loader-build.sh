#!/bin/sh
# Build the independent zold-loader and pack a raw bootable disk image.
#
# The loader is a completely separate piece of software from the kernel:
# a BIOS MBR stage 1 plus a 32-bit protected-mode stage 2 (GNU assembly,
# linked with ld.bfd -- no LLVM anywhere) that reads the kernel ELF and
# the initramfs from an IDE disk with ATA PIO, builds a Multiboot2 info
# block from the BIOS E820 map and jumps to the kernel entry point.
# GRUB is not involved.  See loader/README.md for the disk layout.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
BUILD="$ROOT/build"
LOADER_DIR="$BUILD/loader"
IMAGE="$BUILD/zold-loader.img"

"$ROOT/scripts/build.sh"

mkdir -p "$LOADER_DIR"

# Stage 1: flat 512-byte MBR sector linked at its load address 0x7C00.
as --32 -o "$LOADER_DIR/stage1.o" "$ROOT/loader/stage1.S"
ld.bfd -m elf_i386 -T "$ROOT/loader/stage1.ld" \
    -o "$LOADER_DIR/stage1.bin" "$LOADER_DIR/stage1.o"

# Stage 2: flat binary linked at 0x8000 by loader/stage2.ld.
as --32 -o "$LOADER_DIR/stage2.o" "$ROOT/loader/stage2.S"
ld.bfd -m elf_i386 --oformat binary -T "$ROOT/loader/stage2.ld" \
    -o "$LOADER_DIR/stage2.bin" "$LOADER_DIR/stage2.o"

python3 "$ROOT/loader/make_image.py" \
    "$LOADER_DIR/stage1.bin" \
    "$LOADER_DIR/stage2.bin" \
    "$BUILD/zold-kernel" \
    "$BUILD/initramfs.tar" \
    "$IMAGE"

echo "loader:   $IMAGE"
