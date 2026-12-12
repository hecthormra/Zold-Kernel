# zold-loader-efi — UEFI boot loader

Status: **implemented** (`loader-efi/`).  A freestanding Rust EFI
application (GNU `ld.bfd`, converted to PE/COFF with `objcopy`) that
loads `\ZOLDKERN.ELF` and `\INITRD.TAR` from the ESP, locates the GOP
framebuffer, exits boot services and hands off the same Multiboot2
contract as the BIOS loader.  Proven under OVMF/EDK2 by
`scripts/efi-smoke.sh`.  Installs `boot/zold-loader-efi.efi` and the
`boot/zold-esp.img` FAT16 ESP image.
