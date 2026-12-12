#!/bin/sh
# Default ISO target: the hybrid BIOS+UEFI image (build/zold.iso).
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
exec "$ROOT/scripts/iso-hybrid.sh"
