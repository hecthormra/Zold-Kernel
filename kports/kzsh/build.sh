#!/bin/sh
# kzsh is a launcher script over the native ksh binary (built by the ksh
# package).  Nothing to compile; package.sh copies the script.
set -eu
mkdir -p "$builddir" || exit 1
