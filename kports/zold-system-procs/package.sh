#!/bin/sh
mkdir -p "$pkgdir/bin" || exit 1
cp "$builddir/cargo/x86_64-unknown-linux-gnu/release/ps" "$pkgdir/bin/ps" || exit 1
