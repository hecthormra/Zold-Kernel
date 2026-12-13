//! Native `chmod` (zold-user-permision): change file permission bits.
//! Usage: chmod MODE FILE...
//!
//! `MODE` is an octal number (for example `755` or `4755`).  Symbolic
//! modes are not part of this subset; the kernel still enforces that only
//! the owner (or root) may change a file's mode.

#![no_std]
#![no_main]

use zoldrt::*;

fn cpath<'a>(text: &str, buffer: &'a mut [u8; 256]) -> &'a [u8] {
    let count = text.len().min(buffer.len() - 1);
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

fn usage() -> ! {
    eprint("usage: chmod MODE FILE...\n");
    exit(2)
}

fn parse_octal(text: &str) -> Option<u32> {
    if text.is_empty() || text.len() > 7 {
        return None;
    }
    let mut value: u32 = 0;
    for &byte in text.as_bytes() {
        if !(b'0'..=b'7').contains(&byte) {
            return None;
        }
        value = value.checked_mul(8)?.checked_add(u32::from(byte - b'0'))?;
    }
    if value > 0o7777 {
        None
    } else {
        Some(value)
    }
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    if argc < 3 {
        usage();
    }
    let Some(mode_text) = get_arg(argv, 1) else {
        usage();
    };
    let Some(mode) = parse_octal(mode_text) else {
        eprint("chmod: invalid mode: ");
        eprint(mode_text);
        eprint("\n");
        exit(2);
    };

    let mut status = 0;
    let mut path_buf = [0u8; 256];
    for index in 2..argc as usize {
        let Some(file) = get_arg(argv, index) else {
            continue;
        };
        let path = cpath(file, &mut path_buf);
        if chmod(path, mode) < 0 {
            eprint("chmod: cannot change mode of ");
            eprint(file);
            eprint("\n");
            status = 1;
        }
    }
    exit(status)
}
