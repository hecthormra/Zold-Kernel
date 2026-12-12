#!/bin/sh
# USB HID smoke test.
#
# Boots the hybrid ISO under UEFI/OVMF with a UHCI controller, a USB keyboard
# on root port 1 and a USB mouse on root port 2, then injects real input
# events through QMP and checks that the kernel's USB driver (not the legacy
# PS/2 path) received them.
#
# The devices are attached directly to ports 1 and 2 on purpose: when QEMU
# auto-inserts a hub for two USB HID devices, the mouse shows up at 2.1 and the
# test no longer exercises the flat topology the driver implements.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ISO="$ROOT/build/zold.iso"
TMP="$ROOT/build/usb"
LOG="$TMP/serial.log"
QMP="$TMP/qmp.sock"

find_first() {
    for candidate in "$@"; do
        if [ -f "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

CODE=$(find_first \
    /usr/share/qemu/edk2-x86_64-code.fd \
    /usr/share/OVMF/OVMF_CODE.fd \
    /usr/share/OVMF/OVMF_CODE_4M.fd \
    /usr/share/edk2/x86_64/OVMF_CODE.fd) || {
    echo "usb-smoke: SKIP (no OVMF/EDK2 x86_64 firmware found)" >&2
    exit 0
}
VARS_SRC=$(find_first \
    /usr/share/qemu/edk2-i386-vars.fd \
    /usr/share/OVMF/OVMF_VARS.fd \
    /usr/share/OVMF/OVMF_VARS_4M.fd \
    /usr/share/edk2/x86_64/OVMF_VARS.fd) || {
    echo "usb-smoke: SKIP (no OVMF/EDK2 vars template found)" >&2
    exit 0
}

if ! command -v python3 >/dev/null 2>&1; then
    echo "usb-smoke: SKIP (python3 not available for the QMP driver)" >&2
    exit 0
fi

[ -f "$ISO" ] || "$ROOT/scripts/iso-hybrid.sh"

rm -rf "$TMP"
mkdir -p "$TMP"
cp "$VARS_SRC" "$TMP/vars.fd"

QEMU_PID=""
cleanup() {
    if [ -n "$QEMU_PID" ]; then
        kill "$QEMU_PID" 2>/dev/null || true
        wait "$QEMU_PID" 2>/dev/null || true
    fi
}
trap cleanup EXIT INT TERM

qemu-system-x86_64 \
    -drive "if=pflash,unit=0,format=raw,readonly=on,file=$CODE" \
    -drive "if=pflash,unit=1,format=raw,file=$TMP/vars.fd" \
    -cdrom "$ISO" \
    -boot order=d \
    -m "${ZOLD_MEM:-256M}" \
    -usb \
    -device usb-kbd,port=1 \
    -device usb-mouse,port=2 \
    -serial "file:$LOG" \
    -monitor none \
    -display none \
    -no-reboot \
    -no-shutdown \
    -qmp "unix:$QMP,server=on,wait=off" &
QEMU_PID=$!

set +e
python3 "$ROOT/scripts/usb-qmp.py" "$LOG" "$QMP" "${ZOLD_USB_BOOT_TIMEOUT:-45}"
status=$?
set -e

if [ "$status" -ne 0 ]; then
    echo "usb-smoke: FAIL" >&2
    tail -n 60 "$LOG" >&2 2>/dev/null || true
    exit 1
fi
exit 0
