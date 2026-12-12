#!/bin/sh
echo "zold-rust-lib-kcc: requires zold-rust-kcc (rustc_codegen_gcc bootstrap) first (see README.md)" >&2
echo "zold-rust-lib-kcc: no GCC-backend-built core/std exists yet" >&2
exit 1
