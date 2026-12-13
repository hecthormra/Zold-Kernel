# Roadmap

The current release is a working single-CPU bootstrap kernel. The milestones
below are ordered so that each one builds on a tested foundation.

## 0.1.0 — Bootstrap kernel (done)

- [x] Multiboot2 + GRUB ISO boot path
- [x] 32 → 64-bit trampoline and higher-half page tables
- [x] Serial + VGA console
- [x] CPUID reporting, NX, WP, SSE setup
- [x] Multiboot2 parsing (host-tested)
- [x] Bitmap frame allocator (host-tested)
- [x] First-fit coalescing heap and `GlobalAlloc` (host-tested)
- [x] Four-level paging map/unmap/translate
- [x] GDT, TSS, IST1 double-fault stack
- [x] IDT, exception reporting, syscall gate stub
- [x] PIC remap, PIT 100 Hz, PS/2 keyboard
- [x] First kernel process on its own stack
- [x] Integrated runtime self-tests
- [x] Serial/VGA shell
- [x] Unit, boot and shell smoke tests

## 0.2.0 — Real memory protection (done)

- [x] Split kernel text/rodata/data/bss into separate W^X mappings
      (`memory::protect_kernel_image`: text RX, rodata R, data/bss RW+NX,
      with unmapped guard pages between sections and after `.bss`)
- [x] Remove the 2 MiB huge-page direct map in favour of on-demand 4 KiB pages
      (`paging::demote_huge_direct_map` splits all 2048 entries into 4 KiB
      tables after the heap is up; pages unmapped later are re-mapped on
      demand by the fault handler)
- [x] Guard page below each kernel stack (boot stack, TSS RSP0 and IST1
      stacks, bootstrap-process stack; registered in `paging` and reported
      by name on overflow)
- [x] Handle and report page faults without halting where recovery is possible
      (ring-0 not-present direct-map faults are demand-mapped and resumed;
      guard-page hits and protection faults are reported and halt, ring-3
      faults still terminate only the program)
- [x] Add an `alloc::alloc` error hook that reports OOM instead of aborting
      (the `GlobalAlloc` failure path counts the event in the heap stats
      and writes an `[oom]` report with the failed layout to the serial
      console before the default alloc-error panic stops the kernel)

## 0.3.0 — Timers, scheduling and SMP groundwork

- [ ] APIC + IOAPIC, HPET or TSC deadline timer
- [ ] Per-CPU data via GS base
- [ ] Preemptive round-robin scheduler with context switching
- [ ] Kernel threads with priorities and sleeping
- [ ] ACPI table parsing (RSDP/XSDT/MADT) for CPU and IRQ discovery

## 0.4.0 — User mode (done)

- [x] Ring-3 entry with a proper `iretq` frame
- [x] User pages with `PTE_USER` in the shared address space (`copy_from/to_user`
      validated); per-process CR3 switching is still future work
- [x] ELF64 loader for static user programs, with argc/argv/auxv
- [x] Linux x86_64 syscall ABI via `syscall` (STAR/LSTAR/SFMASK) plus the legacy
      `int 0x80` gate: write/read, openat, brk/mmap, arch_prctl, uname, time, ...
- [x] User pointer validation helpers (`compat/linux/uaccess.rs`)
- [x] Per-process heap (`brk`) and stack; guard pages are still future work

## 0.5.0 — Storage and filesystem

- [x] PCI enumeration (used by the UHCI USB driver)
- [ ] ATA/AHCI block driver (the disk is in-RAM today)
- [ ] Partition table parsing
- [x] A minimal read-only filesystem: embedded initramfs (USTAR)
- [x] Writable UFS2 root filesystem on a 16 MiB in-RAM disk, seeded from the
      initramfs at boot (`src/fs/ufs2.rs`, `src/fs/root.rs`); mount failure is
      fatal, the initramfs fallback exists only before mount/in host tests
- [ ] Load the initramfs as a separate module instead of embedding it in the
      kernel image (plan):
      1. Kernel: prefer the Multiboot2 module (`BootData` already parses it;
         the EFI loader already hands off `\INITRD.TAR` as a module) and fall
         back to the embedded archive only when no module is present
         (host tests keep the embedded path via `include_bytes!` cfg).
      2. `fs::initramfs::init` takes the module bytes when present; the UFS2
         seed and the read-only facade consume whichever archive won.
      3. Build: `scripts/build.sh` stops embedding `build/initramfs.tar`
         (`option_env!`/cfg-gated include), shrinking the kernel ELF well
         below the 0x400000 loader line the linker ASSERT guards.
      4. Every boot path must deliver the module: GRUB (`module` directive
         in grub.cfg), zold-loader (already packs it after the kernel),
         zold-loader-efi (already hands it off).  Smoke tests must cover a
         module-only boot (kernel built without the embedded archive).

## 0.6.0 — ZoldOS userspace

- [x] Init stub (`/bin/kinit`) running `/etc/kinit.d/*.sh` via `/bin/ksh`
- [x] Process creation (`fork`/`execve`/`wait4`) in the compat layer
- [x] Pipes and `poll` (signals still future work)
- [x] Native `ksh` shell + coreutils subset (echo/cat/ls/pwd/true/false/mkdir/rm/touch)
- [x] Native `login` with SHA-512-crypt `/etc/shadow` verification; on success
      it drops privileges with `setgroups`/`setgid`/`setuid` (ids, home and
      shell from `/etc/passwd`) before execing the user's shell
- [x] Kernel uid/gid model in the compat layer: real/effective/saved ids,
      supplementary groups, `setuid`/`setgid`/`setre*`/`setres*`/`chown`
      family, per-file owners in UFS2 and permission checks on open/create/
      mkdir/unlink/chmod/chdir/exec; native `id`/`chmod`/`chown` applets
      (`zold-user-permision`)
- [x] Shell-script package manager `kpkg` + `kpkg-deps` and the full `kports/` recipe set
- [x] Independent `zold-loader` bootloader (alternative to the GRUB ISO)
- [x] Independent `zold-loader-efi` UEFI bootloader + BIOS/UEFI hybrid ISO
- [x] Polled UHCI USB host controller with HID keyboard/mouse; framebuffer
      console (Multiboot2/GOP) with a software mouse cursor
- [x] Writable filesystems (UFS2 root; ring-3 create/write/append/mkdir/unlink)
- [ ] Device files and a general VFS layer
- [ ] Networking (starting with a loopback device)

## Long-term

- Symmetric multiprocessing and per-CPU scheduling
- Audio drivers (USB and framebuffer drivers are done)
- Self-hosting toolchain and package format for ZoldOS
