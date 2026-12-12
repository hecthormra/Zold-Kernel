# zold-kernel — the kernel package

Status: **implemented.**  Builds the freestanding kernel from the
surrounding source tree (`scripts/build.sh`, which also rebuilds the
userland and the initramfs) and installs the Multiboot2 ELF as
`boot/zold-kernel`.  Booting it is the loaders' job: `zold-loader-legacy`
(BIOS) or `zold-loader-efi` (UEFI), or GRUB from the hybrid ISO.
