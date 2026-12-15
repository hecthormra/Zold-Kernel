//! Native `rm` (zoldos-coreutils): remove files, empty directories, and
//! with `-r` whole trees.
//!
//! Subset by design: `rm [-f] [-r] <path>...`.  `-f` suppresses errors for
//! missing operands (the idiom `rm -rf` cleanups in package recipes rely
//! on).  `-r` removes directory trees leaf-first; a plain invocation
//! removes only files and empty directories.
#![no_std]
#![no_main]

use zoldrt::*;

const MAX_PATH: usize = 512;
const S_IFMT: i64 = 0o170000;
const S_IFDIR: i64 = 0o040000;

fn nul_buf<'a>(bytes: &[u8], buffer: &'a mut [u8; MAX_PATH]) -> &'a [u8] {
    let count = bytes.len().min(buffer.len().saturating_sub(1));
    buffer[..count].copy_from_slice(&bytes[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

fn report(path: &str) {
    eprint("rm: ");
    eprint(path);
    eprint(": cannot remove\n");
}

fn is_dir(bytes: &[u8]) -> bool {
    let mut buf = [0u8; MAX_PATH];
    let path = nul_buf(bytes, &mut buf);
    let mode = stat_mode(path);
    mode >= 0 && mode & S_IFMT == S_IFDIR
}

fn join_into(out: &mut [u8; MAX_PATH], len: &mut usize, part: &[u8]) -> bool {
    if *len > 0 && out[*len - 1] != b'/' {
        if *len + 1 >= MAX_PATH {
            return false;
        }
        out[*len] = b'/';
        *len += 1;
    }
    if *len + part.len() >= MAX_PATH {
        return false;
    }
    out[*len..*len + part.len()].copy_from_slice(part);
    *len += part.len();
    true
}

fn remove_path(bytes: &[u8], recursive: bool, force: bool, depth: usize) -> i32 {
    if depth > 16 {
        if !force {
            report(core::str::from_utf8(bytes).unwrap_or(""));
        }
        return 1;
    }
    let mut buf = [0u8; MAX_PATH];
    let path = nul_buf(bytes, &mut buf);
    if recursive && is_dir(bytes) {
        let fd = open_read(path);
        if fd < 0 {
            if !force {
                report(core::str::from_utf8(bytes).unwrap_or(""));
            }
            return 1;
        }
        let mut status = 0;
        let mut buffer = [0u8; 2048];
        loop {
            // SAFETY: `buffer` is a valid user range for the duration of the call.
            let read = unsafe {
                syscall(
                    SYS_GETDENTS64,
                    fd as u64,
                    buffer.as_mut_ptr() as u64,
                    buffer.len() as u64,
                    0,
                    0,
                    0,
                )
            };
            if read <= 0 {
                break;
            }
            let data = &buffer[..read as usize];
            let mut offset = 0usize;
            while offset + 19 <= data.len() {
                let reclen = u16::from_le_bytes([data[offset + 16], data[offset + 17]]) as usize;
                if reclen == 0 || offset + reclen > data.len() {
                    break;
                }
                let name_start = offset + 19;
                let name_end = data[name_start..offset + reclen]
                    .iter()
                    .position(|&byte| byte == 0)
                    .map(|pos| name_start + pos)
                    .unwrap_or(offset + reclen);
                let name = &data[name_start..name_end];
                if name != b"." && name != b".." {
                    let mut child = [0u8; MAX_PATH];
                    let mut child_len = bytes.len();
                    child[..child_len].copy_from_slice(bytes);
                    if join_into(&mut child, &mut child_len, name) {
                        if remove_path(&child[..child_len], recursive, force, depth + 1) != 0 {
                            status = 1;
                        }
                    } else if !force {
                        report(core::str::from_utf8(bytes).unwrap_or(""));
                        status = 1;
                    }
                }
                offset += reclen;
            }
        }
        close(fd);
        let mut self_buf = [0u8; MAX_PATH];
        let self_path = nul_buf(bytes, &mut self_buf);
        if rmdir(self_path) < 0 && !force {
            report(core::str::from_utf8(bytes).unwrap_or(""));
            return 1;
        }
        return status;
    }
    if unlink(path) == 0 || rmdir(path) == 0 {
        return 0;
    }
    if force {
        return 0;
    }
    report(core::str::from_utf8(bytes).unwrap_or(""));
    1
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut force = false;
    let mut recursive = false;
    let mut status = 0i32;
    let mut saw_operand = false;
    for index in 1..argc as usize {
        let Some(argument) = get_arg(argv, index) else {
            continue;
        };
        if argument.starts_with('-') && argument.len() > 1 && argument != "--" {
            let mut valid = true;
            for flag in argument[1..].bytes() {
                match flag {
                    b'f' => force = true,
                    b'r' | b'R' => recursive = true,
                    _ => valid = false,
                }
            }
            if valid {
                continue;
            }
            eprint("rm: unknown option: ");
            eprint(argument);
            eprint("\nusage: rm [-f] [-r] <path>...\n");
            exit(2);
        }
        saw_operand = true;
        if remove_path(argument.as_bytes(), recursive, force, 0) != 0 {
            status = 1;
        }
    }
    if !saw_operand {
        eprint("usage: rm [-f] [-r] <path>...\n");
        status = 1;
    }
    exit(status)
}
