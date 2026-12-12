#!/usr/bin/env python3
"""Assemble the zold-loader raw disk image.

Layout (512-byte sectors), matching loader/stage1.S and loader/stage2.S:

  LBA 0      stage 1 (MBR boot sector, 512 bytes, signature checked)
  LBA 1..63  stage 2 (flat binary linked at physical 0x8000)
  LBA 64     config sector: b"ZLD1" + 6 little-endian u32 fields
  LBA 65..   kernel ELF file, then the initramfs tar (sector-aligned)

Usage: make_image.py STAGE1 STAGE2 KERNEL INITRAMFS OUTPUT
"""

import struct
import sys

SECTOR = 512
STAGE2_SECTORS = 63
CONFIG_LBA = 64
KERNEL_LBA = 65
MAX_IMAGE_BYTES = 0x00F00000  # stage 2 loads into 16 MiB-spaced buffers


def sectors_for(size: int) -> int:
    return (size + SECTOR - 1) // SECTOR


def main(argv: list[str]) -> int:
    if len(argv) != 6:
        print(__doc__, file=sys.stderr)
        return 2
    _, stage1_path, stage2_path, kernel_path, initramfs_path, out_path = argv

    with open(stage1_path, "rb") as fh:
        stage1 = fh.read()
    with open(stage2_path, "rb") as fh:
        stage2 = fh.read()
    with open(kernel_path, "rb") as fh:
        kernel = fh.read()
    with open(initramfs_path, "rb") as fh:
        initramfs = fh.read()

    if len(stage1) != SECTOR or stage1[510:] != b"\x55\xaa":
        print("stage1 must be exactly one 512-byte sector ending in 55 AA", file=sys.stderr)
        return 1
    if not stage2 or len(stage2) > STAGE2_SECTORS * SECTOR:
        print(f"stage2 is {len(stage2)} bytes; reservation is {STAGE2_SECTORS * SECTOR} bytes",
              file=sys.stderr)
        return 1
    if not (0 < len(kernel) <= MAX_IMAGE_BYTES):
        print(f"kernel ELF is {len(kernel)} bytes; stage2 scratch buffer holds {MAX_IMAGE_BYTES} bytes",
              file=sys.stderr)
        return 1
    if not (0 < len(initramfs) <= MAX_IMAGE_BYTES):
        print(f"initramfs is {len(initramfs)} bytes; stage2 buffer holds {MAX_IMAGE_BYTES} bytes",
              file=sys.stderr)
        return 1
    if kernel[:4] != b"\x7fELF":
        print("kernel input is not an ELF file", file=sys.stderr)
        return 1

    kernel_sectors = sectors_for(len(kernel))
    init_lba = KERNEL_LBA + kernel_sectors
    init_sectors = sectors_for(len(initramfs))
    total_sectors = init_lba + init_sectors

    image = bytearray(total_sectors * SECTOR)
    image[0:SECTOR] = stage1
    image[SECTOR:SECTOR + len(stage2)] = stage2

    config = struct.pack(
        "<4s6I",
        b"ZLD1",
        KERNEL_LBA,
        kernel_sectors,
        init_lba,
        init_sectors,
        len(initramfs),
        len(kernel),
    )
    config_off = CONFIG_LBA * SECTOR
    image[config_off:config_off + len(config)] = config

    kernel_off = KERNEL_LBA * SECTOR
    image[kernel_off:kernel_off + len(kernel)] = kernel
    init_off = init_lba * SECTOR
    image[init_off:init_off + len(initramfs)] = initramfs

    with open(out_path, "wb") as fh:
        fh.write(image)

    print(f"zold-loader image: {out_path} ({len(image)} bytes, {total_sectors} sectors)")
    print(f"  stage2: LBA 1..{STAGE2_SECTORS} ({len(stage2)} bytes used)")
    print(f"  kernel: LBA {KERNEL_LBA} ({kernel_sectors} sectors, {len(kernel)} bytes)")
    print(f"  initramfs: LBA {init_lba} ({init_sectors} sectors, {len(initramfs)} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
