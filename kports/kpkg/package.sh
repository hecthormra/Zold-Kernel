#!/bin/sh
# Package the kpkg shell script itself.
mkdir -p "$pkgdir/bin" || exit 1
cp "$srcdir/kpkg" "$pkgdir/bin/kpkg" || exit 1
chmod 755 "$pkgdir/bin/kpkg" || exit 1
