#!/bin/sh
# Create the standard runtime directory skeleton inside the staging tree.
mkdir -p "$pkgdir/bin" || exit 1
mkdir -p "$pkgdir/etc/kinit.d" || exit 1
mkdir -p "$pkgdir/kports" || exit 1
mkdir -p "$pkgdir/var/lib/kpkg" || exit 1
mkdir -p "$pkgdir/var/cache/kpkg" || exit 1
mkdir -p "$pkgdir/var/tmp/kpkg" || exit 1
mkdir -p "$pkgdir/tmp" || exit 1
mkdir -p "$pkgdir/usr/bin" || exit 1
mkdir -p "$pkgdir/usr/share/kinit-scripts" || exit 1
