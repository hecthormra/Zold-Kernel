#!/bin/sh
# Install the init run-command scripts.
mkdir -p "$pkgdir/etc/kinit.d" || exit 1
cp "$srcdir/"*.sh "$pkgdir/etc/kinit.d/" || exit 1
