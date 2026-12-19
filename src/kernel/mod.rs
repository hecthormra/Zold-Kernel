//! Architecture-independent kernel entry sequence.
//!
//! `main.rs` only provides the exported `_start64` symbol that the assembly
//! trampoline jumps to.  Everything after that lives here: validation of the
//! Multiboot2 hand-off, the ordered bring-up of CPU, memory, interrupts and the
//! first process.

use crate::boot::{self, MULTIBOOT2_BOOT_MAGIC};
use crate::fs::ufs2;
use crate::{arch, bootstrap, console, cpu, drivers, interrupts, memory, println};

pub const NAME: &str = "Zold-Kernel";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Run the full bootstrap sequence.  Never returns.
pub fn boot(magic: u32, info_ptr: u32) -> ! {
    console::init();

    println!();
    println!("{} {} — ZoldOS bootstrap", NAME, VERSION);
    println!("-----------------------------------");
    println!(
        "[boot] Multiboot2 magic={:#010x} info={:#010x}",
        magic, info_ptr
    );

    if magic != MULTIBOOT2_BOOT_MAGIC {
        panic!("invalid Multiboot2 magic: {:#010x}", magic);
    }

    cpu::init();
    println!("[boot] stage 1 alive: CPU initialized, serial + VGA online");

    // SAFETY: GRUB supplied the info pointer together with the validated magic.
    let boot_data = unsafe { boot::multiboot::load(info_ptr) }
        .unwrap_or_else(|error| panic!("cannot parse Multiboot2 data: {:?}", error));
    println!(
        "[boot] loader={} mem_lower={} KiB mem_upper={} KiB regions={}",
        boot_data.loader(),
        boot_data.mem_lower_kib,
        boot_data.mem_upper_kib,
        boot_data.region_count
    );
    if let Some(&(start, end)) = boot_data.module_ranges().first() {
        let len = end.saturating_sub(start);
        println!(
            "[boot] initramfs module: phys={:#010x}..{:#010x} ({} bytes)",
            start, end, len
        );
    } else {
        println!("[boot] initramfs module: <none>");
    }

    // Record the RSDP physical address from the bootloader's Multiboot2 ACPI
    // tag (tag 14), if provided, so poweroff/reboot can use it directly
    // instead of scanning legacy BIOS areas.
    if let Some(rsdp) = boot_data.rsdp_phys {
        crate::acpi::set_bootloader_rsdp(rsdp);
        println!("[acpi] RSDP from bootloader: {:#010x}", rsdp);
    } else {
        println!("[acpi] no bootloader RSDP; will scan legacy BIOS areas");
    }

    let mut available_bytes = 0u64;
    for region in boot_data.memory_regions() {
        if region.kind == boot::multiboot::MemoryKind::Available {
            available_bytes = available_bytes.saturating_add(region.length);
        }
    }
    println!(
        "[mem] usable RAM reported by bootloader: {} MiB",
        available_bytes / (1024 * 1024)
    );

    let frame_stats = memory::init(&boot_data)
        .unwrap_or_else(|error| panic!("frame allocator init failed: {:?}", error));
    println!(
        "[mem] frames: total={} free={} used={} ({} MiB free)",
        frame_stats.total_frames,
        frame_stats.free_frames,
        frame_stats.used_frames,
        frame_stats.free_bytes() / (1024 * 1024)
    );

    let heap_stats =
        memory::init_heap().unwrap_or_else(|error| panic!("heap init failed: {:?}", error));
    println!(
        "[mem] heap: {} KiB virtual at {:#018x}, used={} B",
        heap_stats.total_bytes / 1024,
        memory::heap::HEAP_BASE,
        heap_stats.used_bytes
    );

    // Exercise the allocator before declaring the stage healthy.
    let mut probe: alloc::vec::Vec<u64> = alloc::vec::Vec::new();
    for value in 0..128u64 {
        probe.push(value);
    }
    let sum: u64 = probe.iter().copied().sum();
    drop(probe);
    if sum != 127 * 128 / 2 {
        panic!("heap self-check failed: sum={}", sum);
    }
    println!("[mem] heap self-check: 128 allocations, sum={}", sum);

    // Replace the trampoline's 2 MiB huge pages with 4 KiB pages, then
    // split the kernel image into W^X sections with guard pages.  Both
    // steps need the frame allocator (done) and the heap (done).
    let nx = cpu::nx_enabled();
    let demoted = arch::x86_64::paging::demote_huge_direct_map()
        .unwrap_or_else(|error| panic!("direct-map demotion failed: {:?}", error));
    println!(
        "[mem] direct map demoted: {} huge entries -> 4 KiB pages",
        demoted
    );
    let wx = memory::protect_kernel_image(nx)
        .unwrap_or_else(|error| panic!("kernel image protection failed: {:?}", error));
    println!(
        "[mem] kernel image W^X: text RX, rodata R, data/bss RW+NX, {} guard pages unmapped",
        wx.guard_pages
    );

    arch::x86_64::paging::remove_identity_map();
    // Save the kernel PML4 so user processes can be cloned from it later.
    arch::x86_64::paging::init_kernel_pml4();
    println!(
        "[mem] low identity map removed; direct map active={}",
        arch::x86_64::paging::direct_map_active()
    );

    // When the bootloader provided a linear framebuffer (zold-loader-efi
    // GOP), render the console there instead of VGA text memory.
    if let Some(framebuffer) = boot_data.framebuffer {
        if console::init_framebuffer(&framebuffer) {
            println!(
                "[video] framebuffer {}x{} pitch={} bpp={} at {:#x}",
                framebuffer.width,
                framebuffer.height,
                framebuffer.pitch,
                framebuffer.bpp,
                framebuffer.addr
            );
        }
    }

    // Prefer the Multiboot2 initramfs module (real boot path).  Fall back
    // to an embedded image only when the kernel was built with
    // `--cfg embedded_initramfs` (debug/tests); production boots must ship
    // the initramfs as a separate module.
    let files = if let Some(&(start, end)) = boot_data.module_ranges().first() {
        if end <= start {
            panic!("initramfs module has invalid range {:#x}..{:#x}", start, end);
        }
        let len = (end - start) as usize;
        // SAFETY: the module range comes from the bootloader, was reserved in
        // the frame allocator, and remains direct-mapped for the kernel lifetime.
        let bytes: &'static [u8] =
            unsafe { core::slice::from_raw_parts(crate::boot::phys_to_virt(start) as *const u8, len) };
        crate::fs::initramfs::init_from_module(bytes)
            .unwrap_or_else(|error| panic!("initramfs module parse failed: {:?}", error))
    } else {
        crate::fs::initramfs::init().unwrap_or_else(|error| {
            panic!(
                "no initramfs module and no embedded image (cfg embedded_initramfs not set): {:?}",
                error
            )
        })
    };
    println!(
        "[fs] initramfs ready: {} regular files ({})",
        files,
        crate::fs::initramfs::source_name()
    );

    match crate::fs::root::mount() {
        Ok(info) => println!(
            "[fs] UFS2 root mounted: {} MiB, {} files, {} dirs, {} free blocks",
            ufs2::DISK_BYTES / (1024 * 1024),
            info.stats.files,
            info.stats.directories,
            info.stats.free_blocks
        ),
        Err(error) => panic!("UFS2 root mount failed: {:?}", error),
    }
    println!("[boot] stage 2 alive: memory manager + heap + initramfs + writable root");

    interrupts::init();

    // Prove that the timer really fires.
    let before = drivers::pit::ticks();
    drivers::pit::sleep_ms(100);
    let after = drivers::pit::ticks();
    if after <= before {
        panic!("timer did not advance: {} -> {}", before, after);
    }
    println!(
        "[irq] timer advanced {} -> {} ticks ({} ms uptime)",
        before,
        after,
        drivers::pit::uptime_ms()
    );



    // Prove that the legacy syscall gate is installed and reports ENOSYS for an
    // unknown number.  The real Linux ABI is exercised from ring 3 later.
    let result: u64;
    // SAFETY: the IDT gate is installed and the handler only writes RAX.
    unsafe {
        core::arch::asm!(
            "int 0x80",
            inlateout("rax") 9999u64 => result,
            options(nostack, preserves_flags)
        );
    }
    if result as i64 != crate::compat::linux::abi::ENOSYS {
        panic!("syscall gate returned {:#x}, expected ENOSYS", result);
    }
    println!("[irq] int 0x80 gate returns ENOSYS for unknown syscalls");

    println!("[boot] stage 3 alive: memory, GDT/TSS, IDT, PIC, PIT");

    // Initialise the PS/2 keyboard (scan code set 1) before any input is
    // consumed, so Enter/Backspace work at the shell prompt.
    drivers::keyboard::init();

    // USB is brought up after the timer and PIC: controller resets and
    // enumeration waits use the PIT.  A machine without UHCI simply logs that
    // USB is unavailable and continues booting.
    drivers::usb::init();

    // AHCI/ATA block drivers are initialised inside root::mount() (idempotent
    // if already probed) when attempting to mount a real disk as root.

    // Hand off to the first kernel process: integrated self-tests and shell.
    bootstrap::run()
}
