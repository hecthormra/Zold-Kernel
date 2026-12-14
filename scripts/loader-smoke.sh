#!/bin/sh
# Boot the image produced by scripts/loader-build.sh (the independent
# zold-loader, no GRUB) in QEMU and check that the kernel boots through
# the loader hand-off, runs /etc/kinit.d scripts and reaches ring 3.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
IMAGE="$ROOT/build/zold-loader.img"
LOG="$ROOT/build/loader-serial.log"

[ -f "$IMAGE" ] || "$ROOT/scripts/loader-build.sh"

rm -f "$LOG"
set +e
timeout "${ZOLD_TIMEOUT:-25}" qemu-system-x86_64 \
    -drive "file=$IMAGE,format=raw,if=ide,index=0" \
    -boot order=c \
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

# The kernel prints `loader=<name>` from the Multiboot2 bootloader-name
# tag; ours must name zold-loader, proving GRUB was not involved.
if grep -q "loader=zold-loader" "$LOG" \
    && grep -q "\[boot\] initramfs module: phys=" "$LOG" \
    && grep -q "\[fs\] initramfs ready: .* (module)" "$LOG" \
    && grep -q "stage 4 alive" "$LOG" \
    && grep -q "\[kinit\] startup complete" "$LOG" \
    && grep -q "\[user\] hello from ring 3" "$LOG" \
    && grep -q "\[user\] all compatibility checks passed" "$LOG"; then
    echo "loader-smoke: PASS"
else
    echo "loader-smoke: FAIL" >&2
    cat "$LOG" >&2 || true
    exit 1
fi
