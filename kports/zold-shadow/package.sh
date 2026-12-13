#!/bin/sh
set -eu
mkdir -p "$pkgdir/bin" "$pkgdir/etc" || exit 1
cp "$builddir/cargo/x86_64-unknown-linux-gnu/release/login" "$pkgdir/bin/login" || exit 1
printf 'root:x:0:0:root:/:/bin/ksh\n' > "$pkgdir/etc/passwd" || exit 1
printf 'root:!:0:0:99999:7:::\n' > "$pkgdir/etc/shadow" || exit 1
chmod 600 "$pkgdir/etc/shadow" || exit 1
