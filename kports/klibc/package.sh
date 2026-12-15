#!/bin/sh
mkdir -p "$pkgdir/usr/include/klibc" "$pkgdir/usr/share/klibc/examples" || exit 1
cp "$srcdir/klibc.h" "$pkgdir/usr/include/klibc/klibc.h" || exit 1
cp "$builddir/hello-klibc" "$pkgdir/usr/share/klibc/examples/hello" || exit 1
