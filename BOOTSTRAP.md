# Bootstrap Sequence

This document follows the kernel from the firmware hand-off to the interactive
shell. Every step below is implemented and runs in QEMU.

## Stage 0 — firmware and bootloader

Three supported boot paths hand the kernel an identical Multiboot2
hand-off, so everything below is shared:

1. **GRUB ISO** (`scripts/iso.sh`): SeaBIOS loads the El Torito ISO,
   GRUB reads `boot/grub/grub.cfg` and loads the ELF64 kernel.
2. **zold-loader** (`scripts/loader-build.sh`, see `loader/README.md`):
   SeaBIOS loads the loader's own MBR stage 1, which enumerates RAM
   (E820), loads stage 2 from LBA 1 and switches to protected mode;
   stage 2 ATA PIO-reads the kernel ELF and the initramfs from the raw
   disk image, copies the ELF segments to their physical addresses and
   builds the Multiboot2 info block (cmdline, loader name `zold-loader
   0.1.0`, initramfs module, meminfo, E820-derived memory map) at
   physical `0x3000`.
3. **zold-loader-efi** (`scripts/efi-build.sh`, see `loader-efi/README.md`):
   EDK2/OVMF loads the freestanding Rust EFI application from the FAT16
   ESP (`\EFI\BOOT\BOOTX64.EFI`), which reads `\ZOLDKERN.ELF` and
   `\INITRD.TAR`, locates the GOP framebuffer, exits boot services and
   jumps to the same kernel entry (`0x100018`) with the Multiboot2 info
   block low in memory and `EAX=0x36D76289`.  `scripts/iso-hybrid.sh`
   packs the BIOS and UEFI images into one hybrid ISO.

Either way the kernel is entered in **32-bit protected mode** at
`_start32` (physical `0x0010_0000`), with the Multiboot2 magic in `EAX`
and the information pointer in `EBX`.

## Stage 1 — long mode, CPU and console

`src/boot/entry.S` runs before any Rust code:

1. `cli`, `cld`, save `EAX`/`EBX` into `boot_magic`/`boot_info`.
2. Switch to the kernel-owned 16 KiB boot stack.
3. Check CPUID for long mode.
4. Enable SSE (clear CR0.EM/TS, set CR0.MP, CR4.OSFXSR/OSXMMEXCPT).
5. Zero and build the page tables: low identity + higher-half direct map for
   the first 4 GiB using 2 MiB pages.
6. Enable PAE, set EFER.LME, enable paging (CR0.PG|PE).
7. Load the minimal 64-bit GDT and far-jump to `_start64_low`.
8. Switch to the direct-map alias of the boot stack and jump to `_start64`.

Rust `_start64` then:

1. Initializes COM1 and the VGA text console.  When the bootloader
   provided a linear framebuffer (Multiboot2 framebuffer tag, e.g. the
   UEFI/GOP path), it is adopted as the console rasterizer instead
   (`[video] framebuffer ...`) and carries the software mouse cursor.
2. Prints the version banner and the Multiboot2 magic/pointer.
3. Validates the magic.
4. Runs `cpu::init`: CPUID report, CR0.WP, NX, SSE state.
5. Prints `[boot] stage 1 alive`.

## Stage 2 — memory manager and heap

1. `boot::multiboot::load` copies the Multiboot2 information into `BootData`.
   Parsing is bounded and validated; the parser is host-tested.
2. The low identity map remains until all Multiboot2 data has been copied and
   the frame allocator has claimed the kernel range.
3. `memory::init` builds the frame bitmap from the available memory regions,
   reserves the first 2 MiB, the kernel image, the Multiboot2 buffer and loaded
   modules, and reports statistics.
4. `memory::init_heap` allocates 512 frames, zeroes them, maps the 2 MiB heap
   window, and initializes the global allocator.
5. A first allocation self-check pushes 128 values into a `Vec`, verifies the
   sum, and drops it.
6. `paging::demote_huge_direct_map` replaces all 2048 2 MiB huge entries of
   the direct map with 4 KiB page tables (permissions preserved — the IDT
   does not exist yet, so nothing may gain NX here), and
   `memory::protect_kernel_image` applies the W^X split: boot code and
   `.text` RX, `.rodata` R, `.data`/`.bss` RW+NX, unmapped guard pages
   between sections, after `.bss` and below the boot stack.
7. `paging::remove_identity_map` clears PML4[0] and flushes the TLB. The kernel
   continues entirely on the higher-half direct map.
8. `fs::initramfs::init` parses the embedded USTAR image built by
   `scripts/user-build.sh`.
9. `fs::root::mount` allocates 4096 contiguous frames (16 MiB), formats a
   UFS2 volume there (`src/fs/ufs2.rs`) and seeds it from the initramfs
   archive, so `/` is writable for ring 3.  A mount failure is fatal (panic);
   the read-only initramfs facade is used only before mount and in tests.
10. Prints `[boot] stage 2 alive: memory manager + heap + initramfs + writable root`.

## Stage 3 — descriptors, interrupts and time

1. `gdt::init` installs the GDT, builds the TSS, sets RSP0 and IST1, loads the
   TSS with `ltr`.
2. `idt::init` installs 32 exception gates, 16 IRQ gates and the DPL3 `0x80`
   syscall gate. Vector 8 uses IST1.
3. `pic::init` remaps the 8259s to `0x20`/`0x28` and masks everything.
4. `pit::init` programs channel 0 for 100 Hz.
5. IRQ0 and IRQ1 are unmasked and `sti` executes.
6. `compat::linux::init` programs STAR/LSTAR/SFMASK and EFER.SCE (when the CPU
   supports `syscall`), so ring-3 programs can use the Linux ABI.
7. The kernel sleeps 100 ms and verifies that the tick counter advanced.
8. `int 0x80` with an unknown number must return `-ENOSYS`.
9. Prints `[boot] stage 3 alive`.
10. `drivers::usb::init` runs after the banner (UHCI resets/enumeration
    waits use the PIT): it scans PCI for the UHCI controller, enumerates
    HID boot keyboard/mouse devices and arms their interrupt endpoints.
    A machine without UHCI logs that USB is unavailable and continues.
    Polling happens later from the shell idle loop / blocking console
    reads, never from IRQ context.

## Stage 4 — first process and shell

1. `bootstrap::run` creates a `Process` named `bootstrap` with a static 64 KiB
   stack and the `process_main` entry point.
2. `zold_call_on_stack` replaces RSP and calls the entry point.
3. `process_main` runs five integrated self-tests:

   | Test | What it proves |
   | --- | --- |
   | frame round trip | frame allocation, direct-map write/read, release |
   | contiguous run | four-frame contiguous allocation and release |
   | heap | grow to 4096 elements, correct data, full coalescing |
   | paging | heap mapping and direct-map translations |
   | timer | PIT interrupts are actually delivered |

4. Any failure panics with the failing test count; on success the kernel prints
   `[boot] stage 4 alive: bootstrap process + shell ready`.
5. The shell runs a small script (`version`, `mem`, `uptime`,
   `run /bin/kinit`, `run /bin/hello`). `/bin/kinit` enumerates
   `/etc/kinit.d/*.sh` in name order and executes each script with the
   native `/bin/ksh` (`01-motd.sh` prints the banner and `/etc/motd`;
   `02-packages.sh` runs `kpkg list` against the `/kports` repository in
   the initramfs) — proving fork/exec/wait, pipelines and the
   shell-script package manager in ring 3 — and `/bin/hello` proves the
   base compatibility checks. Then the interactive prompt starts.

## Expected serial transcript

```text
Zold-Kernel 0.1.0 — ZoldOS bootstrap
-----------------------------------
[boot] Multiboot2 magic=0x36d76289 info=0x00168878
[cpu] vendor: AuthenticAMD
[cpu] model:  QEMU Virtual CPU version 2.5+
[cpu] features: long_mode=yes sse=yes sse2=yes apic=yes tsc=yes nx=true
[cpu] NX (no-execute) enabled
[boot] stage 1 alive: CPU initialized, serial + VGA online
[boot] loader=GRUB 2.12 mem_lower=639 KiB mem_upper=260992 KiB regions=7
       (or `loader=zold-loader 0.1.0 ... regions=7` via the independent loader)
[mem] usable RAM reported by bootloader: 255 MiB
[mem] frames: total=1048576 free=... used=... (... MiB free)
[mem] heap: 4096 KiB virtual at 0xffffc00000000000, used=0 B
[mem] heap self-check: 128 allocations, sum=8128
[mem] direct map demoted: 2048 huge entries -> 4 KiB pages
[mem] kernel image W^X: text RX, rodata R, data/bss RW+NX, 4 guard pages unmapped
[mem] low identity map removed; direct map active=true
[fs] initramfs ready: 70 regular files
[fs] UFS2 root mounted: 16 MiB from 4096 frames, 70 files, 20 dirs, 1733 free blocks
[boot] stage 2 alive: memory manager + heap + initramfs + writable root
[compat] linux x86_64 syscall ABI ready: LSTAR=..., FMASK=0x700
[irq] GDT/TSS loaded (kernel + user segments, IST1 for #DF)
[irq] IDT loaded: 32 exceptions, 16 IRQs, int 0x80 gate
[irq] PIC remapped to 0x20/0x28; PIT 100 Hz; IRQ0/IRQ1 unmasked
[irq] timer advanced ... ticks (... ms uptime)
[irq] int 0x80 gate returns ENOSYS for unknown syscalls
[boot] stage 3 alive: memory, GDT/TSS, IDT, PIC, PIT
[usb] UHCI on PCI 0:1.2 I/O 0xc040
[usb] HID keyboard at address 1 endpoint 0x81 maxp=8 (full speed)
[usb] HID mouse at address 2 endpoint 0x81 maxp=4 (full speed)
[usb] ready: 2 root port(s), 1 keyboard(s), 1 mouse(s)

[init] preparing first kernel process
[init] process 'bootstrap' stack top=... size=64 KiB
[init] process 'bootstrap' is executing on its own stack
[selftest] running integrated kernel self-tests
  [PASS] frame allocate / direct-map / release round trip
  [PASS] contiguous frame run allocation
  [PASS] heap grow / fill / coalesce (4096 elements)
  [PASS] page-table translation of heap and direct map
  [PASS] PIT interrupt delivery
[selftest] result: 5 passed, 0 failed
[boot] stage 4 alive: bootstrap process + shell ready
zold> version
Zold-Kernel 0.1.0 — bootstrap process, kernel-mode task
zold> mem
heap: total=4096 KiB used=0 B free=4194304 B peak=32800 B allocs=7 frees=7
frames: total=1048576 free=... used=... (... MiB free)
zold> uptime
ticks=... uptime=... ms (100 Hz)
zold> run /bin/hello
[user] hello from ring 3
[user] uname: ZoldOS
[user] arch_prctl FS ok
[user] brk/mmap ok
[user] motd: ZoldOS native userland
[user] all compatibility checks passed
[shell] /bin/hello exited with status 0

Interactive shell ready.  Type 'help' for commands.
zold>
```

## Failure behavior

* Invalid Multiboot2 data → panic before memory initialization.
* Frame allocator or heap failure → panic with the specific `InitError`.
* UFS2 root mount/format/seed failure → panic (the writable root is
  required; there is no silent read-only fallback after this point).
* CPU exception in ring 0 → the IDT handler prints vector, error code, RIP, CS,
  RFLAGS, the main registers and (for page faults) CR2 plus decoded error bits,
  then halts — except a recoverable not-present direct-map page fault, which
  is demand-mapped and resumed, and guard-page hits, which are reported by
  name (`kernel stack guard page hit` / `kernel section guard page hit`)
  before halting. An exception in ring 3 instead terminates the user program
  with a fatal status and returns control to the shell.
* Integrated self-test failure → panic with the number of failures.
* Double fault → IST1 provides a fresh 32 KiB stack so the report can still be
  printed.
