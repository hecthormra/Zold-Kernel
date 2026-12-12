#!/bin/sh
mkdir -p "$pkgdir/usr/share/rc-config" || exit 1
cp "$srcdir/rc.conf.example" "$pkgdir/usr/share/rc-config/rc.conf.example" || exit 1
