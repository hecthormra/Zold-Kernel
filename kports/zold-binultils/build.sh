#!/bin/sh
echo "zold-binultils: native binutils are not ported yet (see README.md)" >&2
echo "zold-binultils: current host builds use GNU ld.bfd, which is not shipped in the image" >&2
echo "zold-binultils: see the zoldos-binutils package for the same reservation" >&2
exit 1
