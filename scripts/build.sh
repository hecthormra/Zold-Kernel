#!/bin/sh
# Build the freestanding kernel ELF.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
TARGET=x86_64-unknown-linux-gnu
OUT="$ROOT/build/zold-kernel"

cd "$ROOT"

"$ROOT/scripts/user-build.sh"

export RUSTFLAGS="${RUSTFLAGS:-} \
    -C panic=abort \
    -C relocation-model=static \
    -C code-model=large \
    -C no-redzone=yes \
    -C linker=ld.bfd \
    -C link-arg=-T$ROOT/linker.ld \
    -C link-arg=-static \
    -C link-arg=-no-pie \
    -C link-arg=-z \
    -C link-arg=max-page-size=0x1000"

cargo build --release --target "$TARGET"

mkdir -p "$ROOT/build"
cp "$ROOT/target/$TARGET/release/zold-kernel" "$OUT"
echo "kernel: $OUT"

# Second userland pass: refreshes build/initramfs.tar with the kernel
# just linked (the initramfs ships it at /boot/zold-kernel for the
# in-guest installer).  The kernel does not embed the initramfs, so
# this does not invalidate the ELF above; cargo is incremental, so the
# second pass is mostly copying.
"$ROOT/scripts/user-build.sh" >/dev/null
cp "$ROOT/target/$TARGET/release/zold-kernel" "$OUT"
