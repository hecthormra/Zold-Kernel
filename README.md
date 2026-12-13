# Zold-Kernel

A from-scratch, freestanding x86_64 bootstrap kernel written in Rust. It is the
foundation for **ZoldOS** — its own kernel, with no Linux kernel, libc, BusyBox,
systemd or other external operating-system components. A separate, isolated
compatibility layer (`src/compat/linux/`) reimplements the public x86_64 Linux
system-call ABI in original Rust so native Zold programs (and, in the future,
unported static programs) can run in ring 3; unported programs are prepared
out of tree in `kports/` and are never linked into the kernel.

The kernel boots from a GRUB Multiboot2 ISO, from the independent
`zold-loader` raw disk image (`loader/`, a BIOS MBR + stage-2 bootloader that
needs no GRUB at all), or under UEFI from the independent `zold-loader-efi`
(freestanding Rust EFI application in `loader-efi/` that loads the kernel and
initramfs from a FAT16 ESP, reads the GOP framebuffer and exits boot services);
`scripts/iso-hybrid.sh` packs all three paths into one BIOS+UEFI hybrid ISO.
It brings the CPU into long mode with
its own page tables, initializes a physical frame allocator and a heap, installs
its own GDT/TSS and IDT, programs the 8259 PIC and PIT, and starts a first
kernel-mode bootstrap process that runs integrated self-tests and an interactive
shell.

```
Zold-Kernel 0.1.0 — ZoldOS bootstrap
[boot] stage 1: long mode ...
[mem]  frames: total=1048576 free=... 
[irq]  IDT loaded: 32 exceptions, 16 IRQs, syscall gate 0x80
[selftest] result: 5 passed, 0 failed
[boot] stage 4 alive: bootstrap process + shell ready
zold>
```

## Requirements

* Rust `1.85+` (the tree pins `1.99.0` in `rust-toolchain.toml`; the system
  toolchain is used when `rustup` is absent)
* GNU `ld.bfd` / `as` (no LLVM linker is used; host `rustc` still
  code-generates through its LLVM backend today — see
  `kports/rust-minimal/` for the `rustc_codegen_gcc`-based plan)
* `grub-mkrescue` / `grub2-mkrescue` (GRUB ISO path only)
* `python3` (`zold-loader` image packing only)
* `xorriso`
* `qemu-system-x86_64`
* `make` (optional convenience wrapper)

The build reuses the `x86_64-unknown-linux-gnu` object format because the host
toolchain ships `core` and `compiler_builtins` for it. The resulting image is a
freestanding ELF: no Linux ABI, no libc, custom entry point and linker script.

## Build, run and test

```sh
./scripts/build.sh       # produce build/zold-kernel
./scripts/iso.sh         # produce build/zold.iso (GRUB Multiboot2)
./scripts/iso-hybrid.sh  # hybrid BIOS+UEFI ISO (build/zold.iso)
./scripts/loader-build.sh # produce build/zold-loader.img (independent BIOS loader)
./scripts/efi-build.sh   # produce build/zold-loader-efi.efi + ESP image (UEFI)
./scripts/run.sh         # boot in QEMU, serial console on the terminal
./scripts/run.sh --gui   # boot with a QEMU window (VGA console visible)
./scripts/run-uefi.sh    # boot the hybrid ISO under OVMF/EDK2
./scripts/test.sh        # host unit tests (43 kernel tests + SHA-512-crypt vectors)
./scripts/smoke.sh       # headless boot test, checks stage banner + ring 3
./scripts/shell-smoke.sh # boots, drives kernel shell + ksh + kpkg + ztest regressions
./scripts/kpkg-test.sh   # host test of the shell-script package manager
./scripts/loader-smoke.sh # boots the zold-loader image (no GRUB) in QEMU
./scripts/efi-smoke.sh   # real UEFI boot under OVMF (GOP framebuffer, ring 3)
./scripts/usb-smoke.sh   # UHCI/HID smoke test via QMP-injected input events
make check               # unit + kpkg + boot + shell + loader + EFI + USB tests
```

At boot the kernel also mounts a writable UFS2 root filesystem on a 16 MiB
in-RAM disk and seeds it from the initramfs, so `/` is writable in ring 3
(redirections, `mkdir`, `append`, ... all persist for the boot session).

Memory protection (0.2.0): after the heap comes up, the trampoline's 2 MiB
huge-page direct map is demoted to 4 KiB pages and the kernel image is split
W^X — text RX, rodata read-only, data/bss RW+NX — with unmapped guard pages
between sections and below every kernel stack (boot, RSP0, IST1, bootstrap
process). Ring-0 not-present page faults on the direct map are recovered by
demand-mapping the page; heap exhaustion is reported as `[oom]` on the
serial console with the failed allocation layout.

The serial console is COM1 at 115200 8N1. The shell accepts input from the PS/2
keyboard and from COM1, so it can be used with or without a graphical display.

## Shell commands

| Command | Description |
| --- | --- |
| `help` | List commands |
| `version` | Kernel version |
| `mem` | Heap and frame summary |
| `frames` | Physical frame allocator statistics |
| `heap` | Heap allocator statistics |
| `uptime` | PIT ticks and milliseconds |
| `test` | Run the five integrated kernel self-tests |
| `clear` | Clear the VGA text console |
| `echo <text>` | Print text |
| `ls [path]` | List directory entries |
| `cat <path>` | Print a file |
| `mkdir <path>` | Create a directory (recursively) |
| `write <p> <text>` | Create or replace a file |
| `append <p> <text>` | Append text to a file |
| `rm <path>` | Remove a file or empty directory |
| `ufsinfo` | Writable UFS2 root statistics |
| `ufstest` | Exercise create/write/read/append/large-file on UFS2 |
| `usbinfo` | UHCI controller and HID device state |
| `run <path>` | Execute a native ELF program in ring 3 |
| `ksh [args...]` | Run the native Zold shell (`/bin/ksh`) |
| `kinit` | Run `/etc/kinit.d` startup scripts via `ksh` |
| `kpkg [args...]` | Run the shell-script package manager (`/bin/kpkg`) |
| `halt` | Stop the kernel |

## Source layout

```
src/
├── main.rs              # exported _start64 trampoline entry
├── kernel/mod.rs        # architecture-independent boot sequence
├── boot/
│   ├── entry.S          # Multiboot2 header, 32→64-bit trampoline, page tables
│   ├── mod.rs           # BootData, KERNEL_VMA, physical↔virtual helpers
│   └── multiboot.rs     # Multiboot2 parser (host-tested)
├── arch/x86_64/
│   ├── gdt.rs           # GDT, TSS, IST1 double-fault stack
│   ├── idt.rs           # 256-entry IDT and syscall gate
│   ├── paging.rs        # 4-level page table walk/map/unmap/translate
│   ├── mem.rs           # memcpy/memset/... compiler support routines
│   ├── port.rs          # port I/O
│   └── mod.rs           # interrupt flag, MSRs, stack switch, halt
├── memory/
│   ├── frame.rs         # bitmap frame allocator (host-tested)
│   ├── heap.rs          # first-fit coalescing heap + GlobalAlloc (host-tested)
│   └── mod.rs           # frame initialization, heap backing, stats
├── interrupts/
│   ├── stubs.S          # exception/IRQ entry stubs, fxsave/fxrstor
│   ├── pic.rs           # 8259 remap/mask/EOI
│   └── mod.rs           # dispatch and fault reporting
├── drivers/
│   ├── serial.rs        # COM1 16550 UART
│   ├── vga.rs           # 80×25 VGA text console via direct map
│   ├── fb.rs            # Multiboot2/GOP framebuffer console + mouse cursor
│   ├── keyboard.rs      # PS/2 scan-code set 1, IRQ1 ring buffer
│   ├── usb.rs           # polled UHCI host controller + HID keyboard/mouse
│   └── pit.rs           # 100 Hz timer and sleep
├── console/mod.rs       # serial + VGA output, print!/println!
├── cpu/mod.rs           # CPUID reporting, NX, WP, SSE enablement
├── bootstrap/
│   ├── mod.rs           # first kernel process
│   ├── process.rs       # dedicated-stack cooperative process
│   ├── selftest.rs      # integrated runtime self-tests
│   └── shell.rs         # serial/VGA shell
├── compat/linux/        # isolated Linux x86_64 ABI compatibility layer
│   ├── abi.rs           # syscall numbers, errno, UAPI structs, auxv
│   ├── elf.rs           # ELF64 parser for static user executables
│   ├── uaccess.rs       # copy_from/to_user validated against PTE_USER
│   ├── process.rs       # ring-3 loader, brk/mmap, file descriptors
│   └── mod.rs           # STAR/LSTAR/SFMASK setup + syscall dispatcher
├── fs/
│   ├── tar.rs           # deterministic USTAR parser (host-tested)
│   ├── initramfs.rs     # embedded initramfs image (also seeds the UFS2 root)
│   ├── ufs2.rs          # writable UFS2 filesystem: formatter, allocator, I/O
│   └── root.rs          # writable-root facade over UFS2 (+ initramfs fallback)
├── sync/mod.rs          # spin lock (host-tested)
loader/                  # independent zold-loader bootloader (BIOS MBR + stage 2)
loader-efi/              # independent zold-loader-efi bootloader (freestanding Rust UEFI app)
user/                    # native Rust ring-3 programs: hello, coreutils subset,
│                        #   ksh (native shell), kinit (init stub), login
│                        #   (SHA-512-crypt auth + setuid-family credential
│                        #   drop), id/chmod/chown, ps, stty, df, uptime
kports/                  # out-of-tree package recipes: kpkg, kinit-rc, kcc,
                         #   klibc, jails, kash/ksh/kzsh, rust-minimal, ...
```

## Design rules

* Rust only; assembly is limited to the boot trampoline and interrupt stubs.
* `no_std`, `no_main`, no global allocation before the heap exists.
* Every `unsafe` block is isolated and carries a safety comment.
* Hardware is programmed directly; nothing is simulated or stubbed.
* The Linux ABI lives only in `compat/linux/`; the Zold core never depends on
  Linux sources, and `kports/` stays outside the default build.
* The low identity map is removed after initialization; the kernel continues on
  the higher-half direct map.
* No external crates.

See [ARCHITECTURE.md](ARCHITECTURE.md), [BOOTSTRAP.md](BOOTSTRAP.md),
[ROADMAP.md](ROADMAP.md) and [CHANGELOG.md](CHANGELOG.md).

## License

Licensed under either of

* [MIT License](LICENSE-MIT) (`MIT`)
* [Apache License, Version 2.0](LICENSE-APACHE) (`Apache-2.0`)

at your option — the usual Rust dual-license arrangement. This matches the
`license` field in `Cargo.toml` / `user/Cargo.toml`. Zold-Kernel is an
original, clean-room implementation: the Linux compatibility layer in
`src/compat/linux/` reimplements the public x86_64 syscall ABI from
documentation; no Linux kernel (GPL) source is copied.
