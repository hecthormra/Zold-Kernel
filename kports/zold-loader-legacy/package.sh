#!/bin/sh
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../.." && pwd)
mkdir -p "$pkgdir/boot" || exit 1
cp "$root/build/zold-loader.img" "$pkgdir/boot/zold-loader.img" || exit 1
