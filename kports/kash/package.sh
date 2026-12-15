#!/bin/sh
mkdir -p "$pkgdir/bin" || exit 1
cp "$srcdir/kash" "$pkgdir/bin/kash" || exit 1
chmod 755 "$pkgdir/bin/kash" || exit 1
