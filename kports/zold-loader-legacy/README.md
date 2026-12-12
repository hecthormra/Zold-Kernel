# zold-loader-legacy — BIOS boot loader

Status: **implemented** (`loader/`).  A completely separate piece of
software from the kernel: a BIOS MBR stage 1 plus a 32-bit protected-mode
stage 2 (GNU assembly, linked with `ld.bfd`) that reads the kernel ELF and
the initramfs from an IDE disk with ATA PIO, builds a Multiboot2 info
block from the BIOS E820 map and jumps to the kernel.  GRUB is not
involved.  Builds the bootable disk image `build/zold-loader.img`.
