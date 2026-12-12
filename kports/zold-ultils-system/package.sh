#!/bin/sh
mkdir -p "$pkgdir/bin" || exit 1
cp "$builddir/cargo/x86_64-unknown-linux-gnu/release/uname" "$pkgdir/bin/uname" || exit 1
