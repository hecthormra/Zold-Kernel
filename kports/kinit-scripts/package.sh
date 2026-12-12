#!/bin/sh
# Templates live under /usr/share; copying one into /etc/kinit.d enables it.
mkdir -p "$pkgdir/usr/share/kinit-scripts" || exit 1
cp "$srcdir/"*.sh.example "$pkgdir/usr/share/kinit-scripts/" || exit 1
