#!/bin/sh
mkdir -p "$pkgdir/bin" || exit 1
for prog in echo cat ls pwd true false mkdir rm touch; do
    cp "$builddir/cargo/x86_64-unknown-linux-gnu/release/$prog" "$pkgdir/bin/$prog" || exit 1
done
