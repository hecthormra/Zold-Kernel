#!/bin/sh
# Boot the hybrid ISO under UEFI (OVMF/EDK2) and verify that zold-loader-efi
# loads the kernel, the GOP framebuffer comes up, and userspace runs.
#
# This is a real UEFI boot: firmware is EDK2 x86_64, the ISO's El Torito UEFI
# image is our FAT16 ESP, and the kernel banner must name zold-loader-efi
# (proof that neither GRUB nor the BIOS loader was involved).
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ISO="$ROOT/build/zold.iso"
LOG="$ROOT/build/uefi-serial.log"
TMP="$ROOT/build/uefi"

# Locate firmware images (paths differ between distros).
find_first() {
    for candidate in "$@"; do
        if [ -f "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

CODE=$(find_first \
    /usr/share/qemu/edk2-x86_64-code.fd \
    /usr/share/OVMF/OVMF_CODE.fd \
    /usr/share/OVMF/OVMF_CODE_4M.fd \
    /usr/share/edk2/x86_64/OVMF_CODE.fd) || {
    echo "efi-smoke: SKIP (no OVMF/EDK2 x86_64 firmware found)" >&2
    exit 0
}
VARS_SRC=$(find_first \
    /usr/share/qemu/edk2-i386-vars.fd \
    /usr/share/OVMF/OVMF_VARS.fd \
    /usr/share/OVMF/OVMF_VARS_4M.fd \
    /usr/share/edk2/x86_64/OVMF_VARS.fd) || {
    echo "efi-smoke: SKIP (no OVMF/EDK2 vars template found)" >&2
    exit 0
}

[ -f "$ISO" ] || "$ROOT/scripts/iso-hybrid.sh"

rm -rf "$TMP"
mkdir -p "$TMP"
cp "$VARS_SRC" "$TMP/vars.fd"
rm -f "$LOG"

# Attach only the CD-ROM so firmware's default boot order selects the
# El Torito UEFI image (no stale hard-disk NVRAM entry to fall back to).
set +e
timeout "${ZOLD_UEFI_TIMEOUT:-45}" qemu-system-x86_64 \
    -drive "if=pflash,unit=0,format=raw,readonly=on,file=$CODE" \
    -drive "if=pflash,unit=1,format=raw,file=$TMP/vars.fd" \
    -cdrom "$ISO" \
    -boot order=d \
    -m "${ZOLD_MEM:-256M}" \
    -serial "file:$LOG" \
    -monitor none \
    -display none \
    -no-reboot \
    -no-shutdown
status=$?
set -e

if [ "$status" -ne 0 ] && [ "$status" -ne 124 ]; then
    echo "efi-smoke: qemu exited unexpectedly with status $status" >&2
    cat "$LOG" >&2 || true
    exit 1
fi

if grep -q "zold-loader-efi" "$LOG" \
    && grep -q "loader=zold-loader-efi" "$LOG" \
    && grep -q "\[boot\] initramfs module: phys=" "$LOG" \
    && grep -q "\[fs\] initramfs ready: .* (module)" "$LOG" \
    && grep -q "\[video\] framebuffer" "$LOG" \
    && grep -q "stage 4 alive" "$LOG" \
    && grep -q "\[kinit\] startup complete" "$LOG" \
    && grep -q "\[user\] hello from ring 3" "$LOG" \
    && grep -q "\[user\] all compatibility checks passed" "$LOG"; then
    echo "efi-smoke: PASS"
else
    echo "efi-smoke: FAIL" >&2
    grep -aE "zold-loader-efi|loader=|video|stage|kinit|hello|PANIC|Exception|fatal" "$LOG" >&2 || true
    exit 1
fi
