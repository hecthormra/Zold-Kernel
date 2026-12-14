#!/bin/sh
# Headless boot smoke test.  Really boots QEMU and checks the serial log for
# the expected banner; it does not fabricate a result.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ISO="$ROOT/build/zold.iso"
LOG="$ROOT/build/serial.log"

[ -f "$ISO" ] || "$ROOT/scripts/iso.sh"

rm -f "$LOG"
set +e
timeout "${ZOLD_TIMEOUT:-15}" qemu-system-x86_64 \
    -cdrom "$ISO" \
    -m "${ZOLD_MEM:-256M}" \
    -serial "file:$LOG" \
    -monitor none \
    -display none \
    -no-reboot \
    -no-shutdown
status=$?
set -e

if [ "$status" -ne 0 ] && [ "$status" -ne 124 ]; then
    echo "qemu exited unexpectedly with status $status" >&2
    cat "$LOG" >&2 || true
    exit 1
fi

if grep -qE '\[boot\] stage [0-9]+ alive' "$LOG" \
    && grep -q "\[boot\] initramfs module: phys=" "$LOG" \
    && grep -q "\[fs\] initramfs ready: .* (module)" "$LOG" \
    && grep -q "\[compat\] linux x86_64 syscall ABI ready" "$LOG" \
    && grep -q "\[user\] all compatibility checks passed" "$LOG"; then
    echo "smoke: PASS"
    cat "$LOG"
else
    echo "smoke: FAIL (expected banner not found)" >&2
    cat "$LOG" >&2 || true
    exit 1
fi
