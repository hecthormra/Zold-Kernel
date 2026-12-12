//! 16550-compatible UART driver for COM1.
//!
//! Serial is initialized before almost everything else and is the primary
//! diagnostic channel when QEMU runs with `-display none`.

use crate::arch::x86_64::port::{inb, outb};
use core::sync::atomic::{AtomicBool, Ordering};

const COM1: u16 = 0x3F8;

const DATA: u16 = 0;
const IER: u16 = 1;
const FCR: u16 = 2;
const LCR: u16 = 3;
const MCR: u16 = 4;
const LSR: u16 = 5;
const DLL: u16 = 0;
const DLM: u16 = 1;

const LSR_DATA_READY: u8 = 0x01;
const LSR_THR_EMPTY: u8 = 0x20;

static INITIALIZED: AtomicBool = AtomicBool::new(false);

/// Initialize COM1 at 115200 8N1, FIFO enabled, no interrupts.
pub fn init() {
    unsafe {
        outb(COM1 + IER, 0x00); // no UART interrupts
        outb(COM1 + LCR, 0x80); // DLAB
        outb(COM1 + DLL, 0x01); // divisor 1 -> 115200 baud
        outb(COM1 + DLM, 0x00);
        outb(COM1 + LCR, 0x03); // 8 data bits, no parity, one stop bit
        outb(COM1 + FCR, 0xC7); // enable and clear FIFOs, 14-byte threshold
        outb(COM1 + MCR, 0x0B); // DTR, RTS, OUT2
    }
    INITIALIZED.store(true, Ordering::Release);
}

#[inline]
fn ready() -> bool {
    INITIALIZED.load(Ordering::Acquire)
}

/// Write one byte, waiting for the transmit holding register.
pub fn write_byte(byte: u8) {
    if !ready() {
        return;
    }
    unsafe {
        let mut spins = 0u32;
        while inb(COM1 + LSR) & LSR_THR_EMPTY == 0 {
            spins += 1;
            if spins > 1_000_000 {
                return; // absent or wedged UART: never hang the kernel
            }
            core::hint::spin_loop();
        }
        outb(COM1 + DATA, byte);
    }
}

pub fn write_str(s: &str) {
    for &byte in s.as_bytes() {
        if byte == b'\n' {
            write_byte(b'\r');
        }
        write_byte(byte);
    }
}

/// Non-blocking receive.  Returns `None` when the FIFO is empty.
pub fn try_read_byte() -> Option<u8> {
    if !ready() {
        return None;
    }
    unsafe {
        if inb(COM1 + LSR) & LSR_DATA_READY != 0 {
            Some(inb(COM1 + DATA))
        } else {
            None
        }
    }
}

/// True when a byte waits in the receiver, without consuming it (for `poll`).
pub fn data_ready() -> bool {
    ready() && unsafe { inb(COM1 + LSR) & LSR_DATA_READY != 0 }
}
