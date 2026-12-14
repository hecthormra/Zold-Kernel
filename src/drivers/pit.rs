//! Programmable Interval Timer (PIT channel 0).
//!
//! The PIT provides a monotonic 100 Hz tick used by `sleep_ms` and by the
//! bootstrap process to prove that interrupts are live.

use crate::arch::x86_64::port::outb;
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

const PIT_INPUT_HZ: u32 = 1_193_182;
pub const TICK_HZ: u64 = 100;

const CHANNEL0: u16 = 0x40;
const COMMAND: u16 = 0x43;

static TICKS: AtomicU64 = AtomicU64::new(0);

pub fn init() {
    let divisor = (PIT_INPUT_HZ as u64 / TICK_HZ).clamp(1, 0xFFFF) as u16;
    unsafe {
        outb(COMMAND, 0x36); // channel 0, lobyte/hibyte, mode 3, binary
        outb(CHANNEL0, divisor as u8);
        outb(CHANNEL0, (divisor >> 8) as u8);
    }
}

/// Called by the active timer interrupt source (LAPIC timer or PIT IRQ0).
pub fn on_tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
}

pub fn on_irq() {
    on_tick();
}

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

pub fn uptime_ms() -> u64 {
    ticks().saturating_mul(1000) / TICK_HZ
}

/// Sleep for approximately `milliseconds`.  Must be called with interrupts
/// enabled; `hlt` wakes on the next timer interrupt.
pub fn sleep_ms(milliseconds: u64) {
    let ticks_needed = (milliseconds.saturating_mul(TICK_HZ) + 999) / 1000;
    let target = ticks().saturating_add(ticks_needed.max(1));
    while ticks() < target {
        // SAFETY: hlt is safe while interrupts are enabled and has no memory
        // side effects.
        unsafe { asm!("hlt", options(nomem, nostack, preserves_flags)) };
    }
}
