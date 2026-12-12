#!/bin/sh
mkdir -p "$pkgdir/usr/include/zold" || exit 1
cp "$builddir/include/zold/abi.h" "$pkgdir/usr/include/zold/abi.h" || exit 1
