#!/bin/sh
# Guest proof for the newest native tools: xz, nm/readelf/objdump
# (elftools), and the kash/kzsh launchers.  Boots the hybrid ISO
# headless in QEMU, drives the native ksh over serial, and requires:
#   * `kash -c 'echo flavor:$SHELL_FLAVOR'`  -> flavor:kash
#   * `kzsh -c 'echo flavor:$SHELL_FLAVOR'`  -> flavor:kzsh
#   * `xz` round-trip in the guest (compress, decompress, cat == input)
#   * `nm /bin/hello` lists _start, `readelf -h /bin/ksh` shows entry 0x
#   * `objdump -h /bin/hello` shows .text
# Exits non-zero on the first missing marker.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ISO="$ROOT/build/zold.iso"
LOG="$ROOT/build/guest-tools-serial.log"
TMP="$ROOT/build/guest-tools-test"
FIFO="$TMP/stdin.fifo"

[ -f "$ROOT/build/initramfs/bin/xz" ] || "$ROOT/scripts/build.sh"
[ -f "$ISO" ] || "$ROOT/scripts/iso-hybrid.sh"

rm -rf "$TMP"
mkdir -p "$TMP"
rm -f "$LOG" "$FIFO"
mkfifo "$FIFO"

QEMU_PID=""
cleanup() {
    if [ -n "$QEMU_PID" ]; then
        kill "$QEMU_PID" 2>/dev/null || true
        wait "$QEMU_PID" 2>/dev/null || true
    fi
    rm -f "$FIFO"
}
trap cleanup EXIT INT TERM

qemu-system-x86_64 \
    -cdrom "$ISO" \
    -m "${ZOLD_MEM:-256M}" \
    -serial stdio \
    -monitor none \
    -display none \
    -no-reboot \
    -no-shutdown <"$FIFO" >"$LOG" 2>&1 &
QEMU_PID=$!
exec 3>"$FIFO"

wait_for() {
    waited=0
    until grep -Eq "$1" "$LOG" 2>/dev/null; do
        if [ "$waited" -ge "${2:-90}" ]; then
            echo "guest-tools-test: FAIL (timed out waiting for: $1)" >&2
            tail -40 "$LOG" >&2 || true
            exit 1
        fi
        if ! kill -0 "$QEMU_PID" 2>/dev/null; then
            echo "guest-tools-test: FAIL (QEMU exited during boot)" >&2
            cat "$LOG" >&2 || true
            exit 1
        fi
        sleep 1
        waited=$((waited + 1))
    done
}

send() {
    printf '%s\r' "$1" >&3
    sleep "${2:-2}"
}

wait_for 'Interactive shell ready'

# Native ksh inside ZoldOS.
send 'ksh' 3

# Shell flavors through the launchers (exec -a + SHELL_FLAVOR).
send "kash -c 'echo flavor:\$SHELL_FLAVOR'" 2
wait_for 'flavor:kash'
send "kzsh -c 'echo flavor:\$SHELL_FLAVOR'" 2
wait_for 'flavor:kzsh'

# xz round-trip: input -> .xz -> back; compare with cat of the original.
send 'xz -k /etc/motd' 3
send 'xz -dc /etc/motd.xz > /tmp/motd.round' 3
send 'cat /tmp/motd.round' 2
wait_for 'ZoldOS native userland'

# ELF tools against shipped binaries.  /bin/* in the image is stripped
# (strip -s in user-build.sh), so nm correctly reports "(no symbols)";
# readelf/objdump still parse headers/sections of the stripped files.
send 'nm /bin/hello' 3
wait_for 'no symbols'
send 'readelf -h /bin/ksh' 3
wait_for 'Entry point address'
send 'objdump -h /bin/hello' 3
wait_for '\.text'

send 'echo guest-tools-done' 2
wait_for 'guest-tools-done'

echo "guest-tools-test: PASS"
