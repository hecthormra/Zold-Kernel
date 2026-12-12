#!/bin/sh
# Run the kernel in QEMU, serial console attached to the terminal.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ISO="$ROOT/build/zold.iso"
DISPLAY_MODE="none"
if [ "${1:-}" = "--gui" ]; then
    DISPLAY_MODE="gtk"
fi

[ -f "$ISO" ] || "$ROOT/scripts/iso.sh"

exec qemu-system-x86_64 \
    -cdrom "$ISO" \
    -m "${ZOLD_MEM:-256M}" \
    -serial stdio \
    -monitor none \
    -display "$DISPLAY_MODE" \
    -no-reboot \
    -no-shutdown
