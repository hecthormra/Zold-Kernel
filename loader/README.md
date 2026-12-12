# zold-loader — independent bootloader

`zold-loader` is a small, self-contained bootloader that is **completely
separate from the kernel**: it does not live in `src/`, it is not linked
into `build/zold-kernel`, and the kernel does not depend on it.  It exists
so ZoldOS can boot without GRUB.  The GRUB Multiboot2 ISO
(`scripts/iso.sh`) remains a supported alternative; both paths hand the
kernel exactly the same Multiboot2 information and the kernel code is
unchanged.

## Build and boot

```sh
./scripts/loader-build.sh   # build/zold-loader.img (raw IDE disk image)
./scripts/loader-smoke.sh   # boot it in QEMU and verify the hand-off
make loader                 # same build via make
```

QEMU invocation used by the smoke test:

```sh
qemu-system-x86_64 \
  -drive file=build/zold-loader.img,format=raw,if=ide,index=0 \
  -boot order=c -m 256M -serial file:build/loader-serial.log
```

The image is a raw MBR disk (attach as IDE primary master).  The kernel
prints `loader=zold-loader 0.1.0` in its Multiboot2 banner under this
bootloader versus `loader=GRUB ...` under GRUB — that line is the proof
that GRUB was not involved.

## Components

| File | Role |
| --- | --- |
| `stage1.S` | 512-byte BIOS MBR sector (GNU assembly, linked at `0x7C00`). Enumerates RAM via `int 15h` E820 into physical `0x1000` (count at `0x0FFC`), loads stage 2 from LBA 1 to `0x8000` with the BIOS extended read (`int 13h AH=42h`, CHS fallback), enables A20, loads a flat GDT and far-jumps to stage 2 in protected mode. |
| `stage2.S` | 32-bit protected-mode stage 2 (flat segments, no paging), linked at `0x8000`. Reads the config sector, ATA PIO-reads the kernel ELF to a 16 MiB scratch buffer, copies each `PT_LOAD` segment to its physical address and zeroes BSS, reads the initramfs tar to 32 MiB, builds the Multiboot2 info block at `0x3000`, and jumps to the kernel entry with `EAX = 0x36D76289` (Multiboot2 magic) and `EBX = 0x3000`. |
| `stage1.ld` / `stage2.ld` | Flat-binary linker scripts (`ld.bfd -m elf_i386`; no LLVM). |
| `make_image.py` | Packs the image and validates sizes/signatures. |

Progress is reported on COM1 (`1`, `2`, then `[zold-loader] ...` lines);
fatal errors print `[zold-loader] fatal E<code>` and halt.

## Disk layout (512-byte sectors)

```
LBA 0      stage 1 (MBR, signature 55 AA)
LBA 1..63  stage 2 (flat binary, <= 32256 bytes; linker ASSERT enforces it)
LBA 64     config sector: "ZLD1", kernel_lba, kernel_sectors,
           initramfs_lba, initramfs_sectors, initramfs_bytes, kernel_bytes
           (little-endian u32 each, written by make_image.py)
LBA 65..   kernel ELF file, then the initramfs tar (sector-aligned)
```

## Load addresses and limits (stage 2 checks all of these)

* Kernel ELF scratch buffer: physical `0x01000000` (16 MiB); the ELF file
  and the initramfs must each be at most 15 MiB (`MAX_IMAGE_BYTES`).
* Initramfs: physical `0x02000000` (32 MiB).
* Kernel `PT_LOAD` segments must lie at or above 1 MiB and end below the
  scratch buffer; `p_filesz <= p_memsz`; segments must fit inside the ELF
  file.  Violations halt with a distinct error code instead of loading.
* The E820 map must report at least 48 MiB usable RAM so the two buffers
  above are real memory.
* ATA access is LBA28 PIO on the primary master (`0x1F0`); disks larger
  than 128 GiB and non-primary controllers are out of scope for now.

## Hand-off contract

Because stage 2 performs the same hand-off as GRUB — kernel ELF segments
at their physical addresses, entry point in protected mode, Multiboot2
magic in `EAX`, pointer to a Multiboot2 info structure in `EBX` — the
kernel's own `entry.S` trampoline (long mode, page tables, higher-half
jump) runs unchanged.  The info block contains: cmdline
(`zold-loader`), bootloader name (`zold-loader 0.1.0`), one module tag
for the initramfs, basic memory info (640 KiB lower / summed usable
upper), and the memory-map tag translated entry-by-entry from E820.

## Non-goals (for now)

* No UEFI support, partition tables or filesystems: the loader reads its
  own raw image layout from IDE.  A FAT/ISO (El Torito) front end can be
  added later without touching stage 2's ELF/Multiboot2 logic.
* No framebuffer tag: the kernel falls back to VGA text memory, exactly
  as with the GRUB configuration in `boot/grub/grub.cfg`.
