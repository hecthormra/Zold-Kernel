#!/bin/sh
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../.." && pwd)
mkdir -p "$pkgdir/boot" || exit 1
cp "$root/build/zold-loader-efi.efi" "$pkgdir/boot/zold-loader-efi.efi" || exit 1
cp "$root/build/esp.img" "$pkgdir/boot/zold-esp.img" || exit 1
