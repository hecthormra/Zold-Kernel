#!/bin/sh
mkdir -p "$pkgdir/bin" || exit 1
for prog in test basename dirname head wc; do
    cp "$builddir/cargo/x86_64-unknown-linux-gnu/release/$prog" "$pkgdir/bin/$prog" || exit 1
done
