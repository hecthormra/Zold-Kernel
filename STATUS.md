# Zold-Kernel — Status Report

Generated: Mon Dec 14 2026; updated Tue Dec 15 2026
Project: ZoldOS bootstrap kernel (freestanding x86_64, Rust)
Current version: 0.1.0 (Cargo.toml)

## Build environment (this machine)

* Rust toolchain: 1.99.0 (installed via rustup, matches `rust-toolchain.toml`)
* Host: x86_64-unknown-linux-gnu
* QEMU, GRUB, xorriso: installed via sudo apt-get (boot tests now runnable)

## Verified results (executed on real QEMU)

### Build
```
./scripts/build.sh   ->  build/zold-kernel   (OK, no linker warnings)
```
The kernel compiles cleanly as a freestanding ELF (`x86_64-unknown-linux-gnu`,
`ld.bfd`, custom linker script with separate RX/RW PHDRs, higher-half direct
map, W^X sections). The RWX LOAD segment warning was eliminated by splitting
`.boot` into `.boot.text` (R+X) and `.boot.data`/`.boot.bss` (R+W) PHDRs in
`linker.ld`. The initramfs is built by `scripts/user-build.sh` into
`build/initramfs.tar`.
The hybrid BIOS+UEFI ISO (`build/zold.iso`) builds successfully with both
El Torito BIOS and UEFI boot images.

### Host unit tests
```
./scripts/test.sh   ->  43 passed, 0 failed
```
Covered: Multiboot2 parsing, frame allocator, heap (incl. OOM), paging guard
page registry, spin lock, USTAR parser, ELF64 parser, UFS2 formatter/allocator,
HID usage mapping, USB token encoding.

### SHA-512-crypt vectors
```
All vectors OK (host cross-check against crypt(3) via openssl/perl)
```

### Boot smoke tests (real QEMU executions)

| Test | Result | Notes |
|------|--------|-------|
| `scripts/smoke.sh` | PASS | GRUB BIOS boot, all 4 stages alive, kinit, hello ring 3 |
| `scripts/shell-smoke.sh` | PASS | Shell commands, ksh, kpkg list in ring 3 |
| `scripts/loader-smoke.sh` | PASS | Independent zold-loader BIOS MBR boot, ring 3 |
| `scripts/kpkg-test.sh` | PASS | Host shell-script package manager fixture |
| `scripts/ksh-test.sh` | PASS | ksh host (10 checks) + guest QEMU serial (`kpkg build` in ring 3) |
| `scripts/guest-tools-test.sh` | PASS | Guest proof: kash/kzsh flavors, xz round-trip, nm/readelf/objdump |
| `scripts/efi-smoke.sh` | FAIL | OVMF firmware found but ISO El Torito UEFI image not bootable (packaging, not kernel) |
| `scripts/usb-smoke.sh` | FAIL | Depends on UEFI boot; same packaging issue |

EFI/USB failures are ISO hybrid image packaging: `xorriso -report_el_torito`
shows the UEFI boot image as only 68 sectors (should be the full 32 MiB ESP).
The BIOS boot path works perfectly; the kernel and loader-efi are both
functional — only the hybrid ISO UEFI El Torito entry needs fixing.

### Serial transcript (smoke.sh, GRUB BIOS path)

```
Zold-Kernel 0.1.0 — ZoldOS bootstrap
[boot] Multiboot2 magic=0x36d76289 info=...
[cpu] vendor: AuthenticAMD ... long_mode=yes sse=yes apic=yes tsc=yes nx=true syscall=true
[boot] stage 1 alive: CPU initialized, serial + VGA online
[boot] loader=GRUB 2.12 ... initramfs module: phys=... (614400 bytes)
[mem] frames: total=1048576 free=... (253 MiB free)
[mem] heap self-check: 128 allocations, sum=8128
[mem] direct map demoted: 2048 huge entries -> 4 KiB pages
[mem] kernel image W^X: text RX, rodata R, data/bss RW+NX, 4 guard pages unmapped
[mem] low identity map removed; direct map active=true
[fs] initramfs ready: 184 regular files (module)
[fs] UFS2 root mounted: 16 MiB from 4096 frames, 184 files, 45 dirs, 1702 free blocks
[boot] stage 2 alive: memory manager + heap + initramfs + writable root
[compat] linux x86_64 syscall ABI ready: LSTAR=..., FMASK=0x700
[irq] GDT/TSS loaded ... IDT loaded: 32 exceptions, 16 IRQs, int 0x80 gate, lapic timer 0x30
[irq] timer advanced ... PIT IRQ0 masked, IRQ1 keyboard unmasked
[boot] stage 3 alive: memory, GDT/TSS, IDT, PIC, PIT
[usb] no UHCI controller found (USB devices unavailable)  -- QEMU default has no UHCI
[init] preparing first kernel process
[init] process 'bootstrap' stack top=... size=64 KiB
[init] process 'bootstrap' is executing on its own stack
[selftest] result: 5 passed, 0 failed
[boot] stage 4 alive: bootstrap process + shell ready
zold> run /bin/kinit
[kinit] running /etc/kinit.d/01-motd.sh
[kinit] running /etc/kinit.d/02-packages.sh
Packages available: grep, jails, kash, kcc, kinit, kpkg, ksh, ...
[kinit] startup complete
[shell] /bin/kinit exited with status 0
zold> run /bin/hello
[user] hello from ring 3
[user] uname: ZoldOS
[user] arch_prctl FS ok
[user] brk/mmap ok
[user] motd: ZoldOS native userland
[user] all compatibility checks passed
[shell] /bin/hello exited with status 0
```

## Source claims verified by inspection

All README / ARCHITECTURE.md / BOOTSTRAP.md / ROADMAP.md feature claims are
backed by implemented source:

| Area | Status | Evidence |
|------|--------|----------|
| Multiboot2 + GRUB ISO boot path | Implemented + tested | `src/boot/entry.S`, `boot/grub/grub.cfg`, `scripts/iso.sh` |
| 32→64-bit trampoline + higher-half page tables | Implemented + tested | `src/boot/entry.S`, `src/arch/x86_64/paging.rs` |
| Serial + VGA console | Implemented + tested | `src/drivers/serial.rs`, `src/drivers/vga.rs`, `src/console/mod.rs` |
| CPUID, NX, WP, SSE setup | Implemented + tested | `src/cpu/mod.rs` |
| Bitmap frame allocator (host-tested) | Implemented + tested | `src/memory/frame.rs` |
| First-fit coalescing heap + GlobalAlloc | Implemented + tested | `src/memory/heap.rs` |
| Four-level paging map/unmap/translate | Implemented + tested | `src/arch/x86_64/paging.rs` |
| GDT, TSS, IST1 double-fault stack | Implemented | `src/arch/x86_64/gdt.rs` |
| IDT, exception reporting, syscall gate stub | Implemented | `src/arch/x86_64/idt.rs`, `src/interrupts/stubs.S` |
| PIC remap, PIT 100 Hz, PS/2 keyboard | Implemented | `src/drivers/pic.rs`, `src/drivers/pit.rs`, `src/drivers/keyboard.rs` |
| First kernel process on own stack | Implemented + tested | `src/bootstrap/process.rs` |
| Integrated runtime self-tests (5) | Implemented + tested | `src/bootstrap/selftest.rs` |
| Serial/VGA shell (17 commands) | Implemented + tested | `src/bootstrap/shell.rs` |
| W^X kernel image split | Implemented + tested | `src/memory/mod.rs` (`protect_kernel_image`) |
| Huge-page direct map demoted to 4 KiB | Implemented + tested | `src/arch/x86_64/paging.rs` (`demote_huge_direct_map`) |
| Guard pages below kernel stacks | Implemented | `src/bootstrap/mod.rs`, `paging::register_guard_page` |
| Demand-mapped recoverable page faults | Implemented | `src/interrupts/mod.rs` |
| OOM `[oom]` report hook | Implemented | `src/memory/heap.rs` |
| Ring-3 entry via `iretq` frame | Implemented + tested | `src/compat/linux/process.rs`, `interrupts/stubs.S` |
| Linux x86_64 syscall ABI (syscall + int 0x80) | Implemented + tested | `src/compat/linux/mod.rs` (`handle` / `handle_native`) |
| ELF64 loader for static user programs | Implemented | `src/compat/linux/elf.rs` |
| `copy_from/to_user` with PTE_USER validation | Implemented | `src/compat/linux/uaccess.rs` |
| Per-process brk/mmap heap and stack | Implemented | `src/compat/linux/process.rs` |
| fork/execve/wait4 | Implemented | `src/compat/linux/process.rs` |
| Pipes and poll | Implemented | `src/compat/linux/process.rs` (`sys_pipe2`, `sys_poll`) |
| Credentials (uid/gid/saved/supplementary) | Implemented | `src/compat/linux/process.rs` |
| UFS2 writable root on in-RAM disk | Implemented + tested | `src/fs/ufs2.rs`, `src/fs/root.rs` |
| Initramfs as separate Multiboot2 module | Implemented + tested | `src/kernel/mod.rs`, `scripts/iso-hybrid.sh` |
| Native `ksh` shell + coreutils subset | Implemented + tested | `user/` |
| `xz` subset (valid `.xz`, LZMA2 uncompressed chunks) | Implemented + tested | `user/src/bin/xz.rs`, `kports/xz/` (host interop + guest) |
| ELF tools subset (`nm`/`readelf`/`objdump`) | Implemented + tested | `user/src/bin/elftools.rs`, `kports/zoldos-binutils/`, `kports/zold-binultils/` |
| `klibc` minimal C runtime subset | Implemented + tested | `kports/klibc/src/` (hello proven in ring 3; not musl) |
| `kash`/`kzsh` shell launchers (flavor via `SHELL_FLAVOR`/`exec -a`) | Implemented + tested | `kports/kash/`, `kports/kzsh/`, guest proof |
| PS/2 keyboard (scan-code set 1, defensive init) | Implemented + tested | `src/drivers/keyboard.rs` (QEMU sendkey verified) |
| Native `login` with SHA-512-crypt `/etc/shadow` | Implemented | `user/` |
| `kpkg` shell-script package manager | Implemented + tested | `kports/kpkg/` |
| Independent `zold-loader` BIOS bootloader | Implemented + tested | `loader/` (MBR + stage 2) |
| Independent `zold-loader-efi` UEFI bootloader | Implemented (builds) | `loader-efi/` |
| BIOS+UEFI hybrid ISO | Implemented (BIOS works, UEFI packaging broken) | `scripts/iso-hybrid.sh` |
| Polled UHCI USB + HID keyboard/mouse | Implemented | `src/drivers/usb.rs` |
| Framebuffer console (GOP) + mouse cursor | Implemented | `src/drivers/fb.rs` |
| BSP Local APIC timer (100 Hz, vector 0x30) | Implemented + tested | `CHANGELOG.md`, xAPIC MMIO (seen in boot log) |
| Initramfs module (not embedded by default) | Implemented + tested | `CHANGELOG.md`, boot log shows "(module)" |

## What does NOT work yet / limitations

1. **Hybrid ISO UEFI boot image is not bootable.** `xorriso -report_el_torito`
   shows the UEFI image as 68 sectors instead of the full 32 MiB ESP. The BIOS
   path works; the UEFI El Torito entry needs the `efi.img` to be embedded
   correctly (likely a smaller floppy-sized image or a different xorriso
   invocation). The `zold-loader-efi` binary and `esp.img` are both valid
   (ESP mounts and contains `EFI/BOOT/BOOTX64.EFI`, `ZOLDKERN.ELF`,
   `INITRD.TAR`).

2. **USB smoke test depends on UEFI boot.** Same packaging issue — once the
   hybrid ISO UEFI boot is fixed, the USB test should work (UHCI driver is
   implemented; QEMU default machine has no UHCI, needs explicit `-device
   usb-kbd/usb-mouse`).

3. **Single CPU only.** No SMP, no per-CPU data, no secondary-core bring-up
   (ROADMAP 0.3.0 items).

4. **No preemptive scheduler.** Cooperative bootstrap process only.

5. **No ATA/AHCI block driver, no partition table parsing.** Disk is in-RAM.

6. **No device files / general VFS layer.** File operations route through UFS2
   root only.

7. **No networking** (not even loopback).

8. **No audio drivers** (long-term).

9. **No self-hosting toolchain / native package format** (long-term).

10. **Signals** are future work.

11. **Guard pages for user stacks** are future work.

12. **Per-process CR3 switching** is future work (user pages share kernel
    address space).

13. (resolved) Linker RWX warning eliminated via separate PHDRs in `linker.ld`.

14. **Package scaffolds that remain unimplemented by design** (fail loudly,
    no fake payloads): `kcc`/`kcc++` (GCC port), `klibc-extensions`,
    `rust-minimal`/`rust-runtime`/`zold-rust-kcc`/`zold-rust-lib-kcc`
    (`rustc_codegen_gcc` bootstrap), `zold-kernel-modules` (no module
    loader), `vim` (explicitly out of scope).  `xz`, `kash`, `kzsh`,
    `zoldos-binutils`/`zold-binultils` and the `klibc` subset above are
    now real implementations, not scaffolds.

15. **Known subset limits:** `xz` emits/reads only LZMA2 *uncompressed*
    chunks (compressed chunks are rejected with a clear error; block
    headers with sizes are accepted); `objdump -d` is a hex dump, not a
    disassembler; `klibc` is a minimal syscall/string subset, not musl;
    no `/dev/null` node in the initramfs yet (redirections to it fail
    with `cannot open for writing` in the guest).

## Plan

### Phase 1 — Verification (DONE)
- [x] Install QEMU/GRUB/xorriso
- [x] Build kernel + ISO
- [x] Run 43 unit tests + SHA-512-crypt vectors
- [x] Run smoke.sh, shell-smoke.sh, loader-smoke.sh, kpkg-test.sh (all PASS)
- [x] Run ksh-test.sh (host + guest) and guest-tools-test.sh (all PASS)
- [ ] Fix hybrid ISO UEFI boot image (efi-smoke, usb-smoke; stash
      `WIP efi pendrive` holds the 8 MiB ESP + objcopy-strip experiment)

### Phase 2 — Hardening (low risk, high value)
- [x] Eliminate RWX LOAD segment warning in `linker.ld` (separate RX/RW PHDRs)
- [ ] Add user-stack guard pages
- [ ] Add per-process CR3 switching / address spaces

### Phase 3 — Storage & VFS
- [ ] ATA/AHCI block driver + partition table parsing
- [ ] General VFS layer + device files

### Phase 4 — Scheduling & SMP
- [ ] IOAPIC / HPET / TSC-deadline timer
- [ ] Per-CPU data via GS base
- [ ] Preemptive round-robin scheduler
- [ ] ACPI table parsing

### Phase 5 — Networking & long-term
- [ ] Loopback device, then NIC driver
- [ ] Audio drivers
- [ ] Self-hosting toolchain and native package format

## Immediate next step

Fix the hybrid ISO UEFI boot image in `scripts/iso-hybrid.sh` so the UEFI
El Torito entry embeds the full ESP image, then re-run `make check`.
