# Changelog

All notable changes to Zold-Kernel are documented here.

## [Unreleased]

### Added

- BSP Local APIC timer (0.3.0, timer only): xAPIC MMIO mapped PCD+PWT (NX),
  calibrated by polling PIT channel 2 in mode 0 over a 50 ms window (no IRQ0/
  no sti dependency), then run as a periodic 100 Hz tick (vector 0x30, LAPIC
  EOI; PIT IRQ0 masked after hand-off).  LINT0 is configured as ExtINT
  (unmasked, for legacy PIC delivery) and LINT1 as NMI; spurious vector 0xFF
  is handled without EOI.  Legacy PIC + IRQ1 PS/2 keyboard remains in use
  (no IOAPIC/SMP/scheduler yet).

- Initramfs loaded as a separate Multiboot2 module (0.5.0 step): the kernel
  no longer embeds `initramfs.tar` by default.  It takes the bootloader
  module (module range reserved in the frame allocator at boot), logs the
  module physical address/size and the initramfs source (`module`), and
  panics with a clear message when no module is present unless built with
  `--cfg embedded_initramfs` (debug/test fallback).  `grub.cfg` uses
  `module2`, the BIOS/UEFI ISO scripts package `initramfs.tar`, and the
  GRUB/zold-loader/EFI smokes assert the module log lines.

- Real memory protection (0.2.0): the trampoline's 2 MiB huge-page direct
  map is demoted to 4 KiB page tables once the heap is up
  (`paging::demote_huge_direct_map`, 2048 tables), and the kernel image is
  split W^X (`memory::protect_kernel_image`): boot code and `.text` RX,
  `.rodata` read-only, `.data`/`.bss` RW+NX, with unmapped guard pages
  between sections and after `.bss`.  Every kernel stack (boot, TSS RSP0,
  IST1 double-fault, bootstrap process) got a registered guard page below
  it.  Ring-0 not-present page faults on the direct map are now recovered
  by demand-mapping the page and resuming (counted in
  `paging::recovered_faults`, exercised by the paging self-test); guard
  hits are reported by name.  Heap allocation failures are counted in the
  heap stats and reported as `[oom]` on the serial console with the failed
  layout before the kernel stops.  All boot paths (GRUB, zold-loader,
  zold-loader-efi) and the full `make check` suite pass with the split.

- Kernel uid/gid model in the compat layer: per-process real/effective/
  saved user and group ids plus supplementary groups, the `getuid`/
  `setuid`/`setgid`/`setre*`/`setres*`/`getgroups`/`setgroups`/`chown`
  family, and UFS2 inodes carrying real owners (previously written as 0).
  Open/create/mkdir/unlink/chmod/chown/chdir/exec now enforce permissions
  (owner/group/other classes, sticky-directory removal, owner-only chmod),
  files are created with the creator's euid/egid, and the native `login`
  resolves the account in `/etc/passwd` and drops privileges with
  `setgroups`/`setgid`/`setuid` before execing the user's shell.  New
  native applets `id`, `chmod` and `chown` (the `zold-user-permision`
  recipe is a real build now), and `ztest` gained a credentials case
  (mode-0600 file refused to a dropped uid, readable again as root)
  covered by `shell-smoke.sh`.
- Native `ztest` binary and `shell-smoke.sh` steps covering the five
  regression cases: a 512 MiB `mmap` answered without a panic, 100000
  open/close cycles, nested `fork`/`wait`, `cat /bin/ksh | true` returning to
  the prompt, and the USTAR create/list round trip.
- Native account authentication: `user/src/sha512crypt.rs` is an original
  `no_std`, allocation-free implementation of Ulrich Drepper's SHA-512-crypt
  specification (digests A/B, DP/DS, sequences P/S, rounds loop and the
  SHA-crypt base64 permutation), with a constant-time `verify()` for shadow
  entries.  `user/tests/sha512crypt.rs` cross-checks fixed vectors and live
  output against `openssl passwd -6`/Perl `crypt` for empty and 63/64/65/
  127/128/129/200-byte passwords (run by `scripts/test.sh`).  The native
  `login` binary hides password echo, verifies `$6$[rounds=N$]salt$digest`
  against `/etc/shadow`, and execs the shell; a fresh image ships a
  fail-closed locked-root entry (`ZOLD_ROOT_HASH` seeds a real one).
- Native system applets on `zoldrt`: `ps` (synthesized `/proc`), `stty`
  (termios `TCGETS`/`TCSETS`), `df` (`statfs`) and `uptime` (`/proc/uptime`);
  the `zold-system-procs`, `zold-system-tty`, `zold-ultils-system` and
  `zold-shadow` recipes now build these instead of failing as scaffolds.
- Native userland ports: `grep` (fixed-string `-i/-v/-n/-c`), `tar` (USTAR create/list/extract subset), `sed` (literal `s///`/`d`/`p` subset) and the `zold-ultils-unix` set (`test`, `basename`, `dirname`, `head`, `wc`), all natively in Rust on `zoldrt` with honest documented subsets; their `kports/` recipes are real builds now.  `xz` and `vim` remain scaffolds.
- Writable UFS2 root filesystem (`src/fs/ufs2.rs`, `src/fs/root.rs`): a real
  UFS2 formatter/allocator with direct/single/double-indirect block
  addressing over a 16 MiB contiguous in-RAM disk, formatted in-kernel and
  seeded from the initramfs at boot so `/` is writable.  Ring-3 `open`
  (`O_CREAT`/`O_TRUNC`/`O_APPEND`), `mkdirat`/`unlinkat`, writes and
  `getdents` route through it; new native `mkdir`/`rm`/`touch` applets and
  the `ufsinfo`/`ufstest` shell commands exercise it.  Mount failure is
  fatal; the read-only initramfs remains only as the pre-mount fallback.
- Independent `zold-loader-efi` UEFI bootloader (`loader-efi/`): a
  freestanding Rust EFI application (GNU `ld.bfd`, `objcopy` to PE/COFF)
  that loads the kernel/initramfs from a FAT16 ESP, hands off the GOP
  framebuffer and the same Multiboot2 contract as the BIOS loader.
  `scripts/iso-hybrid.sh` packs BIOS + UEFI boot into one hybrid ISO and
  `scripts/efi-smoke.sh` proves a real OVMF boot.
- Linear-framebuffer console (`src/drivers/fb.rs`): Multiboot2 framebuffer
  tag (32 bpp direct-colour), 8×16 font, and a software mouse-cursor overlay.
- Polled UHCI USB host controller (`src/drivers/usb.rs`): PCI scan,
  enumeration, HID boot keyboard/mouse, `usbinfo` diagnostics; HID keys feed
  the keyboard ring and mouse motion moves the framebuffer cursor.  Polling
  happens from the shell idle loop / `console::read_byte_blocking`, never
  from IRQ context.  `scripts/usb-smoke.sh` injects QMP input events and
  proves the counters advance through the USB endpoints.
- Full requested `kports/` package set (`kports/PACKAGES.md`): 25 new
  recipes including `zold-kernel`, `zold-loader-legacy`, `zold-loader-efi`,
  `kinit`, `zold-core-ultils`, `zold-system-lib`, and the `kpkg-deps`
  dependency-order helper.  Real packages are staged with `kpkg build`;
  scaffolds (`kcc++`, `zold-headers`, `grep`, `vim`, ...) fail loudly.
  `scripts/kpkg-test.sh` now asserts every requested name has a recipe.
- Builds link with GNU `ld.bfd`; there is no LLVM/LLD anywhere in the tree.
- Independent `zold-loader` bootloader (`loader/`, `scripts/loader-build.sh`):
  a BIOS MBR stage 1 (E820 enumeration, extended-read stage-2 load) plus a
  32-bit stage 2 that ATA PIO-reads the kernel ELF and initramfs from a raw
  disk image, builds a Multiboot2 info block and jumps to the kernel entry.
  `scripts/loader-smoke.sh` proves a full boot with no GRUB involved.
- Process machinery in the compat layer: `fork`/`execve`/`wait4`, pipes,
  `poll`, `dup*`, cwd + `chroot` jail-root resolution, shared descriptor
  tables; `execve` validates the ELF synchronously (`ENOENT`/`ENOEXEC`).
  `int 0x80` now dispatches the Zold-native table; `syscall` serves Linux.
- Native userspace in `user/`: `zoldrt` runtime (argv/envp entry, fork/exec/
  wait/pipe/stat/chroot wrappers), coreutils subset (`echo cat ls pwd true
  false`), the native `ksh` shell (pipelines, redirection, control flow,
  functions, globbing, `ENOEXEC` script fallback) and the `kinit` init stub
  running `/etc/kinit.d/*.sh`. User stacks grew from 64 KiB to 256 KiB.
- `kpkg`, the source-based package manager implemented **entirely as a
  shell script** (`kports/kpkg/kpkg`, run by `/bin/ksh`), with
  `scripts/kpkg-test.sh` host proof; `kports/` restructured into the named
  packages (`kcc`, `klibc`, `klibc-extensions`, `jails`, `kash`, `ksh`,
  `kzsh`, `zoldos-coreutils`, `zoldos-binutils`, `kinit-rc`,
  `kinit-scripts`, `rust-minimal`, `rust-runtime`, `zold-runtime-dir`).
  Scaffolds fail loudly instead of faking builds.
- Isolated Linux x86_64 syscall ABI layer in `src/compat/linux/` (the Zold
  kernel itself stays its own kernel): `syscall` entry via STAR/LSTAR/SFMASK
  and EFER.SCE, `iretq` return, validated `copy_from_user`/`copy_to_user`,
  ELF64 loader with auxv, `brk`/`mmap`, file descriptors over the initramfs,
  `arch_prctl` FS/GS, `uname`, clocks and `getdents64`. User faults terminate
  the program instead of halting the kernel.
- Embedded initramfs (`src/fs/`, USTAR parser) packed by
  `scripts/user-build.sh`; native Rust ring-3 program `user/` (`/bin/hello`)
  plus `/etc/motd`, exercised at boot and from the shell (`ls`, `cat`, `run`).
- Out-of-tree `kports/` package repository (initially musl/coreutils/
  linux-kpi placeholders, since restructured into the named packages above).
  Recipes are not part of the default kernel build.

### Fixed

- `tar` USTAR numeric fields are zero-padded on the left (the octal size,
  mode and checksum used to be written left-aligned, so `tar -tf` parsed a
  15-byte size as ~2 GiB and reported `tar: truncated archive`).
- The shared open-description and pipe tables now recycle freed slots
  instead of growing forever, so 100000 open/close cycles no longer exhaust
  the kernel heap.
- `mmap` rejects a request larger than the frames available to back it with
  a clean `ENOMEM` and rolls back any partial mapping, instead of draining
  the frame allocator after a 512 MiB request.
- Pipes buffer up to 1 MiB and the kernel heap is 4 MiB, so a producer that
  outlives its consumer (`cat /bin/ksh | true`) finishes instead of wedging
  the cooperative loader.
- `ksh` stack overflow on script `if` blocks: the ~16 KiB-per-level token
  table moved to depth-indexed static storage and multi-component globs
  (`/kports/*/recipe.sh`) now expand component by component — `kpkg list`
  works in ring 3.
- Initramfs staging no longer copies `recipe.sh`/`package.sh` into
  `/etc/kinit.d` (only numbered `[0-9][0-9]-*.sh` run-command scripts).
- Host ELF-parser tests (`PartialEq` on `ElfImage`/`Segment`, payload length).
- A ring-3 demo crashed on an unaligned `movdqa`: the user `_start` now aligns
  RSP to the System V convention before calling into Rust.

## [0.1.0] — 2026-12-11

First working bootstrap release. The kernel boots on QEMU from a GRUB
Multiboot2 ISO and reaches an interactive shell.

### Added

- Multiboot2 entry: 32-bit GRUB hand-off, long-mode trampoline, higher-half
  page tables covering the first 4 GiB, and a far jump into Rust.
- Freestanding ELF build with a custom linker script, `ld.lld`, static
  relocation and no external crates.
- Serial (COM1) and VGA text console with a shared `print!`/`println!` layer.
- CPU identification and setup: CPUID report, CR0.WP/MP, CR4.OSFXSR/OSXMMEXCPT,
  EFER.NXE.
- Bounded, host-tested Multiboot2 parser for memory maps, modules and loader
  metadata.
- Bitmap physical frame allocator for the first 4 GiB with contiguous
  allocation and host tests.
- First-fit coalescing heap with a 32-byte allocation header, double-free
  detection and host tests; registered as the kernel `GlobalAlloc`.
- Four-level paging helpers: `map_page`, `unmap_page`, `translate`, huge-page
  awareness and `remove_identity_map`.
- GDT with kernel/user segments and a TSS with RSP0 and an IST1 double-fault
  stack.
- 256-entry IDT with exception stubs, 16 remapped IRQs and a DPL3 `int 0x80`
  syscall gate.
- Exception reporting with register dump and decoded page-fault information.
- 8259 PIC remapping and masking, PIT at 100 Hz, and `sleep_ms`.
- PS/2 keyboard driver with shift/control/alt/caps-lock handling and a ring
  buffer.
- First cooperative kernel-mode process on a dedicated 64 KiB stack, via a
  small assembly stack switch.
- Five integrated runtime self-tests: frames, contiguous frames, heap,
  paging and timer.
- Interactive shell over COM1 and the PS/2 keyboard with `help`, `version`,
  `mem`, `frames`, `heap`, `uptime`, `test`, `clear`, `echo` and `halt`.
- Host unit tests (21), a headless boot smoke test and a serial shell smoke
  test.

### Fixed

- The IDT was optimized away because `lidt` declared `nomem`; the table now has
  external linkage and the instruction declares its memory operand.
- SSE state save/restore in interrupt stubs required CR4.OSFXSR/OSXMMEXCPT,
  which are now enabled during CPU setup.
- Keyboard scan-code tables were one entry short for caps lock.
- Several host tests had incorrect assumptions about frame alignment and the
  heap PML4 slot; they now test the real behaviour.
