//! Runtime self-tests executed by the first bootstrap process.
//!
//! These are not unit tests: they run on real hardware (or QEMU) against the
//! live allocator, page tables and timer.  Host unit tests cover the pure
//! algorithms; this module proves that the integrated kernel still behaves.

use crate::arch::x86_64::paging::{self, PAGE_SIZE};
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

    report.pass("page-table translation of heap and direct map");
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
