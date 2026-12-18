#!/bin/sh
# Full test: install ZoldOS to a disk, then boot from that disk.
#
# Requires: qemu-system-x86_64, OVMF (UEFI firmware), built ISO/build outputs.
#
# Usage: ./scripts/test-full.sh [disk-image]
#   The disk image is created (64 MiB) if it does not exist.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
DISK=${1:-$ROOT/build/test-full.img}
OVMF=/usr/share/OVMF/OVMF_CODE_4M.fd
VARS=$ROOT/build/uefi-run/vars-test.fd

QEMU_COMMON="-drive if=pflash,unit=0,format=raw,readonly=on,file=$OVMF \
    -drive if=pflash,unit=1,format=raw,file=$VARS \
    -m 256M -device ahci,id=ahci \
    -serial stdio -monitor none -display none -no-reboot"

# Fresh firmware vars for a clean boot.
mkdir -p "$(dirname "$VARS")"
if [ ! -f "$VARS" ]; then
    cp /usr/share/OVMF/OVMF_VARS_4M.fd "$VARS" 2>/dev/null || true
fi

# Fresh disk image.
if [ ! -f "$DISK" ]; then
    qemu-img create -f raw "$DISK" 64M
fi

echo "=== Phase 1: boot from ISO and install to disk ==="
{ sleep 8; echo "install /dev/sda --yes"; sleep 20; echo "poweroff"; sleep 5; } | \
    timeout 60 qemu-system-x86_64 $QEMU_COMMON \
        -cdrom "$ROOT/build/zold.iso" -boot order=d \
        -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
        -drive id=hd0,if=none,file="$DISK",format=raw \
        -device ide-hd,drive=hd0,bus=ahci.0 > "$ROOT/build/test-install.log" 2>&1 || true

if ! grep -q "instalação concluída\|install.*complete\|[install] done" "$ROOT/build/test-install.log"; then
    echo "=== install log (tail) ==="
    tail -30 "$ROOT/build/test-install.log"
fi

echo "=== Phase 2: boot from installed disk ==="
{ sleep 8; echo "ufsinfo"; sleep 2; echo "ls /dev"; sleep 2; \
  echo "run /bin/hello"; sleep 3; echo "kpkg build kpkg"; sleep 20; \
  echo "poweroff"; sleep 5; } | \
    timeout 60 qemu-system-x86_64 $QEMU_COMMON \
        -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
        -drive id=hd0,if=none,file="$DISK",format=raw \
        -device ide-hd,drive=hd0,bus=ahci.0 > "$ROOT/build/test-diskboot.log" 2>&1 || true

echo "=== Disk boot log (key lines) ==="
grep -E "UFS2 root mounted|zold>|ufsinfo|kpkg|hello|built|powering" "$ROOT/build/test-diskboot.log" | tail -40
echo ""
echo "Logs: $ROOT/build/test-install.log, $ROOT/build/test-diskboot.log"
