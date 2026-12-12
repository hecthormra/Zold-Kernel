#!/usr/bin/env python3
"""Write a deterministic FAT16 ESP image from a staging directory.

Pure Python (no mtools/mkfs-vfat dependency) so reproducible EFI boot
images can be built anywhere python3 exists.  Supports nested directories,
8.3 short names and VFAT long names (LFN entries) with generated aliases.

Usage: make-esp.py <staging-dir> <output.img> [size-mib]
"""
import os
import struct
import sys

SECTOR = 512
SECTORS_PER_CLUSTER = 4
RESERVED = 1
FATS = 2
ROOT_ENTRIES = 512
ROOT_SECTORS = ROOT_ENTRIES * 32 // SECTOR
MEDIA = 0xF8
# Fixed DOS date 2020-01-01, midnight: ((2020-1980)<<9)|(1<<5)|1, time 0.
DOS_DATE = ((2020 - 1980) << 9) | (1 << 5) | 1


def fat_geometry(total_sectors):
    """Iterate to a fixpoint for the FAT size."""
    fat_secs = 1
    while True:
        data_secs = total_sectors - RESERVED - ROOT_SECTORS - FATS * fat_secs
        clusters = data_secs // SECTORS_PER_CLUSTER
        need = ((clusters + 2) * 2 + SECTOR - 1) // SECTOR
        if need == fat_secs:
            return fat_secs, clusters
        fat_secs = need


class Node:
    __slots__ = ("name", "is_dir", "data", "children", "cluster", "chain_len", "short", "lfn_chunks", "is_root", "needed_lfn")

    def __init__(self, name, is_dir, data=b""):
        self.name = name
        self.is_dir = is_dir
        self.data = data
        self.children = []
        self.cluster = 0
        self.chain_len = 0
        self.short = None
        self.lfn_chunks = []
        self.is_root = False
        self.needed_lfn = False


def build_tree(path, name):
    if os.path.isdir(path):
        node = Node(name, True)
        for entry in sorted(os.listdir(path)):
            node.children.append(build_tree(os.path.join(path, entry), entry))
        return node
    with open(path, "rb") as fh:
        return Node(name, False, fh.read())


INVALID_SHORT = set(' +,.;=[]"')


def make_short(name, used):
    """Return (11-byte short name, needs_lfn)."""
    needs_lfn = False
    upper = name.upper()
    if name != upper:
        needs_lfn = True
    if "." in name:
        base, ext = name.rsplit(".", 1)
    else:
        base, ext = name, ""
    if len(base) > 8 or len(ext) > 3:
        needs_lfn = True
    clean_base = "".join(c if c not in INVALID_SHORT and ord(c) < 128 else "_" for c in base.upper())
    clean_ext = "".join(c if c not in INVALID_SHORT and ord(c) < 128 else "_" for c in ext.upper())
    if clean_base != base.upper() or clean_ext != ext.upper():
        needs_lfn = True
    if not clean_base:
        clean_base = "FILE"
        needs_lfn = True
    if needs_lfn:
        # ~n mangling, keep base <= 8.
        n = 1
        while True:
            suffix = "~%d" % n
            cand_base = (clean_base[: 8 - len(suffix)] + suffix)[:8]
            cand = cand_base.ljust(8) + clean_ext[:3].ljust(3)
            if cand not in used:
                used.add(cand)
                return cand.encode("ascii"), True
            n += 1
    cand = clean_base.ljust(8)[:8] + clean_ext.ljust(3)[:3]
    if cand in used:
        # collision on plain names: fall back to ~n as well
        n = 1
        while True:
            suffix = "~%d" % n
            cand_base = (clean_base[: 8 - len(suffix)] + suffix)[:8]
            cand2 = cand_base.ljust(8) + clean_ext[:3].ljust(3)
            if cand2 not in used:
                used.add(cand2)
                return cand2.encode("ascii"), True
            n += 1
    used.add(cand)
    return cand.encode("ascii"), False


def checksum(short11):
    s = 0
    for b in short11:
        s = (((s & 1) << 7) + (s >> 1) + b) & 0xFF
    return s


def dir_entry(short11, attr, cluster, size):
    e = bytearray(32)
    e[0:11] = short11
    e[11] = attr
    struct.pack_into("<H", e, 14, 0)          # creation time
    struct.pack_into("<H", e, 16, DOS_DATE)   # creation date
    struct.pack_into("<H", e, 18, DOS_DATE)   # access date
    struct.pack_into("<H", e, 20, (cluster >> 16) & 0xFFFF)
    struct.pack_into("<H", e, 22, 0)          # write time
    struct.pack_into("<H", e, 24, DOS_DATE)   # write date
    struct.pack_into("<H", e, 26, cluster & 0xFFFF)
    struct.pack_into("<I", e, 28, size)
    return bytes(e)


def lfn_entries(name, short11):
    """VFAT LFN entries (without trailing terminator handling here)."""
    uname = name.encode("utf-16le")
    units = [struct.unpack_from("<H", uname, i)[0] for i in range(0, len(uname), 2)]
    units.append(0x0000)
    while len(units) % 13:
        units.append(0xFFFF)
    chunks = [units[i:i + 13] for i in range(0, len(units), 13)]
    cksum = checksum(short11)
    out = []
    seq_total = len(chunks)
    for idx in range(seq_total - 1, -1, -1):
        seq = idx + 1
        if idx == seq_total - 1:
            seq |= 0x40
        e = bytearray(32)
        e[0] = seq
        chunk = chunks[idx]
        for j, u in enumerate(chunk):
            pos = 1 + j * 2 + (2 if j >= 5 else 0) + (2 if j >= 11 else 0)
            struct.pack_into("<H", e, pos, u)
        e[11] = 0x0F
        e[12] = 0
        e[13] = cksum
        out.append(bytes(e))
    return b"".join(out)


def assign_names(node):
    """Assign short names (and LFN needs) among siblings."""
    used = set()
    for child in node.children:
        short, needs = make_short(child.name, used)
        child.short = short
        child.needed_lfn = needs
        if needs:
            child.lfn_chunks = lfn_entries(child.name, short)
        if child.is_dir:
            assign_names(child)


def dir_byte_size(node):
    """Bytes of directory data including ./.. and LFN entries."""
    count = 0
    if not node.is_root:
        count += 2  # . and ..
    for child in node.children:
        if getattr(child, "needed_lfn", False):
            count += len(child.lfn_chunks) // 32
        count += 1
    if getattr(node, "is_root", False):
        count += 1  # volume label
    clusters = max(1, (count * 32 + SECTORS_PER_CLUSTER * SECTOR - 1) // (SECTORS_PER_CLUSTER * SECTOR))
    return clusters * SECTORS_PER_CLUSTER * SECTOR


def alloc_clusters(node, next_cluster):
    """Breadth-first deterministic allocation: dirs first (children dir data
    counts), then files in tree order."""
    order = []

    def walk(n):
        order.append(n)
        for c in n.children:
            walk(c)

    walk(node)
    for n in order[1:]:  # skip root (no cluster)
        if n.is_dir:
            n.chain_len = dir_byte_size(n) // (SECTORS_PER_CLUSTER * SECTOR)
        else:
            n.chain_len = max(1, (len(n.data) + SECTORS_PER_CLUSTER * SECTOR - 1) // (SECTORS_PER_CLUSTER * SECTOR)) if n.data else 0
        if n.chain_len > 0:
            n.cluster = next_cluster
            next_cluster += n.chain_len
        else:
            n.cluster = 0
    return next_cluster


def render_dir(node, parent_cluster, is_root=False):
    entries = []
    if is_root:
        label = b"ZOLDOS ESP ".ljust(11, b" ")
        entries.append(dir_entry(label, 0x08, 0, 0))
    else:
        entries.append(dir_entry(b".          ", 0x10, node.cluster, 0))
        entries.append(dir_entry(b"..         ", 0x10, parent_cluster, 0))
    for child in node.children:
        if getattr(child, "needed_lfn", False):
            entries.append(child.lfn_chunks)
        if child.is_dir:
            entries.append(dir_entry(child.short, 0x10, child.cluster, 0))
        else:
            entries.append(dir_entry(child.short, 0x20, child.cluster, len(child.data)))
    data = b"".join(entries)
    size = dir_byte_size(node) if not is_root else len(data)
    return data.ljust(size, b"\x00") if not is_root else data


def main():
    if len(sys.argv) < 3:
        print("usage: make-esp.py <staging-dir> <output.img> [size-mib]", file=sys.stderr)
        return 2
    staging, out_path = sys.argv[1], sys.argv[2]
    size_mib = int(sys.argv[3]) if len(sys.argv) > 3 else 64
    total_bytes = size_mib * 1024 * 1024
    total_sectors = total_bytes // SECTOR

    root = build_tree(staging, "")
    root.is_root = True
    assign_names(root)
    fat_secs, max_clusters = fat_geometry(total_sectors)
    if max_clusters >= 0xFFF5:
        print(f"error: {max_clusters} clusters exceeds FAT16 range; increase size or cluster size", file=sys.stderr)
        return 1
    end_cluster = alloc_clusters(root, 2)
    if end_cluster - 2 > max_clusters:
        print("error: staging contents do not fit in image", file=sys.stderr)
        return 1

    img = bytearray(total_bytes)
    # Boot sector + BPB.
    bs = bytearray(SECTOR)
    bs[0:3] = b"\xeb\x3c\x90"
    bs[3:11] = b"ZOLDOS  "
    struct.pack_into("<H", bs, 11, SECTOR)
    bs[13] = SECTORS_PER_CLUSTER
    struct.pack_into("<H", bs, 14, RESERVED)
    bs[16] = FATS
    struct.pack_into("<H", bs, 17, ROOT_ENTRIES)
    struct.pack_into("<H", bs, 19, 0)  # total16 (use total32)
    bs[21] = MEDIA
    struct.pack_into("<H", bs, 22, fat_secs)
    struct.pack_into("<H", bs, 24, 63)
    struct.pack_into("<H", bs, 26, 255)
    struct.pack_into("<I", bs, 28, 0)
    struct.pack_into("<I", bs, 32, total_sectors)
    bs[36] = 0x80  # drive number
    bs[38] = 0x29  # extended boot signature
    struct.pack_into("<I", bs, 39, 0x5A01D05)
    bs[43:54] = b"ZOLDOS ESP "
    bs[54:62] = b"FAT16   "
    bs[510] = 0x55
    bs[511] = 0xAA
    img[0:SECTOR] = bs

    data_start_sector = RESERVED + FATS * fat_secs + ROOT_SECTORS

    def cluster_offset(cluster):
        return (data_start_sector + (cluster - 2) * SECTORS_PER_CLUSTER) * SECTOR

    fat = [0] * (fat_secs * SECTOR // 2)
    fat[0] = 0xFF00 | MEDIA
    fat[1] = 0xFFFF

    def write_chain(node, payload, parent_cluster, is_root=False):
        if node.is_dir:
            data = render_dir(node, parent_cluster, is_root=is_root)
        else:
            data = payload
        if node.cluster == 0:
            return
        for i in range(node.chain_len):
            c = node.cluster + i
            chunk = data[i * SECTORS_PER_CLUSTER * SECTOR:(i + 1) * SECTORS_PER_CLUSTER * SECTOR]
            off = cluster_offset(c)
            img[off:off + len(chunk)] = chunk
            fat[c] = c + 1 if i + 1 < node.chain_len else 0xFFFF

    def walk(node, parent_cluster, is_root=False):
        write_chain(node, node.data, parent_cluster, is_root)
        if node.is_dir:
            for child in node.children:
                walk(child, node.cluster, False)

    walk(root, 0, is_root=True)

    fat_bytes = bytearray()
    for v in fat:
        fat_bytes += struct.pack("<H", v)
    for i in range(FATS):
        off = (RESERVED + i * fat_secs) * SECTOR
        img[off:off + len(fat_bytes)] = fat_bytes

    root_off = (RESERVED + FATS * fat_secs) * SECTOR
    root_data = render_dir(root, 0, is_root=True)
    img[root_off:root_off + len(root_data)] = root_data

    with open(out_path, "wb") as fh:
        fh.write(img)
    print(f"esp: {out_path} ({size_mib} MiB, {max_clusters} clusters, {end_cluster - 2} used)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
