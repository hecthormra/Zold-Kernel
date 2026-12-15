#!/bin/sh
# Build the native ring-3 programs and pack them into the initramfs archive.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
USER_DIR="$ROOT/user"
TARGET=x86_64-unknown-linux-gnu
IMAGE="$ROOT/build/initramfs"
ARCHIVE="$ROOT/build/initramfs.tar"
export CARGO_TARGET_DIR="$ROOT/target/user"

rm -rf "$IMAGE/bin" "$IMAGE/etc" "$IMAGE/kports"
mkdir -p "$IMAGE/bin" "$IMAGE/etc/kinit.d"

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
    basename dirname head wc uname stty df uptime ps login ztest id chmod chown xz; do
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
if [ -d "$ROOT/kports" ]; then
    cp -R "$ROOT/kports" "$IMAGE/kports"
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
