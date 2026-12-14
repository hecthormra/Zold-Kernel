#!/bin/sh
# Create the BIOS-only GRUB Multiboot2 ISO (build/zold-bios.iso).
# The hybrid ISO (scripts/iso-hybrid.sh) reuses this file's El Torito BIOS
# image, so this path stays a first-class, independently bootable artifact.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ISO_DIR="$ROOT/build/iso-bios"
ISO="$ROOT/build/zold-bios.iso"

"$ROOT/scripts/build.sh"

mkdir -p "$ISO_DIR/boot/grub"
cp "$ROOT/boot/grub/grub.cfg" "$ISO_DIR/boot/grub/grub.cfg"
cp "$ROOT/build/zold-kernel" "$ISO_DIR/boot/zold-kernel"
cp "$ROOT/build/initramfs.tar" "$ISO_DIR/boot/initramfs.tar"

grub-mkrescue -o "$ISO" "$ISO_DIR" >/dev/null
echo "iso-bios: $ISO"
