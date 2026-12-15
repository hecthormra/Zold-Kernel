#!/bin/sh
mkdir -p "$pkgdir/bin" || exit 1
cp "$srcdir/kzsh" "$pkgdir/bin/kzsh" || exit 1
chmod 755 "$pkgdir/bin/kzsh" || exit 1
