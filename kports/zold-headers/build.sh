#!/bin/sh
# Generate zold/abi.h from the kernel tree's compat ABI source of truth.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../.." && pwd)
abi="$root/src/compat/linux/abi.rs"
if [ ! -f "$abi" ]; then
    echo "zold-headers: cannot locate src/compat/linux/abi.rs under $root" >&2
    echo "zold-headers: build this package from a ZoldOS source checkout" >&2
    exit 1
fi
mkdir -p "$builddir/include/zold" || exit 1
python3 "$here/gen_headers.py" "$abi" "$builddir/include/zold/abi.h" || exit 1
