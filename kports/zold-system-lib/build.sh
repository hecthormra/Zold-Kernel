#!/bin/sh
# Host build of the zoldrt library (the lib target of the user crate).
set -eu
export CARGO_TARGET_DIR="$builddir/cargo"
export RUSTFLAGS="-C panic=abort -C relocation-model=static -C linker=ld.bfd \
    -C link-arg=-T$srcdir/user.ld -C link-arg=-static -C link-arg=-no-pie \
    -C link-arg=-z -C link-arg=max-page-size=0x1000"
cargo build --release --manifest-path "$srcdir/Cargo.toml" \
    --target x86_64-unknown-linux-gnu --lib
