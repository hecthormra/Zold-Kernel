#!/bin/sh
# Build the native ring-3 programs and pack them into the initramfs archive.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
USER_DIR="$ROOT/user"
TARGET=x86_64-unknown-linux-gnu
IMAGE="$ROOT/build/initramfs"
ARCHIVE="$ROOT/build/initramfs.tar"
export CARGO_TARGET_DIR="$ROOT/target/user"

rm -rf "$IMAGE/bin" "$IMAGE/etc" "$IMAGE/kports" "$IMAGE/boot"
mkdir -p "$IMAGE/bin" "$IMAGE/etc/kinit.d" "$IMAGE/boot"

# The user program is a freestanding ELF: no crt, no libc, fixed load address.
export RUSTFLAGS="-C panic=abort \
    -C relocation-model=static \
    -C linker=ld.bfd \
    -C link-arg=-T$USER_DIR/user.ld \
    -C link-arg=-static \
    -C link-arg=-no-pie \
    -C link-arg=-z \
    -C link-arg=max-page-size=0x1000"

cargo build --release --manifest-path "$USER_DIR/Cargo.toml" --target "$TARGET"

for prog in hello echo cat cp ls pwd true false ksh kinit mkdir rm touch grep tar sed test \
    basename dirname head wc uname stty df uptime ps login ztest id chmod chown xz install find; do
    cp "$CARGO_TARGET_DIR/$TARGET/release/$prog" "$IMAGE/bin/$prog"
    # Stripping keeps the archive small while the initramfs is still embedded
    # in the kernel image (the linker ASSERT guards the 0x400000 EFI loader).
    strip -s "$IMAGE/bin/$prog"
done

# Native binutils subset: one multi-call binary installed under three
# names (personality by argv[0]).  See kports/zoldos-binutils.
if [ -f "$CARGO_TARGET_DIR/$TARGET/release/elftools" ]; then
    for prog in nm readelf objdump; do
        cp "$CARGO_TARGET_DIR/$TARGET/release/elftools" "$IMAGE/bin/$prog"
        strip -s "$IMAGE/bin/$prog"
    done
fi

# Minimal account database.  `login` is fail-closed: by default root is
# locked (`!`).  Pass a real `$6$...` hash at build time to enable logins:
#   ZOLD_ROOT_HASH='$6$...' ./scripts/user-build.sh
printf 'root:x:0:0:root:/:/bin/ksh\n' > "$IMAGE/etc/passwd"
printf 'root:%s:0:0:99999:7:::\n' "${ZOLD_ROOT_HASH:-!}" > "$IMAGE/etc/shadow"
chmod 600 "$IMAGE/etc/shadow"

if [ -f "$ROOT/kports/kpkg/kpkg" ]; then
    cp "$ROOT/kports/kpkg/kpkg" "$IMAGE/bin/kpkg"
    chmod 755 "$IMAGE/bin/kpkg"
fi
for shell_launcher in kash kzsh; do
    if [ -f "$ROOT/kports/$shell_launcher/src/$shell_launcher" ]; then
        cp "$ROOT/kports/$shell_launcher/src/$shell_launcher" "$IMAGE/bin/$shell_launcher"
        chmod 755 "$IMAGE/bin/$shell_launcher"
    fi
done
# `/bin/sh` for scripts with a POSIX shebang.  The initramfs has no symlink
# support, so ship a copy of ksh; the shell flavor is chosen by argv[0],
# and "sh" falls back to the default plain ksh.
cp "$IMAGE/bin/ksh" "$IMAGE/bin/sh"
chmod 755 "$IMAGE/bin/sh"
if [ -d "$ROOT/kports" ]; then
    cp -R "$ROOT/kports" "$IMAGE/kports"
fi

# In-guest installer payloads (`install`): hybrid BIOS stages + the EFI
# application.  These are built by make-install-payloads.py from the
# canonical loader sources; when they are absent (plain ./scripts/build.sh
# runs them via loader-build/efi-build) the installer reports a clear
# "payload missing" error instead of writing garbage to disk.
if [ -d "$ROOT/build/install-payloads" ]; then
    cp "$ROOT/build/install-payloads/stage1-hybrid.bin" "$IMAGE/boot/stage1.bin" 2>/dev/null || true
    cp "$ROOT/build/install-payloads/stage2-hybrid.bin" "$IMAGE/boot/stage2.bin" 2>/dev/null || true
    cp "$ROOT/build/install-payloads/BOOTX64.EFI" "$IMAGE/boot/BOOTX64.EFI" 2>/dev/null || true
fi
# The installer writes the *current* kernel to the disk; ship it as a
# file next to the stages.  scripts/build.sh runs this script twice
# (before and after the kernel link) so the copy is fresh, not stale.
# The initramfs payload itself is rebuilt from the live root by the
# installer at install time — no archive file is shipped.
if [ -f "$ROOT/build/zold-kernel" ]; then
    cp "$ROOT/build/zold-kernel" "$IMAGE/boot/zold-kernel"
fi

printf 'ZoldOS native userland\n' > "$IMAGE/etc/motd"
if [ -d "$ROOT/kports/kinit-rc" ]; then
    # Only numbered run-command scripts belong in /etc/kinit.d; recipe.sh
    # and package.sh of the kinit-rc package itself must not be copied.
    cp "$ROOT/kports/kinit-rc/"[0-9][0-9]-*.sh "$IMAGE/etc/kinit.d/"
else
    cat > "$IMAGE/etc/kinit.d/01-motd.sh" <<'EOF'
#!/bin/ksh
echo "ZoldOS services starting"
cat /etc/motd
EOF
fi

rm -f "$ARCHIVE"
# Deterministic USTAR archive.  The kernel parser only needs regular files and
# directories; timestamps and ownership are fixed so builds are reproducible.
tar --format=ustar --sort=name --mtime='UTC 2020-01-01' \
    --owner=0 --group=0 --numeric-owner \
    -C "$IMAGE" -cf "$ARCHIVE" .

echo "initramfs: $ARCHIVE"
