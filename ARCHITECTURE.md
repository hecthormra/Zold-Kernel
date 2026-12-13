# Zold-Kernel Architecture

This document describes the implemented bootstrap kernel (version 0.1.0).

## 1. Execution model

* Single CPU. The bootstrap runs in ring 0; user programs run in ring 3 via
  the isolated compatibility layer.
* Flat 64-bit segmentation via the kernel GDT.
* The first "process" is a cooperative kernel-mode task with its own 64 KiB
  stack. There is no scheduler yet; `Process::start` switches RSP and jumps to
  the entry point.
* Interrupts are enabled after the GDT, IDT, PIC and PIT are programmed.

The model is deliberately small. The syscall gate (`int 0x80`), the `syscall`
instruction entry (STAR/LSTAR/SFMASK) and the user segments exist so that
ring-3 programs run without restructuring the bootstrap core.

## 2. Virtual address space

```
0x0000_0000_0000_0000  low identity map   (removed after initialization)
0xFFFF_8000_0000_0000  higher-half direct map (first 4 GiB, PML4 slot 256)
0xFFFF_8000_0020_0000  kernel image (physical 0x0020_0000)
0xFFFF_C000_0000_0000  bootstrap heap window (2 MiB, PML4 slot 0x180)
```

* `KERNEL_VMA = 0xFFFF_8000_0000_0000`.
* The kernel is linked at `KERNEL_VMA + 0x200000` and loaded at physical 2 MiB.
* The boot trampoline lives at physical 1 MiB.
* `phys_to_virt(phys) = phys + KERNEL_VMA` for addresses below 4 GiB.

The trampoline builds seven pages of tables:

| Table | Contents |
| --- | --- |
| PML4 | entry 0 = low identity, entry 256 = direct map |
| PDPT low | four 1 GiB entries pointing at the page directories |
| PDPT high | the same four entries (shared page directories) |
| 4 × PD | 2048 × 2 MiB huge pages covering 0–4 GiB |

After the memory manager has copied the Multiboot2 data, `paging::remove_identity_map`
clears PML4[0] and flushes the TLB. Every later access uses the higher-half direct
map, including the VGA framebuffer (`0xFFFF_8000_000B_8000`).

New 4 KiB mappings are created with `paging::map_page`, which allocates missing
page tables from the frame allocator and accesses them through the direct map.
`translate` understands 1 GiB and 2 MiB huge pages, so it correctly reports the
identity mapping installed by the trampoline.

Once the heap exists (stage 2), `paging::demote_huge_direct_map` replaces
every 2 MiB huge entry of the direct map with a 4 KiB page table (2048 tables,
8 MiB of frames) preserving the old permissions, and
`memory::protect_kernel_image` then applies the W^X split section by section:
boot code and `.text` are read-only/executable, `.rodata` is read-only,
`.data`/`.bss` are read/write with NX, and one unmapped guard page sits
between sections and after `.bss`.  The demotion deliberately keeps the old
permissions — it runs before the IDT exists, so marking the executing text
NX there would triple-fault — NX arrives only with the per-section pass.
Pages unmapped later can be re-created on demand by the page-fault handler
(see §6), which is what makes the direct map a demand-mapped 4 KiB window
rather than a fixed huge-page one.

## 3. Physical memory

### 3.1 Frame allocator

`memory/frame.rs` implements a bitmap allocator over the first 4 GiB:

* frame size: 4096 bytes
* maximum frames: `4 GiB / 4 KiB = 1_048_576`
* bitmap size: 128 KiB (16 384 `u64` words)
* one bit per frame, set = used

Initialization starts with every frame reserved. Available regions from the
Multiboot2 memory map are released, then the kernel image, the first 2 MiB, the
Multiboot2 information and loaded modules are reserved. `finalize` recomputes
the free count and seeds the allocation hint.

`allocate` is a cyclic first-fit scan from the hint. `allocate_contiguous`
finds a run of free frames. Both are host-tested, including partial-frame
handling, overlap reservation and contiguous runs.

### 3.2 Heap

`memory/heap.rs` is a first-fit free-list allocator with immediate coalescing:

* virtual window: `0xFFFF_C000_0000_0000`, 2 MiB
* every allocation carries a 32-byte header (magic, block start, used size)
* freed blocks are inserted in address order and merged with neighbours
* double frees are detected via the header magic
* the global allocator is registered only for the real kernel; host unit tests
  use the system allocator

`memory::init_heap` allocates one frame per heap page, zeroes it through the
direct map, maps it with `PTE_WRITABLE` (plus `PTE_NO_EXECUTE` when NX is
available), and only then initializes the allocator. A failure during mapping or
initialization unwinds every page and frame.

## 4. CPU setup

`cpu::init`:

* reads CPUID leaves 1 and `0x8000_0001` for feature reporting;
* enables CR0.WP (supervisor write protection) and CR0.MP, clears CR0.EM;
* enables CR4.OSFXSR and CR4.OSXMMEXCPT so `fxsave64`/`fxrstor64` and SSE work;
* enables EFER.NXE when the CPU supports it.

The trampoline also enables these features before entering long mode, so the
first Rust instructions may already use SSE.

## 5. GDT and TSS

`arch/x86_64/gdt.rs` installs seven descriptors:

| Selector | Descriptor |
| --- | --- |
| `0x00` | null |
| `0x08` | 64-bit kernel code, DPL0 |
| `0x10` | kernel data, DPL0 |
| `0x18` | 64-bit user code, DPL3 |
| `0x20` | user data, DPL3 |
| `0x28` | 64-bit TSS |

The TSS provides RSP0 (future user → kernel transitions) and IST1, a dedicated
32 KiB double-fault stack. The IDT maps vector 8 to IST1.

## 6. Interrupts

* IDT: 256 gates. Vectors 0–31 are exceptions, 32–47 are the remapped IRQs.
  Vector `0x80` is a DPL3 syscall gate reserved for the future ABI.
* Stubs (`interrupts/stubs.S`): every stub pushes a normalized vector and error
  code, saves all general-purpose registers, saves/restores SSE state with
  `fxsave64`/`fxrstor64`, and calls `interrupt_dispatch`.
* Exceptions print the vector, error code, RIP, CS, RFLAGS and the main
  registers. Page faults additionally decode CR2 and the error bits. A ring-0
  not-present fault on the direct map is recoverable: the handler
  demand-maps the 4 KiB page (`paging::try_demand_map_direct`, lock-free,
  counted in `recovered_faults`) and returns so the faulting instruction
  retries. Hits on a registered guard page — below a kernel stack or between
  kernel sections — are reported by name (`kernel stack guard page hit` /
  `kernel section guard page hit`) and halt, as do protection faults that
  mapping cannot fix.
* PIC: both 8259s are remapped to `0x20`/`0x28`; only IRQ0 (PIT) and IRQ1
  (keyboard) are unmasked. EOI is sent to the slave when required.
* PIT: channel 0 in mode 3, 100 Hz. `sleep_ms` waits on the monotonic tick
  counter with `hlt`.

The `int 0x80` handler currently returns `u64::MAX` (ENOSYS), which the boot
path verifies before starting the process.

## 7. Drivers

* **Serial** (`drivers/serial.rs`): 16550-compatible COM1, 115200 8N1, polled
  transmit and receive. Used for all diagnostics and for shell input.
* **VGA** (`drivers/vga.rs`): 80×25 text mode at physical `0xB8000`, accessed
  through the direct map. Handles newline, carriage return, tab, backspace and
  scrolling.
* **Framebuffer** (`drivers/fb.rs`): linear-framebuffer console from the
  Multiboot2 framebuffer tag (32 bpp direct-colour, < 4 GiB): 8×16 font
  rasterizer plus a software mouse-cursor overlay.  When present (the
  UEFI/GOP path) it replaces VGA text mode as the graphical console.
* **Keyboard** (`drivers/keyboard.rs`): scan-code set 1, IRQ1, shift/control/alt/
  caps-lock state, 256-byte ring buffer, extended keys ignored.
* **USB** (`drivers/usb.rs`): polled UHCI host controller found via PCI scan;
  HID boot keyboard/mouse enumeration and report decoding.  HID keys feed the
  same keyboard ring; mouse motion drives the framebuffer cursor.  Polling
  runs from the shell idle loop (and blocking console reads), never in IRQ
  context, because the spin lock does not disable interrupts.
* **PIT** (`drivers/pit.rs`): 100 Hz timer, tick counter and `sleep_ms`.
* **Console** (`console/mod.rs`): a spin lock and a `core::fmt::Write` adapter
  that fans output out to serial, VGA and (when present) the framebuffer.

## 8. Bootstrap process and shell

`bootstrap/mod.rs` owns a static 64 KiB stack and constructs a `Process`
named `bootstrap`. `Process::start` calls the assembly helper
`zold_call_on_stack(stack_top, entry)`, which replaces RSP and calls the entry
point. The entry point runs five integrated self-tests:

1. frame allocate → direct-map write/read → release;
2. contiguous four-frame allocation;
3. heap grow/fill/coalesce;
4. page-table translation of the heap and direct map, the W^X flags of the
   kernel sections, an unmapped section guard page, and a deliberate
   direct-map page fault that the handler must recover by demand-mapping;
5. PIT interrupt delivery.

Any failure panics. On success the process prints `stage 4 alive` and starts
`bootstrap/shell.rs`.

The shell reads COM1 first and then the keyboard. It provides `help`, `version`,
`mem`, `frames`, `heap`, `uptime`, `test`, `clear`, `echo`, `ls`, `cat`, `mkdir`,
`write`, `append`, `rm`, `ufsinfo`, `ufstest`, `usbinfo`, `run`,
`ksh`, `kinit`, `kpkg` and `halt`.  While idle at the prompt it also polls the
USB HID endpoints.  At boot it prints `ufsinfo` and runs the UFS2 self-test,
then `run /bin/kinit` (which
executes `/etc/kinit.d/*.sh` through the native `/bin/ksh`, including an
`kpkg list` against the in-initramfs `/kports` repository) before
`run /bin/hello`.

## 9. Safety policy

* `#![deny(unsafe_op_in_unsafe_fn)]` is enabled crate-wide.
* Every `unsafe` operation has a `SAFETY:` comment explaining the invariant.
* Hardware access is confined to `arch/`, `drivers/` and `interrupts/`.
* Memory algorithms (`frame.rs`, `heap.rs`) are written without hardware access
  so they can be compiled and tested on the host.
* No allocation happens before `memory::init_heap`.

## 10. Testing

* **Host unit tests:** `./scripts/test.sh` — 43 tests covering Multiboot2
  parsing, the frame allocator, the heap (including OOM accounting), the
  paging guard-page registry and index arithmetic, the spin lock, the USTAR
  parser, the ELF parser and the UFS2 formatter/allocator.
* **Boot smoke test:** `./scripts/smoke.sh` — boots the ISO in QEMU and requires
  a `[boot] stage N alive` banner, the compatibility banner and a successful
  ring-3 run.
* **Shell smoke test:** `./scripts/shell-smoke.sh` — boots the ISO, drives the
  serial shell (`test`, `echo`, `ls`, `cat`, `run /bin/hello`), enters the
  native `ksh` (echo, a pipeline, `kpkg list`) and requires `[shell] halting`
  plus the ring-3 markers.
* **Package-manager test:** `./scripts/kpkg-test.sh` — host-runs the pure
  shell-script `kpkg` against a fixture package (list/info/build/install/
  query/remove).
* **Loader smoke test:** `./scripts/loader-smoke.sh` — boots the independent
  `zold-loader` disk image (no GRUB) and requires the kernel banner to name
  `loader=zold-loader` and reach ring 3.
* **EFI smoke test:** `./scripts/efi-smoke.sh` — boots the hybrid ISO under
  OVMF/EDK2 and requires the banner to name `zold-loader-efi`, the GOP
  framebuffer to come up and ring 3 to run.
* **USB smoke test:** `./scripts/usb-smoke.sh` — boots under OVMF with a USB
  keyboard/mouse on root ports 1/2, injects QMP input events and requires the
  UHCI/HID counters (decoded keys, reports, mouse moves) to advance.

All of these are real executions; no result is fabricated.  `make check`
runs the whole set.

## 11. Linux ABI compatibility layer (separate from the kernel)

`src/compat/linux/` is an optional layer between `kernel/` and `bootstrap/`.
It reimplements the *public* x86_64 Linux syscall ABI (numbers, `errno`,
UAPI layouts, auxv) in original Rust — no Linux kernel source is copied and
the Zold core does not depend on it. Highlights:

* `syscall` entry at `LSTAR` with `STAR`/`SFMASK` and `EFER.SCE` serves the
  Linux ABI; `int 0x80` serves the Zold-native syscall table owned by the
  core (unknown numbers return `-ENOSYS`). Returns use `iretq`.
* `copy_from_user`/`copy_to_user` validate `PTE_USER` at every level.
* An ELF64 loader maps static executables, builds argc/argv/envp/auxv, and
  enters ring 3 with `iretq`; the synchronous loader loop resumes the
  suspended parent after a child exits.
* Process model: shared descriptor/pipe tables, per-process fd tables,
  cwd + jail-root path resolution (`chroot` semantics), `fork` (copy
  pages, suspend parent), synchronous ELF validation in `execve`
  (`ENOENT`/`ENOEXEC` to the caller), `wait4` status collection, pipes
  and `poll`. User stacks are 256 KiB.
* Implemented syscalls include `read`/`write`/`readv`/`writev`, `openat`
  (with `O_CREAT`/`O_EXCL`/`O_TRUNC`/`O_APPEND`/`O_DIRECTORY`), `close`,
  `dup`/`dup2`/`dup3`, `pipe2`, `poll`, `fork`, `execve`, `wait4`,
  `fstat`/`stat`, `lseek`, `brk`, `mmap`/`munmap`, `arch_prctl(FS/GS)`,
  `uname`, `clock_gettime`/`nanosleep`, `getdents64`, `getcwd`/`chdir`/
  `fchdir`/`chroot`, `mkdirat`/`unlinkat`, `exit`/`exit_group` and the
  identity/time queries.  File operations route through the writable UFS2
  root (`src/fs/root.rs`); UFS errors map to `errno` (`map_ufs_error`) and
  writes past the in-RAM disk report `ENOSPC`.
* Credentials: every process carries real/effective/saved uid/gid plus
  supplementary groups (inherited across `fork`/`execve`), with the
  `getuid`/`geteuid`/`getgid`/`getegid`, `setuid`/`setgid`, `setre*`,
  `setres*`, `getgroups`/`setgroups` and `chown`/`lchown`/`fchown` calls.
  UFS2 inodes store their owner, new files/directories take the creator's
  effective ids, and open/create/mkdir/unlink/chmod/chown/chdir/exec check
  permissions against the mode (owner/group/other classes, root bypass
  except execute-needs-an-x-bit, sticky-directory removal, owner-only
  chmod).  The native `login` uses this to drop to the `/etc/passwd`
  account's ids before execing its shell.
* Native ring-3 programs live in `user/` (`zoldrt` runtime: hello,
  coreutils subset including `mkdir`/`rm`/`touch`, the `ksh` shell and the
  `kinit` init stub). `ksh` re-enters `execve` for shell scripts via
  `/bin/ksh` on `ENOEXEC`.
* Unported packages are prepared out of tree in `kports/` (`kpkg` —
  implemented entirely as a shell script — plus `kpkg-deps`, `kinit-rc`,
  `kcc`, `klibc`, `klibc-extensions`, `jails`, `kash`, `kzsh`,
  `zoldos-coreutils`, `zoldos-binutils`, `rust-minimal`, `rust-runtime`,
  `zold-runtime-dir`, and the full requested set recorded in
  `kports/PACKAGES.md`: `zold-kernel`, the two loaders, `kinit`,
  `zold-core-ultils`, `zold-system-lib`, the `zold-ultils-*`/`zold-system-*`
  tool slots, `grep`/`tar`/`sed`/`xz`/`vim` and the toolchain scaffolds).
  Real recipes stage proven payloads; scaffolds fail loudly.
  and are not part of the default kernel build.
