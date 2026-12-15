//! Native `chmod` (zold-user-permision): change file permission bits.
//! Usage: chmod MODE FILE...
//!
//! `MODE` is an octal number (for example `755` or `4755`) or a symbolic
//! subset: `[ugoa]*[+-=][rwxX]*` and plain `+x`/`-x`/`=rwx` forms.  The
//! symbolic form is evaluated against the file's current mode, so `+x`
//! works the way recipes expect.  The kernel still enforces that only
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

fn who_bits(who: &[u8]) -> u32 {
    let mut mask: u32 = 0;
    let mut any = false;
    for &c in who {
        any = true;
        match c {
            b'u' => mask |= 0o700,
            b'g' => mask |= 0o070,
            b'o' => mask |= 0o007,
            b'a' => mask |= 0o777,
            _ => return u32::MAX,
        }
    }
    if !any {
        mask = 0o777;
    }
    mask
}

fn perm_bits(perms: &[u8], who_mask: u32, is_dir: bool) -> Option<u32> {
    let mut granted: u32 = 0;
    let mut any_x = false;
    for &c in perms {
        match c {
            b'r' => granted |= 0o444,
            b'w' => granted |= 0o222,
            b'x' => {
                granted |= 0o111;
                any_x = true;
            }
            b'X' => {
                if is_dir {
                    granted |= 0o111;
                    any_x = true;
                }
            }
            b's' => granted |= if who_mask & 0o700 != 0 { 0o4000 } else { 0o2000 },
            b't' => granted |= 0o1000,
            _ => return None,
        }
    }
    let _ = any_x;
    Some(granted & who_mask)
}

/// Evaluate a symbolic mode against `current`, or return None if invalid.
/// Supports comma-separated clauses `[ugoa]*[+-=][rwxXsSt]*` and implicit
/// `a` when the who part is omitted (`+x`, `-w`, `=rwx`).
fn apply_symbolic(text: &str, current: u32, is_dir: bool) -> Option<u32> {
    if text.is_empty() {
        return None;
    }
    let bytes = text.as_bytes();
    let mut result = current;
    let mut pos = 0usize;
    loop {
        let who_start = pos;
        while pos < bytes.len() && matches!(bytes[pos], b'u' | b'g' | b'o' | b'a') {
            pos += 1;
        }
        if pos >= bytes.len() || !matches!(bytes[pos], b'+' | b'-' | b'=') {
            return None;
        }
        let who_mask = who_bits(&bytes[who_start..pos]);
        if who_mask == u32::MAX {
            return None;
        }
        let op = bytes[pos];
        pos += 1;
        let perm_start = pos;
        while pos < bytes.len() && !matches!(bytes[pos], b',' | b'+' | b'-' | b'=') {
            pos += 1;
        }
        let bits = perm_bits(&bytes[perm_start..pos], who_mask, is_dir)?;
        match op {
            b'+' => result |= bits,
            b'-' => result &= !bits,
            _ => result = (result & !who_mask) | bits,
        }
        if pos >= bytes.len() {
            break;
        }
        if bytes[pos] == b',' {
            pos += 1;
            if pos >= bytes.len() {
                return None;
            }
        }
        // Otherwise the next clause begins right here (operator or who).
    }
    Some(result & 0o7777)
}

fn file_mode(path: &[u8]) -> Option<(u32, bool)> {
    let mode = stat_mode(path);
    if mode < 0 {
        return None;
    }
    Some(((mode & 0o7777) as u32, mode & 0o170000 == 0o040000))
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    if argc < 3 {
        usage();
    }
    let Some(mode_text) = get_arg(argv, 1) else {
        usage();
    };
    let octal = parse_octal(mode_text);

    let mut status = 0;
    let mut path_buf = [0u8; 256];
    for index in 2..argc as usize {
        let Some(file) = get_arg(argv, index) else {
            continue;
        };
        let path = cpath(file, &mut path_buf);
        let mode = match octal {
            Some(value) => value,
            None => {
                let Some((current, is_dir)) = file_mode(path) else {
                    eprint("chmod: cannot stat ");
                    eprint(file);
                    eprint("\n");
                    status = 1;
                    continue;
                };
                match apply_symbolic(mode_text, current, is_dir) {
                    Some(value) => value,
                    None => {
                        eprint("chmod: invalid mode: ");
                        eprint(mode_text);
                        eprint("\n");
                        exit(2);
                    }
                }
            }
        };
        if chmod(path, mode) < 0 {
            eprint("chmod: cannot change mode of ");
            eprint(file);
            eprint("\n");
            status = 1;
        }
    }
    exit(status)
}
