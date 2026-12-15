#!/bin/sh
# Tests for the native ksh (user/src/bin/ksh.rs).
#
# Host part: runs the exact ksh binary that ships in the image
# (build/initramfs/bin/ksh) with a clean environment and checks fd
# duplication (`>&2`, `2>&1`), long if/for blocks (token limit), the
# shell-variable limit error, and `kpkg build` executed under ksh.
#
# Guest part (--guest, default on): boots the ISO headless in QEMU and
# drives the bootstrap shell over the serial console, running the same
# redirection checks plus a real `kpkg build` inside ZoldOS.
#
# Previously failing cases covered here:
#   * `>&2` / `2>&1` were cut at the `&` by parse_simple_pipeline, so
#     `kpkg build` (whose recipes echo errors with `>&2`) failed under ksh
#     while working under sh.
#   * 160-token limit silently truncated big if/for blocks
#     ("if without fi").
#   * Variable table overflow dropped names with no message at all.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
KSH="$ROOT/build/initramfs/bin/ksh"
ISO="$ROOT/build/zold.iso"
LOG="$ROOT/build/ksh-serial.log"
TMP="$ROOT/build/ksh-test"
FIFO="$TMP/stdin.fifo"

GUEST=1
case "${1:-}" in
    --no-guest) GUEST=0 ;;
    --guest) GUEST=1 ;;
    "") ;;
    *) echo "usage: $0 [--guest|--no-guest]" >&2; exit 2 ;;
esac

[ -x "$KSH" ] || "$ROOT/scripts/build.sh"
KSH=$(CDPATH= cd -- "$(dirname -- "$KSH")" && pwd)/$(basename -- "$KSH")

# Clean environment: the dev-container env has >64 entries and would trip
# the (expected) variable-limit warning on every invocation.
run_ksh() {
    env -i PATH=/usr/bin:/bin HOME="$TMP" TMPDIR="$TMP" TERM=dumb "$KSH" "$@"
}

rm -rf "$TMP"
mkdir -p "$TMP/empty"

pass=0
check() {
    # $1 = description, $2 = status (0 = pass)
    if [ "$2" -eq 0 ]; then
        echo "ok   - $1"
        pass=$((pass + 1))
    else
        echo "FAIL - $1" >&2
        exit 1
    fi
}

# ---------------------------------------------------------------------------
# 1. `>&2`: stdout redirected to stderr
# ---------------------------------------------------------------------------
run_ksh -c 'echo to-stderr >&2' >"$TMP/out" 2>"$TMP/err" || true
[ ! -s "$TMP/out" ] && grep -qx 'to-stderr' "$TMP/err"
check "echo >&2 writes to stderr only" $?

# ---------------------------------------------------------------------------
# 2. `2>&1`: stderr merged into stdout
# ---------------------------------------------------------------------------
run_ksh -c 'cat /nonexistent-zold-ksh-test 2>&1' >"$TMP/out" 2>"$TMP/err" || true
grep -q 'nonexistent-zold-ksh-test' "$TMP/out" && [ ! -s "$TMP/err" ]
check "cat 2>&1 merges stderr into stdout" $?

# ---------------------------------------------------------------------------
# 3. `2>/dev/null`: stderr suppressed (sanity: plain path redirect)
# ---------------------------------------------------------------------------
run_ksh -c 'cat /nonexistent-zold-ksh-test 2>/dev/null' >"$TMP/out" 2>"$TMP/err" || true
[ ! -s "$TMP/out" ] && [ ! -s "$TMP/err" ]
check "cat 2>/dev/null suppresses stderr" $?

# ---------------------------------------------------------------------------
# 4. `>&fd` after a pipeline stage and before a pipe (parser must not cut)
# ---------------------------------------------------------------------------
run_ksh -c 'echo piped 2>&1 | cat' >"$TMP/out" 2>"$TMP/err" || true
grep -qx 'piped' "$TMP/out"
check "redirection inside a pipeline stage" $?

# ---------------------------------------------------------------------------
# 5. Long if block: 200 echo lines inside `if ... fi` (~600 tokens).
#    The old 160-token lexer truncated this to "if without fi".
# ---------------------------------------------------------------------------
{
    echo 'if true; then'
    i=1
    while [ "$i" -le 200 ]; do echo "echo line$i"; i=$((i + 1)); done
    echo 'fi'
    echo 'echo if-done'
} >"$TMP/long-if.sh"
run_ksh "$TMP/long-if.sh" >"$TMP/out" 2>"$TMP/err" || true
[ "$(grep -c '^line' "$TMP/out")" -eq 200 ] && grep -qx 'if-done' "$TMP/out" \
    && ! grep -q 'without fi' "$TMP/err"
check "long if block (200 lines) executes fully" $?

# ---------------------------------------------------------------------------
# 6. Long for block: 150 echo lines inside `for ... done`
# ---------------------------------------------------------------------------
{
    echo 'for v in a b c; do'
    i=1
    while [ "$i" -le 150 ]; do echo "echo body$i"; i=$((i + 1)); done
    echo 'done'
    echo 'echo for-done'
} >"$TMP/long-for.sh"
run_ksh "$TMP/long-for.sh" >"$TMP/out" 2>"$TMP/err" || true
[ "$(grep -c '^body' "$TMP/out")" -eq 450 ] && grep -qx 'for-done' "$TMP/out" \
    && ! grep -q 'syntax error' "$TMP/err"
check "long for block (150 lines x 3) executes fully" $?

# ---------------------------------------------------------------------------
# 7. Token overflow is an explicit error, not a silent truncation.
#    1200 echo lines is ~3600 tokens, beyond MAX_TOKENS=1024.
# ---------------------------------------------------------------------------
{
    echo 'if true; then'
    i=1
    while [ "$i" -le 1200 ]; do echo "echo overflow$i"; i=$((i + 1)); done
    echo 'fi'
} >"$TMP/overflow.sh"
# Sourcing runs the block through execute_text, i.e. the same lexer path;
# 1200 short echo lines is ~20 KiB, beyond MAX_COMMAND, so also assert the
# size guard fires instead of a misleading downstream syntax error.
run_ksh "$TMP/overflow.sh" >"$TMP/out" 2>"$TMP/err" || true
{ grep -Eq 'too many tokens|command too long' "$TMP/err"; } \
    && ! grep -q 'if without fi' "$TMP/err"
check "token/command overflow reports error (no silent truncation)" $?

# ---------------------------------------------------------------------------
# 8. Shell-variable limit: 80 variables in a script must produce the
#    explicit warning instead of silently dropping names.
# ---------------------------------------------------------------------------
{
    i=1
    while [ "$i" -le 80 ]; do echo "VTEST_$i=value$i"; i=$((i + 1)); done
    echo 'echo vars-set-done'
} >"$TMP/vars.sh"
run_ksh "$TMP/vars.sh" >"$TMP/out" 2>"$TMP/err" || true
grep -q 'too many shell variables (limit 64)' "$TMP/err" \
    && grep -q 'vars-set-done' "$TMP/out"
check "variable table overflow warns explicitly" $?

# ---------------------------------------------------------------------------
# 9. kpkg build under ksh (the original failure):
#    `kpkg build hello` with KPKG_SHELL=ksh.  Recipe build.sh/package.sh
#    use `cat` instead of `cp` because the image has no /bin/cp yet.
# ---------------------------------------------------------------------------
mkdir -p "$TMP/repo/hello/src"
printf 'hello-from-source\n' >"$TMP/repo/hello/src/message.txt"
cat >"$TMP/repo/hello/recipe.sh" <<'EOF'
pkgname=hello-fixture
pkgver=1.0
pkgdesc="Fixture package built from a local source tree"
arch=x86_64
source=
depends=
EOF
cat >"$TMP/repo/hello/build.sh" <<'EOF'
#!/bin/ksh
# cat via a temp file + mv-free copy: the shell creates the target with
# mode 000 (zoldrt open_write passes mode 0), so chmod it writable first.
cat "$srcdir/message.txt" >"$builddir/message.txt.tmp"
chmod 644 "$builddir/message.txt.tmp" 2>/dev/null || true
cat "$builddir/message.txt.tmp" >"$builddir/message.txt"
chmod 644 "$builddir/message.txt" 2>/dev/null || true
EOF
cat >"$TMP/repo/hello/package.sh" <<'EOF'
#!/bin/ksh
mkdir -p "$pkgdir/usr/share/hello"
cat "$builddir/message.txt" >"$pkgdir/usr/share/hello/message.txt.tmp"
chmod 644 "$pkgdir/usr/share/hello/message.txt.tmp" 2>/dev/null || true
cat "$pkgdir/usr/share/hello/message.txt.tmp" >"$pkgdir/usr/share/hello/message.txt"
chmod 644 "$pkgdir/usr/share/hello/message.txt" 2>/dev/null || true
EOF
chmod +x "$TMP/repo/hello/build.sh" "$TMP/repo/hello/package.sh"

env -i PATH=/usr/bin:/bin HOME="$TMP" TERM=dumb \
    KPKG_REPO="$TMP/repo" KPKG_PREFIX="$TMP/prefix" \
    KPKG_WORK="$TMP/work" KPKG_CACHE="$TMP/cache" \
    KPKG_SHELL="$KSH" \
    "$KSH" "$ROOT/kports/kpkg/kpkg" build hello >"$TMP/out" 2>"$TMP/err" \
    && grep -qx 'hello-from-source' \
        "$TMP/work/hello-fixture-1.0/package/usr/share/hello/message.txt"
check "kpkg build hello runs under ksh" $?

# kpkg's own usage errors go to stderr via >&2; under ksh they must land
# on stderr (this is the exact construct that used to break).
env -i PATH=/usr/bin:/bin HOME="$TMP" TERM=dumb \
    KPKG_REPO="$TMP/repo" KPKG_PREFIX="$TMP/prefix" \
    KPKG_WORK="$TMP/work" KPKG_CACHE="$TMP/cache" \
    KPKG_SHELL="$KSH" \
    "$KSH" "$ROOT/kports/kpkg/kpkg" frobnicate >"$TMP/out" 2>"$TMP/err" \
    && false || true
grep -q 'unknown command' "$TMP/err" && [ ! -s "$TMP/out" ]
check "kpkg usage error reaches stderr via >&2" $?

echo "ksh-test (host): $pass checks passed"

# ---------------------------------------------------------------------------
# Guest part: boot the ISO headless and drive ksh over the serial console.
# ---------------------------------------------------------------------------
if [ "$GUEST" -eq 1 ]; then
    [ -f "$ISO" ] || "$ROOT/scripts/iso-hybrid.sh"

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

    guest_wait_ready() {
        waited=0
        until grep -q 'Interactive shell ready' "$LOG" 2>/dev/null; do
            if [ "$waited" -ge 90 ]; then
                echo "ksh-test: FAIL (guest shell never became ready)" >&2
                sed -n '/stage 1 alive/,$p' "$LOG" >&2 || true
                exit 1
            fi
            if ! kill -0 "$QEMU_PID" 2>/dev/null; then
                echo "ksh-test: FAIL (QEMU exited during boot)" >&2
                cat "$LOG" >&2 || true
                exit 1
            fi
            sleep 1
            waited=$((waited + 1))
        done
    }

    guest_send() {
        printf '%s\r' "$1" >&3
        sleep "${2:-2}"
    }

    # Send one line and wait until the guest shell has consumed it (prompt
    # or continuation marker), so fast input never overtakes a long-running
    # command such as `kpkg build`.
    guest_send_wait() {
        before=$(grep -c '> ' "$LOG" 2>/dev/null || echo 0)
        guest_send "$1" "${2:-1}"
        waited=0
        until [ "$(grep -c '> ' "$LOG" 2>/dev/null || echo 0)" -gt "$before" ]; do
            if [ "$waited" -ge 30 ]; then
                echo "ksh-test: FAIL (guest did not consume: $1)" >&2
                sed -n '/Interactive shell/,$p' "$LOG" >&2 || true
                exit 1
            fi
            sleep 1
            waited=$((waited + 1))
        done
    }

    guest_wait_for() {
        # $1 = extended regex, $2 = timeout seconds
        waited=0
        until grep -Eq "$1" "$LOG" 2>/dev/null; do
            if [ "$waited" -ge "${2:-30}" ]; then
                echo "ksh-test: FAIL (timed out waiting for: $1)" >&2
                sed -n '/Interactive shell/,$p' "$LOG" >&2 || true
                exit 1
            fi
            sleep 1
            waited=$((waited + 1))
        done
    }

    guest_wait_ready

    # Enter the native ksh and exercise the fixed paths in the guest.
    guest_send 'ksh' 3
    guest_send 'echo guest-stderr >&2' 3
    guest_send 'cat /nonexistent-zold-ksh-test 2>&1' 3
    guest_send 'cat /nonexistent-zold-ksh-test 2>/dev/null; echo suppressed-ok' 3

    # A 60-line if block typed over the serial link (~180 tokens): beyond
    # the old limit, well within the new one.
    guest_send 'if true; then' 1
    i=1
    while [ "$i" -le 60 ]; do guest_send "echo if-line$i" 0; i=$((i + 1)); done
    guest_send 'fi' 1
    guest_send 'echo if-guest-done' 3

    # Real `kpkg build` inside ZoldOS, under ksh (KPKG_SHELL default).
    guest_send 'mkdir -p /tmp/kshfix/src /tmp/kshfix/work /tmp/kshfix/prefix /tmp/kshfix/cache' 3
    guest_send 'echo guest-payload > /tmp/kshfix/src/message.txt' 2
    guest_send 'echo pkgname=hello-fix > /tmp/kshfix/recipe.sh' 2
    guest_send 'echo pkgver=1.0 >> /tmp/kshfix/recipe.sh' 2
    guest_send 'echo arch=x86_64 >> /tmp/kshfix/recipe.sh' 2
    guest_send 'echo source= >> /tmp/kshfix/recipe.sh' 2
    guest_send 'echo depends= >> /tmp/kshfix/recipe.sh' 2
    guest_send 'echo pkgdesc=guest-fixture >> /tmp/kshfix/recipe.sh' 2
    # Write the fixture scripts with single-quoted payloads: the guest ksh
    # must store `$srcdir`, `$builddir`, ... literally for kpkg to expand
    # later, and must not apply the payload's own `>`/`>>` to the echo.
    guest_send "echo '#!/bin/ksh' > /tmp/kshfix/build.sh" 1
    guest_send "echo 'cat \$srcdir/message.txt > \$builddir/m.tmp' >> /tmp/kshfix/build.sh" 1
    guest_send "echo 'chmod 644 \$builddir/m.tmp || true' >> /tmp/kshfix/build.sh" 1
    guest_send "echo 'cat \$builddir/m.tmp > \$builddir/message.txt' >> /tmp/kshfix/build.sh" 1
    guest_send "echo 'chmod 644 \$builddir/message.txt || true' >> /tmp/kshfix/build.sh" 1
    guest_send 'cat /tmp/kshfix/build.sh' 2
    guest_send "echo '#!/bin/ksh' > /tmp/kshfix/package.sh" 1
    guest_send "echo 'mkdir -p \$pkgdir/usr/share/hello' >> /tmp/kshfix/package.sh" 1
    guest_send "echo 'cat \$builddir/message.txt > \$pkgdir/usr/share/hello/m.tmp' >> /tmp/kshfix/package.sh" 1
    guest_send "echo 'chmod 644 \$pkgdir/usr/share/hello/m.tmp || true' >> /tmp/kshfix/package.sh" 1
    guest_send "echo 'cat \$pkgdir/usr/share/hello/m.tmp > \$pkgdir/usr/share/hello/message.txt' >> /tmp/kshfix/package.sh" 1
    guest_send "echo 'chmod 644 \$pkgdir/usr/share/hello/message.txt || true' >> /tmp/kshfix/package.sh" 1
    guest_send 'cat /tmp/kshfix/package.sh' 2
    guest_send 'chmod +x /tmp/kshfix/build.sh /tmp/kshfix/package.sh' 2
    guest_send 'mkdir -p /tmp/kshfix/repo/hello/src' 2
    guest_send 'cat /tmp/kshfix/recipe.sh > /tmp/kshfix/repo/hello/recipe.sh' 3
    guest_send 'cat /tmp/kshfix/build.sh > /tmp/kshfix/repo/hello/build.sh' 2
    guest_send 'cat /tmp/kshfix/package.sh > /tmp/kshfix/repo/hello/package.sh' 2
    guest_send 'cat /tmp/kshfix/src/message.txt > /tmp/kshfix/repo/hello/src/message.txt' 2
    guest_send 'chmod +x /tmp/kshfix/repo/hello/build.sh /tmp/kshfix/repo/hello/package.sh' 2
    guest_send 'export KPKG_REPO=/tmp/kshfix/repo KPKG_PREFIX=/tmp/kshfix/prefix KPKG_WORK=/tmp/kshfix/work KPKG_CACHE=/tmp/kshfix/cache KPKG_SHELL=/bin/ksh' 2
    guest_send_wait '/bin/kpkg build hello' 2
    guest_send 'echo kpkg-guest-exit:$?' 3
    guest_send 'cat /tmp/kshfix/work/hello-fix-1.0/package/usr/share/hello/message.txt' 3
    guest_send 'echo guest-ksh-done' 2
    guest_wait_for 'guest-ksh-done' 30

    guest_send 'exit' 2
    guest_send 'halt' 2
    sleep 2
    kill "$QEMU_PID" 2>/dev/null || true
    wait "$QEMU_PID" 2>/dev/null || true
    QEMU_PID=""
    exec 3>&-
    trap - EXIT INT TERM

    if grep -q 'guest-stderr' "$LOG" \
        && grep -q 'if-guest-done' "$LOG" \
        && grep -q 'if-line60' "$LOG" \
        && grep -q 'suppressed-ok' "$LOG" \
        && grep -q 'guest-payload' "$LOG" \
        && grep -q 'kpkg-guest-exit:0' "$LOG" \
        && grep -q 'kpkg: built hello-fix 1.0' "$LOG" \
        && grep -q 'guest-ksh-done' "$LOG" \
        && ! grep -aE 'without fi|too many tokens' "$LOG" \
        && ! grep -a 'cannot open for writing' "$LOG" | grep -vq '/dev/null'; then
        echo "ksh-test (guest QEMU serial): PASS"
    else
        echo "ksh-test (guest QEMU serial): FAIL" >&2
        sed -n '/Interactive shell/,$p' "$LOG" >&2 || true
        exit 1
    fi
fi

echo "ksh-test: PASS"
