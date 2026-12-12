//! 8259 PIC remapping and masking.
//!
//! IRQs are remapped to vectors 0x20..0x2F so they no longer collide with CPU
//! exceptions.  The bootstrap unmasks only the PIT and the keyboard.

use crate::arch::x86_64::port::{inb, io_wait, outb};

const PIC1_COMMAND: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_COMMAND: u16 = 0xA0;
const PIC2_DATA: u16 = 0xA1;

const ICW1_INIT: u8 = 0x11;
const ICW4_8086: u8 = 0x01;
const EOI: u8 = 0x20;

pub fn init() {
    unsafe {
        outb(PIC1_COMMAND, ICW1_INIT);
        io_wait();
        outb(PIC2_COMMAND, ICW1_INIT);
        io_wait();

        outb(PIC1_DATA, 0x20);
        io_wait();
        outb(PIC2_DATA, 0x28);
        io_wait();

        outb(PIC1_DATA, 0x04); // slave is on IRQ2
        io_wait();
        outb(PIC2_DATA, 0x02);
        io_wait();

        outb(PIC1_DATA, ICW4_8086);
        io_wait();
        outb(PIC2_DATA, ICW4_8086);
        io_wait();

        // Mask everything until the drivers are ready.
        outb(PIC1_DATA, 0xFF);
        outb(PIC2_DATA, 0xFF);
    }
}

pub fn mask(irq: u8) {
    set_masked(irq, true);
}

pub fn unmask(irq: u8) {
    set_masked(irq, false);
}

fn set_masked(irq: u8, masked: bool) {
    if irq >= 16 {
        return;
    }
    let (port, bit) = if irq < 8 {
        (PIC1_DATA, irq)
    } else {
        (PIC2_DATA, irq - 8)
    };
    unsafe {
        let mut value = inb(port);
        if masked {
            value |= 1 << bit;
        } else {
            value &= !(1 << bit);
        }
        outb(port, value);
    }
}

pub fn eoi(irq: u8) {
    unsafe {
        if irq >= 8 {
            outb(PIC2_COMMAND, EOI);
        }
        outb(PIC1_COMMAND, EOI);
    }
}
