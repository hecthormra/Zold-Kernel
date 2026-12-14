//! Local APIC (xAPIC, BSP only).
//!
//! Brings up the BSP Local APIC, calibrates its timer against the PIT (by
//! polling the PIT counter, no IRQ0 dependency) and runs the kernel tick at
//! [`pit::TICK_HZ`] using the LAPIC periodic timer.  The PIC remains in use
//! for the legacy keyboard; IRQ0 is masked once the LAPIC timer is active.

use crate::arch::x86_64::paging::{self, PTE_CACHE_DISABLE, PTE_NO_EXECUTE, PTE_PRESENT, PTE_WRITE_THROUGH, PTE_WRITABLE, PAGE_SIZE};
use crate::arch::x86_64::port::{inb, outb};
use crate::arch::x86_64::rdmsr;
use crate::boot::phys_to_virt;
use crate::drivers::pit;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const IA32_APIC_BASE: u32 = 0x1B;
const APIC_BASE_ENABLE: u64 = 1 << 11;
const APIC_BASE_BSP: u64 = 1 << 8;
const APIC_BASE_ADDR_MASK: u64 = 0xFFFF_F000;

const REG_ID: u32 = 0x20;
const REG_VER: u32 = 0x30;
const REG_TPR: u32 = 0x80;
const REG_EOI: u32 = 0xB0;
const REG_SVR: u32 = 0xF0;
const REG_LVT_TIMER: u32 = 0x320;
const REG_LVT_LINT0: u32 = 0x350;
const REG_LVT_LINT1: u32 = 0x360;
const REG_LVT_ERROR: u32 = 0x370;
const REG_TIMER_ICR: u32 = 0x380;
const REG_TIMER_CCR: u32 = 0x390;
const REG_TIMER_DCR: u32 = 0x3E0;

const SVR_ENABLE: u32 = 1 << 8;
const LVT_MASKED: u32 = 1 << 16;
const LVT_TIMER_PERIODIC: u32 = 1 << 17;
const LVT_DELIVERY_EXTINT: u32 = 0b111 << 8;
const LVT_DELIVERY_NMI: u32 = 0b100 << 8;

const TIMER_DIV_16: u32 = 0x3; // divide by 16
pub const SPURIOUS_VECTOR: u8 = 0xFF;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static BASE_PHYS: AtomicU64 = AtomicU64::new(0);
static BASE_VIRT: AtomicU64 = AtomicU64::new(0);
static CALIB_TICKS_PER_SEC: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug)]
pub struct LapicInfo {
    pub phys: u64,
    pub id: u32,
    pub version: u32,
    pub ticks_per_sec: u64,
}

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn info() -> Option<LapicInfo> {
    if !active() {
        return None;
    }
    Some(LapicInfo {
        phys: BASE_PHYS.load(Ordering::Relaxed),
        id: read(REG_ID) >> 24,
        version: read(REG_VER) & 0xFF,
        ticks_per_sec: CALIB_TICKS_PER_SEC.load(Ordering::Relaxed),
    })
}

fn read(reg: u32) -> u32 {
    let addr = (BASE_VIRT.load(Ordering::Relaxed) + reg as u64) as *const u32;
    // SAFETY: the LAPIC MMIO page is mapped uncacheable and `addr` is a valid
    // LAPIC register offset.
    unsafe { read_volatile(addr) }
}

fn write(reg: u32, value: u32) {
    let addr = (BASE_VIRT.load(Ordering::Relaxed) + reg as u64) as *mut u32;
    // SAFETY: same as `read`.
    unsafe { write_volatile(addr, value) }
}

pub fn eoi() {
    if active() {
        write(REG_EOI, 0);
    }
}

/// Initialize the BSP LAPIC and start its periodic timer at `pit::TICK_HZ`.
/// Returns info on success, or `None` when no xAPIC is available/enabled.
pub fn init(timer_vector: u8) -> Option<LapicInfo> {
    // SAFETY: reading IA32_APIC_BASE is side-effect free on CPUs that support it.
    let base_msr = unsafe { rdmsr(IA32_APIC_BASE) };
    if base_msr & APIC_BASE_ENABLE == 0 {
        return None;
    }
    let phys = base_msr & APIC_BASE_ADDR_MASK;
    if phys == 0 {
        return None;
    }

    let page = phys & !(PAGE_SIZE - 1);
    let virt = phys_to_virt(page);
    let mut flags = PTE_PRESENT | PTE_WRITABLE | PTE_CACHE_DISABLE | PTE_WRITE_THROUGH;
    if crate::cpu::nx_enabled() {
        flags |= PTE_NO_EXECUTE;
    }
    // Map the LAPIC MMIO page as uncacheable. If the direct-map 4 KiB leaf
    // exists we retarget/protect it; otherwise map it fresh.
    match paging::protect_page(virt, flags) {
        Ok(()) => {}
        Err(paging::PageTableError::NotMapped) => {
            paging::map_page(virt, page, flags).ok()?;
        }
        Err(paging::PageTableError::AlreadyHuge) => {
            // Direct map was expected to be 4 KiB-demoted already; bail out
            // rather than guess.
            return None;
        }
        Err(_) => return None,
    }

    BASE_PHYS.store(phys, Ordering::Relaxed);
    BASE_VIRT.store(phys_to_virt(phys), Ordering::Relaxed);

    // Enable LAPIC and set spurious vector.
    write(REG_TPR, 0);
    write(REG_SVR, SVR_ENABLE | SPURIOUS_VECTOR as u32);

    // LINT0: accept legacy PIC external interrupts as ExtINT (unmasked).
    // LINT1: NMI.
    write(REG_LVT_LINT0, LVT_DELIVERY_EXTINT);
    write(REG_LVT_LINT1, LVT_DELIVERY_NMI);
    write(REG_LVT_ERROR, 0);

    // Mask timer while calibrating.
    write(REG_LVT_TIMER, LVT_MASKED | timer_vector as u32);
    write(REG_TIMER_DCR, TIMER_DIV_16);

    let ticks_per_sec = calibrate_with_pit()?;
    let initial = (ticks_per_sec / pit::TICK_HZ).max(1) as u32;

    // Program periodic timer.
    write(REG_LVT_TIMER, LVT_TIMER_PERIODIC | timer_vector as u32);
    write(REG_TIMER_ICR, initial);

    CALIB_TICKS_PER_SEC.store(ticks_per_sec, Ordering::Relaxed);
    ACTIVE.store(true, Ordering::Release);
    Some(LapicInfo {
        phys,
        id: read(REG_ID) >> 24,
        version: read(REG_VER) & 0xFF,
        ticks_per_sec,
    })
}

/// Calibrate LAPIC timer ticks/second by polling PIT channel 2 for ~50ms.
///
/// Channel 0 is running in mode 3 (square wave) for the legacy tick source and
/// its counter decrements by 2 per input clock, which would halve the measured
/// LAPIC frequency.  Channel 2 in mode 0 (interrupt-on-terminal-count) counts
/// down by 1 per input clock and raises OUT (port 0x61 bit 5) on terminal
/// count, so it gives an exact, IRQ-free window.  No IRQ0/sti dependency.
fn calibrate_with_pit() -> Option<u64> {
    const PIT_HZ: u32 = 1_193_182;
    const WINDOW_MS: u32 = 50;
    let reload: u16 = (PIT_HZ / (1000 / WINDOW_MS)) as u16; // 59659 ticks = 50ms

    // SAFETY: port I/O to PIT (0x42/0x43) and speaker gate (0x61) is valid on
    // x86 PC hardware; we save/restore port 0x61 and do not touch channel 0.
    unsafe {
        let gate = inb(0x61);
        // Gate low first so the mode-0 count loads cleanly, speaker disconnected.
        outb(0x61, gate & !0x03);
        // Channel 2, access lobyte/hibyte, mode 0, binary.
        outb(0x43, 0xB0);
        outb(0x42, (reload & 0xFF) as u8);
        outb(0x42, (reload >> 8) as u8);
        // Rising gate edge starts the count.
        outb(0x61, (gate & !0x02) | 0x01);

        // Start LAPIC countdown from max.
        write(REG_TIMER_ICR, 0xFFFF_FFFF);

        // Wait for PIT channel 2 OUT (port 0x61 bit 5) to assert.
        while inb(0x61) & 0x20 == 0 {
            core::hint::spin_loop();
        }

        let lapic_end = read(REG_TIMER_CCR);
        outb(0x61, gate);

        let lapic_elapsed = 0xFFFF_FFFFu32.saturating_sub(lapic_end) as u64;
        if lapic_elapsed == 0 {
            return None;
        }
        Some(lapic_elapsed.saturating_mul(1000) / WINDOW_MS as u64)
    }
}
