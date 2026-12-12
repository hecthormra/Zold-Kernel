#!/bin/sh
# Package the kpkg-deps helper script itself.
mkdir -p "$pkgdir/bin" || exit 1
cp "$srcdir/kpkg-deps" "$pkgdir/bin/kpkg-deps" || exit 1
chmod 755 "$pkgdir/bin/kpkg-deps" || exit 1
