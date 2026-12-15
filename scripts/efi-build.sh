#!/bin/sh
# Build zold-loader-efi (UEFI bootloader) and the FAT boot image (ESP).
#
# The loader is a freestanding Rust program linked as ELF with GNU ld.bfd
# (no LLVM) and converted to a PE32+ EFI application with objcopy, which is
# the same trick validated under OVMF during development.  The ESP image
# (build/esp.img) is a FAT16 volume written by scripts/make-esp.py:
#   \EFI\BOOT\BOOTX64.EFI   zold-loader-efi
#   \ZOLDKERN.ELF           the kernel ELF (also found as \zold-kernel)
#   \INITRD.TAR             the initramfs archive
# It is used both as a standalone GPT ESP payload and as the El Torito EFI
# boot image of the hybrid ISO (scripts/iso-hybrid.sh).
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
BUILD="$ROOT/build"
LOADER_SRC="$ROOT/loader-efi/src/main.rs"
LOADER_LD="$ROOT/loader-efi/link.ld"

"$ROOT/scripts/build.sh"

mkdir -p "$BUILD/esp-staging/EFI/BOOT"

echo "efi-loader: rustc -> ELF -> PE"
rustc --target x86_64-unknown-linux-gnu \
    -C panic=abort \
    -C relocation-model=static \
    -C code-model=small \
    -C linker=ld.bfd \
    -C link-arg=-T"$LOADER_LD" \
    -C link-arg=-static \
    -C link-arg=-no-pie \
    -O \
    -o "$BUILD/zold-loader-efi.elf" \
    "$LOADER_SRC"

objcopy -O pei-x86-64 --subsystem 10 --image-base 0x400000 \
    --strip-debug --strip-unneeded \
    -R .comment -R .note.gnu.property \
    "$BUILD/zold-loader-efi.elf" "$BUILD/zold-loader-efi.efi"

cp "$BUILD/zold-loader-efi.efi" "$BUILD/esp-staging/EFI/BOOT/BOOTX64.EFI"
cp "$BUILD/zold-kernel" "$BUILD/esp-staging/ZOLDKERN.ELF"
cp "$BUILD/initramfs.tar" "$BUILD/esp-staging/INITRD.TAR"
# Friendly long-named copies for the BIOS ISO tree are handled by iso.sh;
# on FAT these are found through 8.3 aliases where the firmware supports
# LFN.  The loader tries both name sets explicitly.

# 16 MiB keeps the ESP in FAT16 range (8167 clusters @ 2 KiB/cluster) and,
# crucially, fits the El Torito boot-image load-size field (u16 sectors):
# 16 MiB = 32768 sectors (ok), 32 MiB = 65536 wraps to 0 and OVMF rejects
# the entry before BOOTX64.EFI runs.  The GPT pendrive image wraps the same ESP.
python3 "$ROOT/scripts/make-esp.py" "$BUILD/esp-staging" "$BUILD/esp.img" 16

# In-guest installer payloads (stage1/stage2 hybrid variants + BOOTX64.EFI).
# Generated here because efi-build already owns the PE conversion; the
# stage binaries come from the canonical loader sources.
python3 "$ROOT/scripts/make-install-payloads.py" "$BUILD/install-payloads"

echo "efi-loader: $BUILD/zold-loader-efi.efi"
echo "esp:        $BUILD/esp.img"
