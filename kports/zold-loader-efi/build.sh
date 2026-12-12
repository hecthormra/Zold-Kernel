#!/bin/sh
# Build from the surrounding ZoldOS source tree (this package has no
# separate source tarball): the tree root is two levels above kports/<pkg>/.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../.." && pwd)
if [ ! -x "$root/scripts/efi-build.sh" ]; then
    echo "zold-loader-efi: cannot locate the source tree root from $0" >&2
    echo "zold-loader-efi: build this package from a ZoldOS source checkout" >&2
    exit 1
fi
"$root/scripts/efi-build.sh"
