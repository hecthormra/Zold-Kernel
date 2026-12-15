#!/bin/sh
set -eu
CC=${CC:-cc}
mkdir -p "$builddir" || exit 1
"$CC" -nostdlib -static -no-pie -ffreestanding -fno-stack-protector \
    -Wl,-Ttext-segment=0x400000 -Wl,-z,max-page-size=0x1000 \
    -o "$builddir/hello-klibc" "$srcdir/start.S" "$srcdir/hello.c" || exit 1
