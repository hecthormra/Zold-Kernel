#!/bin/sh
mkdir -p "$pkgdir/bin" || exit 1
cp "$srcdir/jail" "$pkgdir/bin/jail" || exit 1
chmod 755 "$pkgdir/bin/jail" || exit 1
