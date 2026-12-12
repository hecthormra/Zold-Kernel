//! x86 port I/O.
//!
//! Every function in this module performs an architectural side effect and is
//! therefore `unsafe`: the caller must know that the port belongs to the
//! device it is talking to.

use core::arch::asm;

#[inline]
pub unsafe fn outb(port: u16, value: u8) {
    // SAFETY: port I/O is the entire purpose of this unsafe function.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
    }
}

#[inline]
pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: port I/O is the entire purpose of this unsafe function.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags));
    }
    value
}

#[inline]
pub unsafe fn outw(port: u16, value: u16) {
    // SAFETY: port I/O is the entire purpose of this unsafe function.
    unsafe {
        asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack, preserves_flags));
    }
}

#[inline]
pub unsafe fn inw(port: u16) -> u16 {
    let value: u16;
    // SAFETY: port I/O is the entire purpose of this unsafe function.
    unsafe {
        asm!("in ax, dx", in("dx") port, out("ax") value, options(nomem, nostack, preserves_flags));
    }
    value
}

#[inline]
pub unsafe fn outl(port: u16, value: u32) {
    // SAFETY: port I/O is the entire purpose of this unsafe function.
    unsafe {
        asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack, preserves_flags));
    }
}

#[inline]
pub unsafe fn inl(port: u16) -> u32 {
    let value: u32;
    // SAFETY: port I/O is the entire purpose of this unsafe function.
    unsafe {
        asm!("in eax, dx", in("dx") port, out("eax") value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Short delay used between PIC initialization commands.
#[inline]
pub unsafe fn io_wait() {
    // SAFETY: writing to the unused POST diagnostic port is side-effect free
    // for the kernel and is the canonical PIC delay.
    unsafe { outb(0x80, 0) };
}
