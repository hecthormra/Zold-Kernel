//! Runtime self-tests executed by the first bootstrap process.
//!
//! These are not unit tests: they run on real hardware (or QEMU) against the
//! live allocator, page tables and timer.  Host unit tests cover the pure
//! algorithms; this module proves that the integrated kernel still behaves.

use crate::arch::x86_64::paging::{self, PAGE_SIZE, PTE_NO_EXECUTE, PTE_PRESENT, PTE_WRITABLE};
use crate::boot::phys_to_virt;
use crate::drivers::pit;
use crate::memory;
use crate::println;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub passed: usize,
    pub failed: usize,
}

impl Report {
    fn pass(&mut self, name: &str) {
        self.passed += 1;
        println!("  [PASS] {}", name);
    }

    fn fail(&mut self, name: &str, detail: core::fmt::Arguments<'_>) {
        self.failed += 1;
        println!("  [FAIL] {}: {}", name, detail);
    }
}

/// Run every self-test and print a human-readable report.
pub fn run() -> Report {
    let mut report = Report::default();
    println!("[selftest] running integrated kernel self-tests");

    if check_frames(&mut report) {
        let _ = check_contiguous(&mut report);
    }
    let _ = check_heap(&mut report);
    let _ = check_paging(&mut report);
    let _ = check_timer(&mut report);

    println!(
        "[selftest] result: {} passed, {} failed",
        report.passed, report.failed
    );
    report
}

fn check_frames(report: &mut Report) -> bool {
    let Some(before) = memory::stats() else {
        report.fail("frames", format_args!("allocator not initialized"));
        return false;
    };

    let Some(frame) = memory::allocate_frame() else {
        report.fail("frames", format_args!("out of frames"));
        return false;
    };

    let address = frame.start_address();
    if address % PAGE_SIZE != 0 || !memory::is_managed(address) {
        report.fail(
            "frames",
            format_args!("invalid frame address {:#x}", address),
        );
        return false;
    }

    // Write and verify a pattern through the higher-half direct map.
    let virt = phys_to_virt(address) as *mut u64;
    // SAFETY: the frame was just allocated and is direct-mapped.
    unsafe { core::ptr::write_volatile(virt, 0x5A4F_4C44_5A4F_4C44) };
    // SAFETY: same as above.
    let observed = unsafe { core::ptr::read_volatile(virt) };
    if observed != 0x5A4F_4C44_5A4F_4C44 {
        report.fail(
            "frames",
            format_args!("direct-map readback mismatch: {:#x}", observed),
        );
        return false;
    }

    if !memory::deallocate_frame(frame) {
        report.fail("frames", format_args!("could not release frame"));
        return false;
    }

    let after = memory::stats().unwrap_or_default();
    if after.free_frames != before.free_frames {
        report.fail(
            "frames",
            format_args!(
                "free count changed: {} -> {}",
                before.free_frames, after.free_frames
            ),
        );
        return false;
    }

    report.pass("frame allocate / direct-map / release round trip");
    true
}

fn check_contiguous(report: &mut Report) -> bool {
    let count = 4usize;
    let Some(start) = memory::allocate_frames(count) else {
        report.fail("frames", format_args!("contiguous allocation failed"));
        return false;
    };

    let mut ok = true;
    for index in 0..count {
        let address = start.start_address() + index as u64 * PAGE_SIZE;
        let virt = phys_to_virt(address) as *mut u64;
        let value = 0x1234_0000_0000_0000u64 | index as u64;
        // SAFETY: all frames in the run were just allocated.
        unsafe {
            core::ptr::write_volatile(virt, value);
            if core::ptr::read_volatile(virt) != value {
                ok = false;
            }
        }
    }

    let released = memory::deallocate_frames(start, count);
    if !ok || released != count {
        report.fail(
            "frames",
            format_args!(
                "contiguous run invalid (released {}/{})",
                released, count
            ),
        );
        return false;
    }

    report.pass("contiguous frame run allocation");
    true
}

fn check_heap(report: &mut Report) -> bool {
    let before = memory::heap::stats();

    let mut values: alloc::vec::Vec<u64> = alloc::vec::Vec::with_capacity(4096);
    for index in 0..4096u64 {
        values.push(index);
    }
    let sum: u64 = values.iter().copied().sum();
    drop(values);

    let expected = 4096u64 * 4095 / 2;
    if sum != expected {
        report.fail(
            "heap",
            format_args!("sum mismatch: {} != {}", sum, expected),
        );
        return false;
    }

    let after = memory::heap::stats();
    if after.free_bytes != before.free_bytes {
        report.fail(
            "heap",
            format_args!(
                "heap did not fully coalesce: {} != {}",
                after.free_bytes, before.free_bytes
            ),
        );
        return false;
    }

    report.pass("heap grow / fill / coalesce (4096 elements)");
    true
}

fn check_paging(report: &mut Report) -> bool {
    let heap_base = memory::heap::HEAP_BASE;
    let Some(phys) = paging::translate(heap_base) else {
        report.fail("paging", format_args!("heap base is not mapped"));
        return false;
    };
    if phys % PAGE_SIZE != 0 || !memory::is_managed(phys) {
        report.fail(
            "paging",
            format_args!("heap base maps to invalid frame {:#x}", phys),
        );
        return false;
    }

    // The bootstrap page tables identity-map the first 4 GiB at KERNEL_VMA.
    if paging::translate(crate::boot::KERNEL_VMA + PAGE_SIZE) != Some(PAGE_SIZE) {
        report.fail(
            "paging",
            format_args!("direct map translation of 0x1000 is wrong"),
        );
        return false;
    }
    if paging::translate(crate::boot::KERNEL_VMA + 0x4000_0000) != Some(0x4000_0000) {
        report.fail(
            "paging",
            format_args!("direct map does not cover the 1 GiB mark"),
        );
        return false;
    }
    if paging::translate(crate::boot::KERNEL_VMA + 0x1_0000_0000).is_some() {
        report.fail(
            "paging",
            format_args!("direct map unexpectedly extends past 4 GiB"),
        );
        return false;
    }

    // W^X split of the kernel image: text RX, rodata R, data RW+NX.
    let nx = crate::cpu::nx_enabled();
    let text_page = check_paging as *const () as u64 & !(PAGE_SIZE - 1);
    let rodata: &[u8] = b"zold-wx-rodata";
    let rodata_page = rodata.as_ptr() as u64 & !(PAGE_SIZE - 1);
    if !wx_flags_ok(text_page, true, false, nx)
        || !wx_flags_ok(rodata_page, false, false, nx)
        || !wx_flags_ok(data_probe_page(), false, true, nx)
    {
        report.fail(
            "paging",
            format_args!("kernel image is not split W^X (text/rodata/data flags wrong)"),
        );
        return false;
    }

    // The guard page right before .rodata must be unmapped.
    extern "C" {
        static __kernel_rodata_start: u8;
    }
    let guard = (core::ptr::addr_of!(__kernel_rodata_start) as u64) - PAGE_SIZE;
    if paging::translate(guard).is_some() {
        report.fail("paging", format_args!("section guard page is mapped"));
        return false;
    }

    // Fault recovery: unmap a direct-map page, then read it.  The #PF
    // handler demand-maps it and the read completes instead of halting.
    let Some(frame) = memory::allocate_frame() else {
        report.fail("paging", format_args!("out of frames for fault test"));
        return false;
    };
    let virt = phys_to_virt(frame.start_address());
    // SAFETY: the frame was just allocated and is direct-mapped.
    unsafe { core::ptr::write_volatile(virt as *mut u64, 0xDEAD_BEEF) };
    if paging::unmap_page(virt).is_err() {
        let _ = memory::deallocate_frame(frame);
        report.fail("paging", format_args!("could not unmap direct page"));
        return false;
    }
    let before = paging::recovered_faults();
    // SAFETY: if the handler fails to recover, the kernel halts here and
    // the boot smoke test fails rather than trusting a broken kernel.
    let observed = unsafe { core::ptr::read_volatile(virt as *const u64) };
    let recovered = paging::recovered_faults();
    let released = memory::deallocate_frame(frame);
    if observed != 0xDEAD_BEEF || recovered != before + 1 || !released {
        report.fail(
            "paging",
            format_args!(
                "page-fault recovery failed: value={:#x} recovered {} -> {}",
                observed, before, recovered
            ),
        );
        return false;
    }

    report.pass("page-table translation, W^X split and fault recovery");
    true
}

static mut DATA_PROBE: u64 = 0;

fn data_probe_page() -> u64 {
    (core::ptr::addr_of!(DATA_PROBE) as u64) & !(PAGE_SIZE - 1)
}

fn wx_flags_ok(page: u64, executable: bool, writable: bool, nx: bool) -> bool {
    let Some(flags) = paging::page_flags(page) else {
        return false;
    };
    if flags & PTE_PRESENT == 0 {
        return false;
    }
    if (flags & PTE_WRITABLE != 0) != writable {
        return false;
    }
    // NX is only enforced when the CPU reported it; when NX is off the
    // bit is simply not set by the protection pass.
    if nx && (flags & PTE_NO_EXECUTE != 0) == executable {
        return false;
    }
    true
}

fn check_timer(report: &mut Report) -> bool {
    let before = pit::ticks();
    pit::sleep_ms(30);
    let after = pit::ticks();
    if after <= before {
        report.fail(
            "timer",
            format_args!("tick counter did not advance: {} -> {}", before, after),
        );
        return false;
    }
    report.pass("PIT interrupt delivery");
    true
}
