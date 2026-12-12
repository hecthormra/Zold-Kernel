#!/bin/sh
mkdir -p "$pkgdir/usr/lib" || exit 1
cp "$builddir/cargo/x86_64-unknown-linux-gnu/release/libzoldrt.rlib" \
    "$pkgdir/usr/lib/libzoldrt.rlib" || exit 1
