#!/bin/sh
# rust-minimal is based on the existing rustc_codegen_gcc project so that
# no LLVM backend is required.  Its sources are NOT vendored in this tree:
# point RUSTC_CODEGEN_GCC_SRC at a checkout to start the manual bootstrap.
if [ -z "${RUSTC_CODEGEN_GCC_SRC:-}" ]; then
    echo "rust-minimal: set RUSTC_CODEGEN_GCC_SRC to a rustc_codegen_gcc checkout" >&2
    exit 1
fi
if [ ! -f "$RUSTC_CODEGEN_GCC_SRC/Cargo.toml" ]; then
    echo "rust-minimal: no Cargo.toml under RUSTC_CODEGEN_GCC_SRC=$RUSTC_CODEGEN_GCC_SRC" >&2
    exit 1
fi
echo "rust-minimal: found rustc_codegen_gcc at $RUSTC_CODEGEN_GCC_SRC" >&2
echo "rust-minimal: automated bootstrap is not wired yet (see README.md)" >&2
exit 1
