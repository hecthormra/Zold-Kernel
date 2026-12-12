//! Native `uname` (zoldos-ultils-system): print system information.
//!
//! Flags: `-s` sysname (default), `-n` nodename, `-r` release, `-v`
//! version, `-m` machine, `-a` all of them.  Selected fields print on one
//! line separated by spaces, like POSIX uname.
#![no_std]
#![no_main]

use zoldrt::*;

const FIELD: usize = 65;

fn field_text(buffer: &[u8; 390], index: usize) -> &str {
    let slice = &buffer[index * FIELD..(index + 1) * FIELD];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(FIELD);
    core::str::from_utf8(&slice[..end]).unwrap_or("")
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    // Field order: 0 sysname, 1 nodename, 2 release, 3 version, 4 machine.
    let mut selected = [false; 5];
    let mut any = false;
    for index in 1..argc as usize {
        let Some(arg) = get_arg(argv, index) else {
            continue;
        };
        if !arg.starts_with('-') || arg.len() < 2 {
            eprint("uname: unexpected operand: ");
            eprint(arg);
            eprint("\nusage: uname [-s] [-n] [-r] [-v] [-m] [-a]\n");
            exit(2);
        }
        for &flag in &arg.as_bytes()[1..] {
            match flag {
                b's' => selected[0] = true,
                b'n' => selected[1] = true,
                b'r' => selected[2] = true,
                b'v' => selected[3] = true,
                b'm' => selected[4] = true,
                b'a' => selected = [true; 5],
                _ => {
                    eprint("uname: unknown option\n");
                    exit(2);
                }
            }
            any = true;
        }
    }
    if !any {
        selected[0] = true;
    }

    let mut buffer = [0u8; 390];
    // SAFETY: buffer is a valid writable user range for the call.
    let result = unsafe { syscall(SYS_UNAME, buffer.as_mut_ptr() as u64, 0, 0, 0, 0, 0) };
    if result < 0 {
        eprint("uname: system call failed\n");
        exit(1);
    }

    let mut first = true;
    for (index, &want) in selected.iter().enumerate() {
        if !want {
            continue;
        }
        if !first {
            print(" ");
        }
        first = false;
        print(field_text(&buffer, index));
    }
    print("\n");
    exit(0)
}
