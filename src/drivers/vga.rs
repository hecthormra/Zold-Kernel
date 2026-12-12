//! VGA text-mode console (80x25, colour).
//!
//! The framebuffer is accessed through the higher-half direct map, never via
//! the identity mapping, so the kernel keeps working after the low identity
//! map is removed.

use crate::arch::x86_64::port::{inb, outb};
use crate::boot::phys_to_virt;
use core::cell::UnsafeCell;

const VGA_PHYS: u64 = 0x000B_8000;
const WIDTH: usize = 80;
const HEIGHT: usize = 25;

const BLACK: u8 = 0;
const LIGHT_GREY: u8 = 7;
const WHITE: u8 = 15;

#[derive(Clone, Copy)]
struct VgaState {
    row: usize,
    col: usize,
    color: u8,
}

struct VgaCell(UnsafeCell<VgaState>);

// SAFETY: the console lock serializes access.  The panic path is intentionally
// lock-free but the kernel is stopped at that point.
unsafe impl Sync for VgaCell {}

static STATE: VgaCell = VgaCell(UnsafeCell::new(VgaState {
    row: 0,
    col: 0,
    color: (BLACK << 4) | LIGHT_GREY,
}));

#[inline]
fn buffer() -> *mut u16 {
    phys_to_virt(VGA_PHYS) as *mut u16
}

fn state() -> &'static mut VgaState {
    // SAFETY: callers either hold the console lock or have stopped the kernel.
    unsafe { &mut *STATE.0.get() }
}

pub fn init() {
    let s = state();
    s.row = 0;
    s.col = 0;
    s.color = (BLACK << 4) | LIGHT_GREY;
    clear();
}

pub fn clear() {
    let s = state();
    let blank = ((s.color as u16) << 8) | b' ' as u16;
    for i in 0..WIDTH * HEIGHT {
        unsafe { buffer().add(i).write_volatile(blank) };
    }
    s.row = 0;
    s.col = 0;
    update_cursor();
}

pub fn set_color(foreground: u8, background: u8) {
    state().color = (background << 4) | (foreground & 0x0F);
}

fn update_cursor() {
    let s = state();
    let pos = (s.row * WIDTH + s.col) as u16;
    unsafe {
        outb(0x3D4, 0x0F);
        outb(0x3D5, (pos & 0xFF) as u8);
        outb(0x3D4, 0x0E);
        outb(0x3D5, (pos >> 8) as u8);
    }
}

fn scroll() {
    let s = state();
    let cell_size = core::mem::size_of::<u16>();
    unsafe {
        // Move rows 1..HEIGHT up by one.
        core::ptr::copy(
            buffer().add(WIDTH) as *const u8,
            buffer() as *mut u8,
            (HEIGHT - 1) * WIDTH * cell_size,
        );
        let blank = ((s.color as u16) << 8) | b' ' as u16;
        for i in (HEIGHT - 1) * WIDTH..HEIGHT * WIDTH {
            buffer().add(i).write_volatile(blank);
        }
    }
    s.row = HEIGHT - 1;
}

pub fn write_byte(byte: u8) {
    let s = state();
    match byte {
        b'\n' => {
            s.col = 0;
            s.row += 1;
        }
        b'\r' => s.col = 0,
        b'\t' => {
            let next = (s.col + 8) & !7;
            while s.col < next && s.col < WIDTH {
                write_byte(b' ');
            }
        }
        0x08 => {
            if s.col > 0 {
                s.col -= 1;
                let idx = s.row * WIDTH + s.col;
                let blank = ((s.color as u16) << 8) | b' ' as u16;
                unsafe { buffer().add(idx).write_volatile(blank) };
            }
        }
        0x20..=0x7E => {
            if s.col >= WIDTH {
                s.col = 0;
                s.row += 1;
            }
            if s.row >= HEIGHT {
                scroll();
            }
            let idx = s.row * WIDTH + s.col;
            let cell = ((s.color as u16) << 8) | byte as u16;
            unsafe { buffer().add(idx).write_volatile(cell) };
            s.col += 1;
        }
        _ => {}
    }
    if s.col >= WIDTH {
        s.col = 0;
        s.row += 1;
    }
    while s.row >= HEIGHT {
        scroll();
    }
    update_cursor();
}

pub fn write_str(s: &str) {
    for &byte in s.as_bytes() {
        write_byte(byte);
    }
}

/// Read the VGA miscellaneous input status register.  Used only for a short
/// I/O delay on very old chipsets.
#[allow(dead_code)]
fn input_status() -> u8 {
    unsafe { inb(0x3DA) }
}
