#!/bin/sh
# Run the hybrid BIOS+UEFI ISO in QEMU under OVMF (display optional).
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ISO="$ROOT/build/zold.iso"
TMP="$ROOT/build/uefi-run"
DISPLAY_MODE="none"
if [ "${1:-}" = "--gui" ]; then
    DISPLAY_MODE="gtk"
fi

[ -f "$ISO" ] || "$ROOT/scripts/iso-hybrid.sh"

CODE=/usr/share/qemu/edk2-x86_64-code.fd
if [ ! -f "$CODE" ]; then
    CODE=/usr/share/OVMF/OVMF_CODE.fd
fi
VARS_SRC=/usr/share/qemu/edk2-i386-vars.fd
if [ ! -f "$VARS_SRC" ]; then
    VARS_SRC=/usr/share/OVMF/OVMF_VARS.fd
fi
mkdir -p "$TMP"
[ -f "$TMP/vars.fd" ] || cp "$VARS_SRC" "$TMP/vars.fd"

exec qemu-system-x86_64 \
    -drive "if=pflash,unit=0,format=raw,readonly=on,file=$CODE" \
    -drive "if=pflash,unit=1,format=raw,file=$TMP/vars.fd" \
    -cdrom "$ISO" \
    -boot order=d \
    -m "${ZOLD_MEM:-256M}" \
    -serial stdio \
    -monitor none \
    -display "$DISPLAY_MODE" \
    -no-reboot \
    -no-shutdown
