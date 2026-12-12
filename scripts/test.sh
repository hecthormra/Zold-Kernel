#!/bin/sh
# Run host unit tests for the pure (hardware-independent) components.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"

unset RUSTFLAGS
cargo test --target x86_64-unknown-linux-gnu "$@"
