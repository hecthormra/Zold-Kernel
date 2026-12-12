//! Kernel console: every formatted diagnostic goes to both serial and VGA.

use crate::boot::FramebufferInfo;
use crate::drivers::{fb, serial, vga};
use crate::sync::SpinLock;
use core::fmt::{self, Write};

static LOCK: SpinLock<()> = SpinLock::new(());

struct ConsoleWriter;

impl Write for ConsoleWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        serial::write_str(s);
        // The linear framebuffer (UEFI/GOP path) replaces VGA text mode
        // when the bootloader provided one; VGA text memory is not
        // visible in a graphics mode.
        if fb::is_active() {
            fb::write_str(s);
        } else {
            vga::write_str(s);
        }
        Ok(())
    }
}

pub fn init() {
    serial::init();
    vga::init();
}

/// Switch the display console to a bootloader-provided linear
/// framebuffer.  Returns true when the mode was accepted.
pub fn init_framebuffer(info: &FramebufferInfo) -> bool {
    let _guard = LOCK.lock();
    fb::init(info)
}

/// Formatted output protected by the console lock.
pub fn _print(args: fmt::Arguments<'_>) {
    let _guard = LOCK.lock();
    let _ = ConsoleWriter.write_fmt(args);
}

/// Lock-free output for the panic path.  Must only be used when the kernel has
/// already stopped making forward progress.
pub fn panic_print(args: fmt::Arguments<'_>) {
    let mut writer = ConsoleWriter;
    let _ = writer.write_fmt(args);
}

pub fn clear_screen() {
    let _guard = LOCK.lock();
    if fb::is_active() {
        fb::clear();
    } else {
        vga::clear();
    }
}

/// Write raw bytes to both consoles.  Newlines are translated for the serial
/// port; VGA handles them itself.
pub fn write_bytes(bytes: &[u8]) {
    let _guard = LOCK.lock();
    for &byte in bytes {
        if byte == b'\n' {
            serial::write_byte(b'\r');
        }
        serial::write_byte(byte);
        if fb::is_active() {
            fb::write_byte(byte);
        } else {
            vga::write_byte(byte);
        }
    }
}

/// True when input waits on COM1, the PS/2 keyboard or a USB HID device
/// (non-consuming).
pub fn input_ready() -> bool {
    crate::drivers::usb::poll();
    serial::data_ready() || crate::drivers::keyboard::has_data()
}

/// One non-blocking input byte from COM1, the PS/2 keyboard or a USB HID
/// device, if any is already queued.
pub fn try_read_byte() -> Option<u8> {
    crate::drivers::usb::poll();
    serial::try_read_byte().or_else(crate::drivers::keyboard::try_read)
}

/// Block until one byte arrives from COM1 or the PS/2 keyboard.
///
/// Interrupts are explicitly enabled while waiting because the `syscall`
/// instruction masks them on entry.
pub fn read_byte_blocking() -> u8 {
    loop {
        crate::drivers::usb::poll();
        if let Some(byte) = serial::try_read_byte().or_else(crate::drivers::keyboard::try_read) {
            return byte;
        }
        // SAFETY: the interrupt handlers only append to the serial/keyboard
        // buffers; the caller's kernel stack is protected by TSS.RSP0.
        unsafe {
            core::arch::asm!("sti; hlt; cli", options(nomem, nostack, preserves_flags));
        }
    }
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::console::_print(format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! println {
    () => {
        $crate::console::_print(format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::console::_print(format_args!("{}\n", format_args!($($arg)*)))
    };
}
