//! Linear framebuffer text console (Multiboot2 tag 8 / UEFI GOP).
//!
//! Used when the bootloader provides a direct-colour framebuffer
//! (`zold-loader-efi` passes the GOP mode).  The BIOS/GRUB path keeps the
//! VGA text console in `vga.rs`; the console layer selects between them.
//! Text is rendered directly into the framebuffer with the 8x16 bitmap
//! font in `font8x16.rs` — no VGA register programming is involved.

use crate::boot::{phys_to_virt, FramebufferInfo};
use crate::drivers::font8x16::FONT8X16;
use core::cell::UnsafeCell;

const GLYPH_W: usize = 8;
const GLYPH_H: usize = 16;

const CURSOR_W: usize = 12;
const CURSOR_H: usize = 16;
/// Mouse pointer shape, one row per entry; the leftmost pixel is the MSB of
/// the low 12 bits.
const CURSOR: [u16; CURSOR_H] = [
    0b1000_0000_0000,
    0b1100_0000_0000,
    0b1110_0000_0000,
    0b1111_0000_0000,
    0b1111_1000_0000,
    0b1111_1100_0000,
    0b1111_1110_0000,
    0b1111_1111_0000,
    0b1111_1111_1000,
    0b1111_1111_1100,
    0b1111_1111_1110,
    0b1111_1100_0000,
    0b1110_0110_0000,
    0b1110_0110_0000,
    0b1100_0011_0000,
    0b0000_0011_0000,
];

struct FbState {
    base: *mut u32,
    pitch_bytes: usize,
    width: usize,
    height: usize,
    cols: usize,
    rows: usize,
    fg: u32,
    bg: u32,
    row: usize,
    col: usize,
    active: bool,
    cursor_fg: u32,
    cursor_border: u32,
    cursor_pressed_fg: u32,
    mouse_x: usize,
    mouse_y: usize,
    mouse_enabled: bool,
    mouse_visible: bool,
    mouse_pressed: bool,
    mouse_saved: [u32; CURSOR_W * CURSOR_H],
}

struct FbCell(UnsafeCell<FbState>);

// SAFETY: the console lock serializes access; the panic path is lock-free
// but runs with the kernel stopped.
unsafe impl Sync for FbCell {}

static STATE: FbCell = FbCell(UnsafeCell::new(FbState {
    base: core::ptr::null_mut(),
    pitch_bytes: 0,
    width: 0,
    height: 0,
    cols: 0,
    rows: 0,
    fg: 0,
    bg: 0,
    row: 0,
    col: 0,
    active: false,
    cursor_fg: 0,
    cursor_border: 0,
    cursor_pressed_fg: 0,
    mouse_x: 0,
    mouse_y: 0,
    mouse_enabled: false,
    mouse_visible: false,
    mouse_pressed: false,
    mouse_saved: [0; CURSOR_W * CURSOR_H],
}));

fn state() -> &'static mut FbState {
    // SAFETY: callers hold the console lock or have stopped the kernel.
    unsafe { &mut *STATE.0.get() }
}

fn pack_channel(value: u8, pos: u8, size: u8) -> u32 {
    if size == 0 {
        return 0;
    }
    let shifted = if size >= 8 {
        value as u32
    } else {
        ((value as u32) >> (8 - size)) << pos
    };
    if size >= 8 {
        shifted << pos
    } else {
        shifted
    }
}

fn pack_pixel(info: &FramebufferInfo, r: u8, g: u8, b: u8) -> u32 {
    pack_channel(r, info.red_pos, info.red_size)
        | pack_channel(g, info.green_pos, info.green_size)
        | pack_channel(b, info.blue_pos, info.blue_size)
}

/// Initialize the framebuffer console.  Returns false (leaving the VGA
/// console in charge) when the description is not a usable 32-bit
/// direct-colour mode inside the 4 GiB direct map.
pub fn init(info: &FramebufferInfo) -> bool {
    if info.fb_type != 1 || info.bpp != 32 || info.addr == 0 || info.addr >= 0x1_0000_0000 {
        return false;
    }
    if info.width < GLYPH_W as u32 || info.height < GLYPH_H as u32 {
        return false;
    }
    if (info.pitch as usize) < info.width as usize * 4 {
        return false;
    }
    let s = state();
    s.base = phys_to_virt(info.addr) as *mut u32;
    s.pitch_bytes = info.pitch as usize;
    s.width = info.width as usize;
    s.height = info.height as usize;
    s.cols = info.width as usize / GLYPH_W;
    s.rows = info.height as usize / GLYPH_H;
    s.fg = pack_pixel(info, 0xE8, 0xE8, 0xE8);
    s.bg = pack_pixel(info, 0, 0, 0);
    s.cursor_fg = pack_pixel(info, 0xFF, 0xFF, 0xFF);
    s.cursor_border = pack_pixel(info, 0, 0, 0);
    s.cursor_pressed_fg = pack_pixel(info, 0xFF, 0x50, 0x50);
    s.row = 0;
    s.col = 0;
    s.active = true;
    s.mouse_x = s.width / 2;
    s.mouse_y = s.height / 2;
    s.mouse_enabled = false;
    s.mouse_visible = false;
    s.mouse_pressed = false;
    clear();
    true
}

pub fn is_active() -> bool {
    state().active
}

pub fn clear() {
    let s = state();
    if !s.active {
        return;
    }
    s.restore_mouse();
    let total_pixels = s.pitch_bytes * s.rows * GLYPH_H / 4;
    // SAFETY: `base` was validated by init() and the pitch covers the mode.
    let pixels = unsafe { core::slice::from_raw_parts_mut(s.base, total_pixels) };
    pixels.fill(s.bg);
    s.row = 0;
    s.col = 0;
    s.draw_mouse();
}

fn scroll(s: &mut FbState) {
    let line_bytes = s.pitch_bytes * GLYPH_H;
    // SAFETY: both ranges are inside the validated framebuffer.
    unsafe {
        core::ptr::copy(
            s.base_byte_ptr(line_bytes),
            s.base_byte_ptr(0),
            line_bytes * (s.rows - 1),
        );
    }
    s.row = s.rows - 1;
    // Blank the last text row.
    erase_row(s, s.row);
}

fn erase_row(s: &mut FbState, row: usize) {
    for x in 0..s.cols * GLYPH_W {
        for y in 0..GLYPH_H {
            s.set_pixel(x, row * GLYPH_H + y, s.bg);
        }
    }
}

impl FbState {
    fn base_byte_ptr(&self, offset: usize) -> *mut u8 {
        (self.base as *mut u8).wrapping_add(offset)
    }

    fn set_pixel(&mut self, x: usize, y: usize, value: u32) {
        let offset = y * self.pitch_bytes + x * 4;
        // SAFETY: offset is within the validated mode geometry.
        unsafe {
            self.base_byte_ptr(offset).cast::<u32>().write_volatile(value);
        }
    }

    fn get_pixel(&self, x: usize, y: usize) -> u32 {
        let offset = y * self.pitch_bytes + x * 4;
        // SAFETY: offset is within the validated mode geometry.
        unsafe { self.base_byte_ptr(offset).cast::<u32>().read_volatile() }
    }

    /// Remove the software pointer from the screen, restoring the pixels
    /// underneath it.  Idempotent.
    fn restore_mouse(&mut self) {
        if !self.mouse_visible {
            return;
        }
        for y in 0..CURSOR_H {
            for x in 0..CURSOR_W {
                let value = self.mouse_saved[y * CURSOR_W + x];
                self.set_pixel(self.mouse_x + x, self.mouse_y + y, value);
            }
        }
        self.mouse_visible = false;
    }

    /// Draw the pointer at its current position, saving the background so a
    /// later [`restore_mouse`] can put it back.  Idempotent.
    fn draw_mouse(&mut self) {
        if !self.active
            || !self.mouse_enabled
            || self.mouse_visible
            || self.width < CURSOR_W
            || self.height < CURSOR_H
        {
            return;
        }
        let max_x = self.width - CURSOR_W;
        let max_y = self.height - CURSOR_H;
        if self.mouse_x > max_x {
            self.mouse_x = max_x;
        }
        if self.mouse_y > max_y {
            self.mouse_y = max_y;
        }
        for y in 0..CURSOR_H {
            for x in 0..CURSOR_W {
                let value = self.get_pixel(self.mouse_x + x, self.mouse_y + y);
                self.mouse_saved[y * CURSOR_W + x] = value;
            }
        }
        let fill = if self.mouse_pressed {
            self.cursor_pressed_fg
        } else {
            self.cursor_fg
        };
        for y in 0..CURSOR_H {
            for x in 0..CURSOR_W {
                let on = CURSOR[y] & (1 << (CURSOR_W - 1 - x)) != 0;
                if on {
                    self.set_pixel(self.mouse_x + x, self.mouse_y + y, fill);
                } else if cursor_has_neighbour(x, y) {
                    self.set_pixel(
                        self.mouse_x + x,
                        self.mouse_y + y,
                        self.cursor_border,
                    );
                }
            }
        }
        self.mouse_visible = true;
    }

    fn draw_char(&mut self, ch: u8) {
        let glyph = &FONT8X16[(ch & 0x7F) as usize];
        let x0 = self.col * GLYPH_W;
        let y0 = self.row * GLYPH_H;
        for (gy, bits) in glyph.iter().enumerate() {
            for gx in 0..GLYPH_W {
                let on = bits & (0x80 >> gx) != 0;
                self.set_pixel(x0 + gx, y0 + gy, if on { self.fg } else { self.bg });
            }
        }
    }

    fn erase_at_cursor(&mut self) {
        let x0 = self.col * GLYPH_W;
        let y0 = self.row * GLYPH_H;
        for y in 0..GLYPH_H {
            for x in 0..GLYPH_W {
                self.set_pixel(x0 + x, y0 + y, self.bg);
            }
        }
    }

    fn write_byte_inner(&mut self, byte: u8) {
        match byte {
            b'\n' => {
                self.col = 0;
                self.row += 1;
            }
            b'\r' => self.col = 0,
            b'\t' => {
                let next = (self.col + 8) & !7;
                while self.col < next && self.col < self.cols {
                    self.write_byte_inner(b' ');
                }
            }
            0x08 => {
                if self.col > 0 {
                    self.col -= 1;
                    self.erase_at_cursor();
                }
            }
            0x20..=0x7E => {
                if self.col >= self.cols {
                    self.col = 0;
                    self.row += 1;
                }
                if self.row >= self.rows {
                    scroll(self);
                }
                self.draw_char(byte);
                self.col += 1;
            }
            _ => {}
        }
        if self.col >= self.cols {
            self.col = 0;
            self.row += 1;
        }
        while self.row >= self.rows {
            scroll(self);
        }
    }
}

fn cursor_pixel(x: isize, y: isize) -> bool {
    if x < 0 || y < 0 || x >= CURSOR_W as isize || y >= CURSOR_H as isize {
        return false;
    }
    CURSOR[y as usize] & (1 << (CURSOR_W - 1 - x as usize)) != 0
}

fn cursor_has_neighbour(x: usize, y: usize) -> bool {
    let x = x as isize;
    let y = y as isize;
    for dy in -1..=1 {
        for dx in -1..=1 {
            if dx == 0 && dy == 0 {
                continue;
            }
            if cursor_pixel(x + dx, y + dy) {
                return true;
            }
        }
    }
    false
}

pub fn write_byte(byte: u8) {
    let s = state();
    if !s.active {
        return;
    }
    s.restore_mouse();
    s.write_byte_inner(byte);
    s.draw_mouse();
}

pub fn write_str(text: &str) {
    let s = state();
    if !s.active {
        return;
    }
    s.restore_mouse();
    for &byte in text.as_bytes() {
        s.write_byte_inner(byte);
    }
    s.draw_mouse();
}

/// Move the software pointer by a relative amount and redraw it.
pub fn mouse_move(dx: i32, dy: i32) {
    let s = state();
    if !s.active || !s.mouse_enabled {
        return;
    }
    s.restore_mouse();
    let max_x = s.width.saturating_sub(CURSOR_W) as i32;
    let max_y = s.height.saturating_sub(CURSOR_H) as i32;
    s.mouse_x = (s.mouse_x as i32 + dx).clamp(0, max_x) as usize;
    s.mouse_y = (s.mouse_y as i32 + dy).clamp(0, max_y) as usize;
    s.draw_mouse();
}

/// Update the pointer button state (bit 0 left, bit 1 right, bit 2 middle).
pub fn mouse_set_buttons(buttons: u8) {
    let s = state();
    if !s.active || !s.mouse_enabled {
        return;
    }
    let pressed = buttons & 1 != 0;
    if pressed == s.mouse_pressed {
        return;
    }
    s.restore_mouse();
    s.mouse_pressed = pressed;
    s.draw_mouse();
}

/// Show the pointer for the first time.  Called when a USB HID mouse is
/// detected; without a pointer device the framebuffer stays text-only.
pub fn mouse_enable() {
    let s = state();
    if !s.active || s.mouse_enabled {
        return;
    }
    s.mouse_enabled = true;
    s.mouse_x = s.width / 2;
    s.mouse_y = s.height / 2;
    s.draw_mouse();
}

pub fn mouse_position() -> Option<(usize, usize)> {
    let s = state();
    if s.active && s.mouse_enabled {
        Some((s.mouse_x, s.mouse_y))
    } else {
        None
    }
}

pub fn mouse_shown() -> bool {
    state().mouse_visible
}

