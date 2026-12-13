//! Native `chown` (zold-user-permision): change file ownership.
//! Usage: chown OWNER[:GROUP] FILE...
//!
//! Owners and groups may be given numerically or as account names resolved
//! in `/etc/passwd` (a group name resolves to the primary gid of the
//! account with that name, since there is no group database).  Omitting
//! `:GROUP` leaves the group unchanged.  The kernel enforces the usual
//! rule: only root may change the owner, and the owner may only move a
//! file to a group it belongs to.

#![no_std]
#![no_main]

use zoldrt::*;

const MAX_PASSWD: usize = 4096;

fn cpath<'a>(text: &str, buffer: &'a mut [u8; 256]) -> &'a [u8] {
    let count = text.len().min(buffer.len() - 1);
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

fn usage() -> ! {
    eprint("usage: chown OWNER[:GROUP] FILE...\n");
    exit(2)
}

fn parse_decimal(text: &str) -> Option<u32> {
    if text.is_empty() {
        return None;
    }
    let mut value: u32 = 0;
    for &byte in text.as_bytes() {
        if !(b'0'..=b'9').contains(&byte) {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))?;
    }
    Some(value)
}

/// Scan passwd text for `name`; return its uid (if `uids`) or primary gid.
fn lookup_account(passwd: &[u8], name: &str, want_uid: bool) -> Option<u32> {
    for line in passwd.split(|&byte| byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let mut fields = line.split(|&byte| byte == b':');
        // Skip malformed lines instead of aborting the whole lookup.
        let Some(user) = fields.next() else { continue };
        if core::str::from_utf8(user).ok() != Some(name) {
            continue;
        }
        let _password = fields.next();
        let Some(uid) = fields
            .next()
            .and_then(|field| core::str::from_utf8(field).ok())
            .and_then(parse_decimal)
        else {
            continue;
        };
        let Some(gid) = fields
            .next()
            .and_then(|field| core::str::from_utf8(field).ok())
            .and_then(parse_decimal)
        else {
            continue;
        };
        return Some(if want_uid { uid } else { gid });
    }
    None
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    if argc < 3 {
        usage();
    }
    let Some(spec) = get_arg(argv, 1) else {
        usage();
    };

    let (owner_text, group_text) = match spec.split_once(':') {
        Some((user, group)) => (user, Some(group)),
        None => (spec, None),
    };

    let mut passwd = [0u8; MAX_PASSWD];
    let passwd_text: &[u8] = {
        let mut p = [0u8; 32];
        let path = cstr(b"/etc/passwd", &mut p);
        match open_read(path) {
            fd if fd >= 0 => {
                let read = read_fd(fd, &mut passwd);
                close(fd);
                if read > 0 {
                    &passwd[..read as usize]
                } else {
                    &passwd[..0]
                }
            }
            _ => &passwd[..0],
        }
    };

    let uid: i64 = if let Some(parsed) = parse_decimal(owner_text) {
        parsed as i64
    } else if let Some(resolved) = lookup_account(passwd_text, owner_text, true) {
        resolved as i64
    } else {
        eprint("chown: unknown user: ");
        eprint(owner_text);
        eprint("\n");
        exit(2);
    };

    let gid: i64 = match group_text {
        None => -1,
        Some("") => -1,
        Some(text) => {
            if let Some(parsed) = parse_decimal(text) {
                parsed as i64
            } else if let Some(resolved) = lookup_account(passwd_text, text, false) {
                resolved as i64
            } else {
                eprint("chown: unknown group: ");
                eprint(text);
                eprint("\n");
                exit(2);
            }
        }
    };

    let mut status = 0;
    let mut path_buf = [0u8; 256];
    for index in 2..argc as usize {
        let Some(file) = get_arg(argv, index) else {
            continue;
        };
        let path = cpath(file, &mut path_buf);
        if chown(path, uid, gid) < 0 {
            eprint("chown: cannot change owner of ");
            eprint(file);
            eprint("\n");
            status = 1;
        }
    }
    exit(status)
}

/// NUL-terminate `text` in `buffer` and return the C string.
fn cstr<'a>(text: &[u8], buffer: &'a mut [u8]) -> &'a [u8] {
    let count = text.len().min(buffer.len() - 1);
    buffer[..count].copy_from_slice(&text[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}
