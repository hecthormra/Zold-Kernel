#!/bin/sh
mkdir -p "$pkgdir/bin" || exit 1
for prog in nm readelf objdump; do
    cp "$builddir/cargo/x86_64-unknown-linux-gnu/release/elftools" "$pkgdir/bin/$prog" || exit 1
done
