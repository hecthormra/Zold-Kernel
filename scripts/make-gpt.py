#!/usr/bin/env python3
"""Wrap a partition image (e.g. the FAT16 ESP) in a GPT disk image.

Usage: make-gpt.py <partition.img> <output.img> [disk-size-mib]
The partition starts at LBA 2048 with the standard ESP type GUID and a
deterministic unique GUID.  Protective MBR + primary/backup GPT headers
and entries are written; CRCs are real (verified by fdisk/OVMF).
"""
import struct
import sys
import uuid
import zlib

SECTOR = 512
ESP_TYPE_GUID = uuid.UUID("C12A7328-F81F-11D2-BA4B-00A0C93EC93B")
PART_GUID = uuid.UUID("5A4C4431-4553-5031-8000-000000000001")
DISK_GUID = uuid.UUID("11111111-2222-3333-4444-555555555555")


def main():
    if len(sys.argv) < 3:
        print("usage: make-gpt.py <partition.img> <output.img> [disk-size-mib]", file=sys.stderr)
        return 2
    part_path, out_path = sys.argv[1], sys.argv[2]
    with open(part_path, "rb") as fh:
        part = fh.read()
    part_sectors = (len(part) + SECTOR - 1) // SECTOR
    start = 2048
    min_total = start + part_sectors + 33
    if len(sys.argv) > 3:
        total = max(min_total, int(sys.argv[3]) * 1024 * 1024 // SECTOR)
    else:
        total = min_total
    img = bytearray(total * SECTOR)

    # Protective MBR.
    img[446 + 4] = 0xEE
    struct.pack_into("<I", img, 446 + 8, 1)
    struct.pack_into("<I", img, 446 + 12, min(total - 1, 0xFFFFFFFF))
    img[510] = 0x55
    img[511] = 0xAA

    entries = bytearray(128 * 128)
    name = "ZoldOS ESP".encode("utf-16le").ljust(72, b"\x00")
    struct.pack_into(
        "<16s16sQQQ72s", entries, 0,
        ESP_TYPE_GUID.bytes_le, PART_GUID.bytes_le,
        start, start + part_sectors - 1, 0, name,
    )
    entries_crc = zlib.crc32(bytes(entries)) & 0xFFFFFFFF
    img[2 * SECTOR:2 * SECTOR + len(entries)] = entries

    def header(current, backup):
        h = bytearray(92)
        h[0:8] = b"EFI PART"
        struct.pack_into("<I", h, 8, 0x00010000)
        struct.pack_into("<I", h, 12, 92)
        struct.pack_into("<Q", h, 24, current)
        struct.pack_into("<Q", h, 32, backup)
        struct.pack_into("<Q", h, 40, 34)
        struct.pack_into("<Q", h, 48, total - 34)
        h[56:72] = DISK_GUID.bytes_le
        struct.pack_into("<Q", h, 72, 2)
        struct.pack_into("<I", h, 80, 128)
        struct.pack_into("<I", h, 84, 128)
        struct.pack_into("<I", h, 88, entries_crc)
        struct.pack_into("<I", h, 16, zlib.crc32(bytes(h)) & 0xFFFFFFFF)
        return h

    img[SECTOR:SECTOR + 92] = header(1, total - 1)
    img[(total - 33) * SECTOR:(total - 33) * SECTOR + len(entries)] = entries
    img[(total - 1) * SECTOR:(total - 1) * SECTOR + 92] = header(total - 1, 1)
    img[start * SECTOR:start * SECTOR + len(part)] = part

    with open(out_path, "wb") as fh:
        fh.write(img)
    print(f"gpt: {out_path} ({total} sectors, ESP at LBA {start})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
