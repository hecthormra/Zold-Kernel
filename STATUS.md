# Zold-Kernel — Status Report

Generated: Mon Dec 14 2026
Project: ZoldOS bootstrap kernel (freestanding x86_64, Rust)
Current version: 0.1.0 (Cargo.toml)

## Build environment (this machine)

* Rust toolchain: 1.99.0 (installed via rustup, matches `rust-toolchain.toml`)
* Host: x86_64-unknown-linux-gnu
* NOT available (no root): `qemu-system-x86_64`, `grub-mkrescue`/`grub2-mkrescue`,
  `xorriso` — so boot/smoke/UEFI/loader/USB tests cannot run here.

## Verified results

### Build
```
./scripts/build.sh   ->  build/zold-kernel   (OK, one benign RWX linker warning)
```
The kernel compiles cleanly as a freestanding ELF (`x86_64-unknown-linux-gnu`,
`ld.bfd`, custom linker script, higher-half direct map, W^X sections). The
initramfs is built by `scripts/user-build.sh` into `build/initramfs.tar`.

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

### Source claims verified by inspection
All README / ARCHITECTURE.md / BOOTSTRAP.md / ROADMAP.md feature claims are
backed by implemented source:

| Area | Status | Evidence |
|------|--------|----------|
| Multiboot2 + GRUB ISO boot path | Implemented | `src/boot/entry.S`, `boot/grub/grub.cfg`, `scripts/iso.sh` |
| 32→64-bit trampoline + higher-half page tables | Implemented | `src/boot/entry.S`, `src/arch/x86_64/paging.rs` |
| Serial + VGA console | Implemented | `src/drivers/serial.rs`, `src/drivers/vga.rs`, `src/console/mod.rs` |
| CPUID, NX, WP, SSE setup | Implemented | `src/cpu/mod.rs` |
| Bitmap frame allocator (host-tested) | Implemented + tested | `src/memory/frame.rs` |
| First-fit coalescing heap + GlobalAlloc | Implemented + tested | `src/memory/heap.rs` |
| Four-level paging map/unmap/translate | Implemented + tested | `src/arch/x86_64/paging.rs` |
| GDT, TSS, IST1 double-fault stack | Implemented | `src/arch/x86_64/gdt.rs` |
| IDT, exception reporting, syscall gate stub | Implemented | `src/arch/x86_64/idt.rs`, `src/interrupts/stubs.S` |
| PIC remap, PIT 100 Hz, PS/2 keyboard | Implemented | `src/drivers/pic.rs`, `src/drivers/pit.rs`, `src/drivers/keyboard.rs` |
| First kernel process on own stack | Implemented | `src/bootstrap/process.rs` |
| Integrated runtime self-tests (5) | Implemented | `src/bootstrap/selftest.rs` |
| Serial/VGA shell (17 commands) | Implemented | `src/bootstrap/shell.rs` |
| W^X kernel image split | Implemented | `src/memory/mod.rs` (`protect_kernel_image`) |
| Huge-page direct map demoted to 4 KiB | Implemented | `src/arch/x86_64/paging.rs` (`demote_huge_direct_map`) |
| Guard pages below kernel stacks | Implemented | `src/bootstrap/mod.rs`, `paging::register_guard_page` |
| Demand-mapped recoverable page faults | Implemented | `src/interrupts/mod.rs` |
| OOM `[oom]` report hook | Implemented | `src/memory/heap.rs` |
| Ring-3 entry via `iretq` frame | Implemented | `src/compat/linux/process.rs`, `interrupts/stubs.S` |
| Linux x86_64 syscall ABI (syscall + int 0x80) | Implemented | `src/compat/linux/mod.rs` (`handle` / `handle_native`) |
| ELF64 loader for static user programs | Implemented | `src/compat/linux/elf.rs` |
| `copy_from/to_user` with PTE_USER validation | Implemented | `src/compat/linux/uaccess.rs` |
| Per-process brk/mmap heap and stack | Implemented | `src/compat/linux/process.rs` |
| fork/execve/wait4 | Implemented | `src/compat/linux/process.rs` |
| Pipes and poll | Implemented | `src/compat/linux/process.rs` (`sys_pipe2`, `sys_poll`) |
| Credentials (uid/gid/saved/supplementary) | Implemented | `src/compat/linux/process.rs` |
| UFS2 writable root on in-RAM disk | Implemented | `src/fs/ufs2.rs`, `src/fs/root.rs` |
| Initramfs as separate Multiboot2 module | Implemented | `src/kernel/mod.rs`, `scripts/iso-hybrid.sh` |
| Native `ksh` shell + coreutils subset | Implemented | `user/` |
| Native `login` with SHA-512-crypt `/etc/shadow` | Implemented | `user/` |
| `kpkg` shell-script package manager | Implemented | `kports/kpkg/` |
| Independent `zold-loader` BIOS bootloader | Implemented | `loader/` (MBR + stage 2) |
| Independent `zold-loader-efi` UEFI bootloader | Implemented | `loader-efi/` |
| BIOS+UEFI hybrid ISO | Implemented | `scripts/iso-hybrid.sh` |
| Polled UHCI USB + HID keyboard/mouse | Implemented | `src/drivers/usb.rs` |
| Framebuffer console (GOP) + mouse cursor | Implemented | `src/drivers/fb.rs` |
| BSP Local APIC timer (100 Hz, vector 0x30) | Implemented | `CHANGELOG.md` (unreleased), xAPIC MMIO |
| Initramfs module (not embedded by default) | Implemented | `CHANGELOG.md` (unreleased) |

## What does NOT work yet / limitations

1. **No boot verification on this machine.** QEMU, GRUB and xorriso are not
   installed (no root to `apt install`). Build + host tests pass; boot smoke,
   shell smoke, loader smoke, UEFI smoke and USB smoke tests (`make check`)
   were not executed here.

2. **Single CPU only.** No SMP, no per-CPU data, no secondary-core bring-up
   (ROADMAP 0.3.0 items: IOAPIC/HPET/TSC-deadline, GS-base per-CPU,
   preemptive scheduler, kernel threads, ACPI parsing).

3. **No preemptive scheduler.** The bootstrap process is cooperative;
   `Process::start` switches RSP and jumps. Ring-3 programs run synchronously
   (parent suspended until child exits).

4. **No ATA/AHCI block driver, no partition table parsing.** The disk is
   in-RAM today (ROADMAP 0.5.0 items).

5. **No device files / general VFS layer.** File operations route through the
   UFS2 root only (ROADMAP 0.6.0 item).

6. **No networking** (not even loopback) (ROADMAP 0.6.0 item).

7. **No audio drivers** (long-term).

8. **No self-hosting toolchain / native package format** (long-term). The
   kernel is built with the host `x86_64-unknown-linux-gnu` toolchain; `kcc`,
   `rust-minimal` etc. exist only as `kports/` recipes.

9. **Signals** are future work (ROADMAP notes "signals still future work"
   alongside pipes/poll).

10. **Guard pages for user stacks** are future work (ROADMAP 0.4.0 notes
    "guard pages are still future work").

11. **Per-process CR3 switching** is future work (user pages share the kernel
    address space today, `PTE_USER` validated via `copy_from/to_user`).

12. Linker warning: one LOAD segment has RWX permissions (expected for a
    freestanding kernel; could be hardened by splitting boot RW data).

## Proposed plan

### Phase 1 — Verification (no code changes)
Install QEMU/GRUB/xorriso (or request root) and run the full test matrix:
```
make check        # unit + kpkg + boot + shell + loader + EFI + USB
```
Expected: smoke.sh, shell-smoke.sh, loader-smoke.sh, efi-smoke.sh, usb-smoke.sh
all pass in QEMU/OVMF (they are real executions per ARCHITECTURE.md §10).

### Phase 2 — Hardening (low risk, high value)
* Eliminate the RWX LOAD segment warning by separating `.boot.data`/`.boot.bss`
  from executable boot code in `linker.ld`.
* Add user-stack guard pages (ROADMAP 0.4.0 carry-over).
* Add per-process CR3 switching / address spaces (isolation foundation).

### Phase 3 — Storage & VFS (ROADMAP 0.5.0 / 0.6.0)
* ATA/AHCI block driver + partition table parsing (real disk support).
* General VFS layer + device files (`/dev/ttyS0`, `/dev/null`, etc.).

### Phase 4 — Scheduling & SMP (ROADMAP 0.3.0)
* IOAPIC / HPET / TSC-deadline timer.
* Per-CPU data via GS base.
* Preemptive round-robin scheduler with context switching.
* ACPI table parsing (RSDP/XSDT/MADT) for CPU/IRQ discovery.

### Phase 5 — Networking & long-term
* Loopback device, then NIC driver.
* Audio drivers.
* Self-hosting toolchain (`kcc`, `rust-minimal`) and native package format.

### Immediate next step (this session)
Nothing to change yet per the request. Once QEMU/GRUB/xorriso are available,
run `make check` to confirm the boot path end-to-end.
