#!/bin/sh
mkdir -p "$pkgdir/bin" || exit 1
cp "$builddir/cargo/x86_64-unknown-linux-gnu/release/ksh" "$pkgdir/bin/ksh" || exit 1
