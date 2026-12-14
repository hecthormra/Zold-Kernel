#!/bin/sh
# Interactive serial shell smoke test.  Boots the real ISO, waits for the
# interactive prompt in the serial log (event-driven, so host load and boot
# duration do not matter), types commands over COM1 and checks the results.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ISO="$ROOT/build/zold.iso"
LOG="$ROOT/build/shell.log"
TMP="$ROOT/build/shell-smoke"
FIFO="$TMP/stdin.fifo"

[ -f "$ISO" ] || "$ROOT/scripts/iso-hybrid.sh"

rm -rf "$TMP"
mkdir -p "$TMP"
rm -f "$LOG"
mkfifo "$FIFO"

QEMU_PID=""
cleanup() {
    if [ -n "$QEMU_PID" ]; then
        kill "$QEMU_PID" 2>/dev/null || true
        wait "$QEMU_PID" 2>/dev/null || true
    fi
    rm -rf "$TMP"
}
trap cleanup EXIT INT TERM

qemu-system-x86_64 \
    -cdrom "$ISO" \
    -m "${ZOLD_MEM:-256M}" \
    -serial stdio \
    -monitor none \
    -display none \
    -no-reboot \
    -no-shutdown < "$FIFO" >"$LOG" 2>&1 &
QEMU_PID=$!

# Open the FIFO for writing (blocks until QEMU holds the read end open).
exec 3> "$FIFO"

# Wait until the interactive shell is actually accepting commands; bytes
# typed earlier can be consumed by whatever reads stdin during boot.
READY_TIMEOUT="${ZOLD_READY_TIMEOUT:-90}"
elapsed=0
until grep -q "Interactive shell ready" "$LOG" 2>/dev/null; do
    if [ "$elapsed" -ge "$READY_TIMEOUT" ]; then
        echo "shell-smoke: FAIL (shell never became ready)" >&2
        sed -n '/stage 1 alive/,$p' "$LOG" >&2 || true
        exit 1
    fi
    if ! kill -0 "$QEMU_PID" 2>/dev/null; then
        echo "shell-smoke: FAIL (QEMU exited before the shell became ready)" >&2
        cat "$LOG" >&2 || true
        exit 1
    fi
    sleep 1
    elapsed=$((elapsed + 1))
done

send() {
    # $1 = command text, $2 = settle seconds for the guest to run it
    printf '%s\r' "$1" >&3
    sleep "${2:-2}"
}

wait_for_log() {
    # $1 = extended regex, $2 = timeout seconds
    waited=0
    until grep -Eq "$1" "$LOG" 2>/dev/null; do
        if [ "$waited" -ge "$2" ]; then
            return 1
        fi
        sleep 1
        waited=$((waited + 1))
    done
}

send 'test' 3
send 'echo zold-shell-marker' 2
send 'uptime' 2
send 'run /bin/uptime' 2
send 'run /bin/ps' 2
send 'run /bin/df' 2
send 'run /bin/stty -a' 2
send 'ls /bin' 2
send 'cat /etc/motd' 2
send 'run /bin/hello' 3
send 'run /bin/ztest' 1
if ! wait_for_log 'ztest: (all native cases passed|FAIL)' 240; then
    echo "shell-smoke: FAIL (ztest did not finish)" >&2
    sed -n '/Interactive shell/,$p' "$LOG" >&2 || true
    exit 1
fi
send 'ksh' 3
send 'echo from-ksh' 2
send 'echo pipe-works | cat' 3
send 'cat /bin/ksh | true' 8
send 'echo pipeline-returned' 1
if ! wait_for_log 'pipeline-returned' 30; then
    echo "shell-smoke: FAIL (pipeline did not return to the prompt)" >&2
    sed -n '/Interactive shell/,$p' "$LOG" >&2 || true
    exit 1
fi
send 'mkdir -p /tmp/smoke' 2
send 'echo persisted-root > /tmp/smoke/out.txt' 2
send 'cat /tmp/smoke/out.txt' 2
send 'id' 2
send 'chown 1000:1000 /tmp/smoke/out.txt' 2
send 'chmod 600 /tmp/smoke/out.txt' 2
send 'grep -c persisted-root /tmp/smoke/out.txt' 2
send 'sed s/persisted/changed/ /tmp/smoke/out.txt' 2
send 'tar -cf /tmp/smoke/a.tar /tmp/smoke/out.txt' 2
send 'tar -tf /tmp/smoke/a.tar' 2
send 'echo tar-listed' 1
if ! wait_for_log 'tar-listed' 30; then
    echo "shell-smoke: FAIL (tar listing did not return to the prompt)" >&2
    sed -n '/Interactive shell/,$p' "$LOG" >&2 || true
    exit 1
fi
send 'wc -l /etc/motd' 2
send 'uname -r' 2
send 'if test -f /tmp/smoke/out.txt; then echo test-ok; fi' 2
send 'rm /tmp/smoke/out.txt' 2
send 'rm /tmp/smoke/a.tar' 2
send 'rm /tmp/smoke' 2
send 'kpkg list' 10
send 'exit' 2
send 'halt' 2

# Give halt a moment to print, then stop QEMU (it uses -no-shutdown).
sleep 2
kill "$QEMU_PID" 2>/dev/null || true
wait "$QEMU_PID" 2>/dev/null || true
QEMU_PID=""
exec 3>&-
trap - EXIT INT TERM
rm -rf "$TMP"

if grep -q "zold-shell-marker" "$LOG" \
    && grep -q "all 5 self-tests passed" "$LOG" \
    && grep -q "\[boot\] initramfs module: phys=" "$LOG" \
    && grep -q "\[fs\] initramfs ready: .* (module)" "$LOG" \
    && grep -q "stage 4 alive" "$LOG" \
    && grep -q "\[user\] hello from ring 3" "$LOG" \
    && grep -q "\[user\] all compatibility checks passed" "$LOG" \
    && grep -q "\[shell\] /bin/hello exited with status 0" "$LOG" \
    && grep -q "ztest: all native cases passed" "$LOG" \
    && grep -q "ztest: PASS open-close-100k" "$LOG" \
    && grep -q "ztest: PASS double-fork-wait" "$LOG" \
    && grep -q "ztest: PASS credentials" "$LOG" \
    && grep -q "uid=0(root) gid=0(root)" "$LOG" \
    && grep -q "from-ksh" "$LOG" \
    && grep -q "pipe-works" "$LOG" \
    && grep -q "pipeline-returned" "$LOG" \
    && grep -q "persisted-root" "$LOG" \
    && grep -q "\[ufs\] self-test passed" "$LOG" \
    && grep -q "changed-root" "$LOG" \
    && grep -q "^tmp/smoke/out.txt" "$LOG" \
    && grep -q "tar-listed" "$LOG" \
    && ! grep -q "tar: truncated archive" "$LOG" \
    && grep -q "1 /etc/motd" "$LOG" \
    && grep -q "test-ok" "$LOG" \
    && grep -q "^0\.2\.0" "$LOG" \
    && grep -q "^up [0-9][0-9.]* seconds" "$LOG" \
    && grep -q "PID TTY          STAT TIME COMMAND" "$LOG" \
    && grep -q "^zoldufs2" "$LOG" \
    && grep -q "speed 38400 baud" "$LOG" \
    && grep -q "rust-minimal" "$LOG" \
    && grep -q "\[shell\] /bin/ksh exited with status 0" "$LOG" \
    && grep -q "\[shell\] halting" "$LOG"; then
    echo "shell-smoke: PASS"
else
    echo "shell-smoke: FAIL" >&2
    sed -n '/Interactive shell/,$p' "$LOG" >&2 || true
    exit 1
fi
