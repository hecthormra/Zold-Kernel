#!/bin/sh
# Run host unit tests for the pure (hardware-independent) components.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

unset RUSTFLAGS
cargo test --target x86_64-unknown-linux-gnu "$@"

# The userland crate has no allocator, so its SHA-512-crypt module cannot use
# cargo's standard test harness.  Compile the standalone vector checker and
# cross-check it against the host's crypt(3) through openssl/perl.
echo "== SHA-512-crypt vectors =="
mkdir -p "$ROOT/target"
rustc --edition 2021 -A warnings user/tests/sha512crypt.rs -o "$ROOT/target/sha512crypt-test"
"$ROOT/target/sha512crypt-test"
