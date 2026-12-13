//! Native `id` (zold-user-permision): print the caller's ids.
//! Usage: id
//!
//! Prints the real uid/gid with account names resolved from `/etc/passwd`
//! when available, the effective ids when they differ, and the
//! supplementary group list reported by `getgroups`.

#![no_std]
#![no_main]

use zoldrt::*;

const MAX_PASSWD: usize = 4096;

fn print_u32(value: u32) {
    let mut digits = [0u8; 10];
    let mut at = digits.len();
    let mut value = value;
    if value == 0 {
        at -= 1;
        digits[at] = b'0';
    }
    while value > 0 {
        at -= 1;
        digits[at] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    write_all(1, &digits[at..]);
}

fn print_id(label: &str, id: u32, name: Option<&str>) {
    print(label);
    print_u32(id);
    if let Some(name) = name {
        if !name.is_empty() {
            print("(");
            print(name);
            print(")");
        }
    }
}

/// Resolve a uid/gid to an account name by scanning `/etc/passwd`.
fn lookup_name<'a>(passwd: &'a [u8], by_uid: bool, wanted: u32) -> Option<&'a str> {
    for line in passwd.split(|&byte| byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let mut fields = line.split(|&byte| byte == b':');
        // Skip malformed lines instead of aborting the whole lookup.
        let Some(name) = fields.next() else { continue };
        let _password = fields.next();
        let Some(uid_field) = fields.next() else { continue };
        let Some(gid_field) = fields.next() else { continue };
        let field = if by_uid { uid_field } else { gid_field };
        let mut value: u32 = 0;
        let mut valid = !field.is_empty();
        for &byte in field {
            if !(b'0'..=b'9').contains(&byte) {
                valid = false;
                break;
            }
            value = value.saturating_mul(10).saturating_add(u32::from(byte - b'0'));
        }
        if valid && value == wanted {
            return core::str::from_utf8(name).ok();
        }
    }
    None
}

#[no_mangle]
pub extern "C" fn _start_rust(_argc: u64, _argv: *const *const u8) -> ! {
    let mut passwd = [0u8; MAX_PASSWD];
    let mut path_buf = [0u8; 32];
    let path = cstr(b"/etc/passwd", &mut path_buf);
    let text: &[u8] = match open_read(path) {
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
    };

    let ruid = getuid();
    let euid = geteuid();
    let rgid = getgid();
    let egid = getegid();

    print_id("uid=", ruid, lookup_name(text, true, ruid));
    print(" gid=");
    print_id("", rgid, lookup_name(text, false, rgid));
    if euid != ruid {
        print(" euid=");
        print_id("", euid, lookup_name(text, true, euid));
    }
    if egid != rgid {
        print(" egid=");
        print_id("", egid, lookup_name(text, false, egid));
    }

    print(" groups=");
    let mut groups = [0u32; 32];
    let count = getgroups(&mut groups);
    print_id("", egid, lookup_name(text, false, egid));
    if count > 0 {
        for &gid in &groups[..(count as usize).min(groups.len())] {
            print(",");
            print_id("", gid, lookup_name(text, false, gid));
        }
    }
    print("\n");
    exit(0)
}

/// NUL-terminate `text` in `buffer` and return the C string.
fn cstr<'a>(text: &[u8], buffer: &'a mut [u8]) -> &'a [u8] {
    let count = text.len().min(buffer.len() - 1);
    buffer[..count].copy_from_slice(&text[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}
