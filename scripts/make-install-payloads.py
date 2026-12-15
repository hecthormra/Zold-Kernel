#!/usr/bin/env python3
"""Build the boot payloads the in-guest installer writes to disk.

Outputs (into the given directory):
  stage1-hybrid.bin / stage2-hybrid.bin
      BIOS stages patched for the hybrid GPT layout: stage 2 at LBA 34
      (after the GPT header at LBA 1 and the 32 entry sectors at LBA
      2..33), loader config sector at LBA 97.
  BOOTX64.EFI
      The already-converted UEFI boot application (built by efi-build).

Prerequisite artifacts are built by the normal scripts first:
  scripts/loader-build.sh (assembles stage1/stage2 objects in build/loader)
  scripts/efi-build.sh    (build/zold-loader-efi.efi)

The variant sources are produced by patching the two constants in the
canonical loader sources and reassembling with the host GNU tools; the
canonical sources themselves are not modified.
"""
import os
import shutil
import subprocess
import sys

STAGE2_LBA = 34
CONFIG_LBA = 97


def run(cmd):
    subprocess.run(cmd, check=True)


def patch(src_path, dst_path, old, new):
    with open(src_path) as fh:
        text = fh.read()
    assert old in text, f"pattern not found in {src_path}: {old!r}"
    with open(dst_path, "w") as fh:
        fh.write(text.replace(old, new, 1))


def main():
    if len(sys.argv) != 2:
        print("usage: make-install-payloads.py <out-dir>", file=sys.stderr)
        return 2
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    tmp = os.path.join(out, ".tmp")
    os.makedirs(tmp, exist_ok=True)

    s1 = os.path.join(tmp, "stage1.S")
    s2 = os.path.join(tmp, "stage2.S")
    patch(os.path.join(root, "loader/stage1.S"), s1,
          ".equ STAGE2_LBA, 1", f".equ STAGE2_LBA, {STAGE2_LBA}")
    # The protective-MBR partition entry occupies bytes 446..461 of the
    # boot sector.  Relocate the BIOS DAP + GDT after it (from offset
    # 462) so writing the PMBR entry cannot corrupt either structure.
    patch(s1, s1,
          "    .align 4\ndap:                            /* BIOS extended-read packet */",
          "    .org 462\ndap:                            /* BIOS extended-read packet */")
    patch(os.path.join(root, "loader/stage2.S"), s2,
          ".equ CONFIG_LBA,        64", f".equ CONFIG_LBA,        {CONFIG_LBA}")

    o1 = os.path.join(tmp, "stage1.o")
    o2 = os.path.join(tmp, "stage2.o")
    run(["as", "--32", "-o", o1, s1])
    run(["ld.bfd", "-m", "elf_i386", "-T",
         os.path.join(root, "loader/stage1.ld"), "-o",
         os.path.join(out, "stage1-hybrid.bin"), o1])
    run(["as", "--32", "-o", o2, s2])
    run(["ld.bfd", "-m", "elf_i386", "--oformat", "binary", "-T",
         os.path.join(root, "loader/stage2.ld"), "-o",
         os.path.join(out, "stage2-hybrid.bin"), o2])

    efi_src = os.path.join(root, "build/zold-loader-efi.efi")
    if not os.path.exists(efi_src):
        print(f"error: {efi_src} missing; run scripts/efi-build.sh first",
              file=sys.stderr)
        return 1
    shutil.copyfile(efi_src, os.path.join(out, "BOOTX64.EFI"))

    shutil.rmtree(tmp, ignore_errors=True)
    print(f"install payloads: {out} (stage2 LBA {STAGE2_LBA}, config LBA {CONFIG_LBA})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
