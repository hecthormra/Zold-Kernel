//! Native `ps` (zold-system-procs): list live processes from /proc.
//! Usage: ps [-p PID]   — on ZoldOS one process runs at a time, suspended
//! forked parents are shown as sleeping.
#![no_std]
#![no_main]

use zoldrt::*;

fn cpath<'a>(text: &str, buffer: &'a mut [u8; 128]) -> &'a [u8] {
    let count = text.len().min(buffer.len() - 1);
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

fn parse_pid(text: &str) -> Option<u64> {
    let mut value = 0u64;
    for &byte in text.as_bytes() {
        value = value.checked_mul(10)?.checked_add((byte as u64).wrapping_sub(b'0' as u64))?;
        if !byte.is_ascii_digit() {
            return None;
        }
    }
    Some(value)
}

fn print_number(value: u64) {
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    let mut remaining = value;
    if remaining == 0 {
        digits[0] = b'0';
        count = 1;
    }
    while remaining != 0 {
        digits[count] = b'0' + (remaining % 10) as u8;
        remaining /= 10;
        count += 1;
    }
    let mut number = [0u8; 20];
    for index in 0..count {
        number[index] = digits[count - 1 - index];
    }
    write_all(1, &number[..count]);
}

fn show_status(pid: u64) {
    let mut path = [0u8; 128];
    let path = proc_status_path(pid, &mut path);
    let fd = open_read(path);
    if fd < 0 {
        return;
    }
    let mut buffer = [0u8; 512];
    let read = read_fd(fd, &mut buffer);
    close(fd);
    if read <= 0 {
        return;
    }
    for line in core::str::from_utf8(&buffer[..read as usize])
        .unwrap_or("")
        .lines()
    {
        if line.starts_with("Name:") || line.starts_with("State:") {
            write_all(1, line.as_bytes());
            print_byte(b' ');
        }
    }
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut only: Option<u64> = None;
    let mut index = 1usize;
    while index < argc as usize {
        let Some(arg) = get_arg(argv, index) else {
            index += 1;
            continue;
        };
        if arg == "-p" {
            if let Some(value) = get_arg(argv, index + 1).and_then(parse_pid) {
                only = Some(value);
            }
            index += 2;
        } else {
            index += 1;
        }
    }

    let mut root = [0u8; 128];
    let fd = open_read(cpath("/proc", &mut root));
    if fd < 0 {
        eprint("ps: /proc unavailable\n");
        exit(1);
    }
    print("  PID TTY          STAT TIME COMMAND\n");
    let mut buffer = [0u8; 2048];
    loop {
        // SAFETY: `buffer` is a valid user range for the call.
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
            let is_dir = data[offset + 18] == 4;
            let name = &data[offset + 19..offset + reclen];
            let name = &name[..name.iter().position(|&byte| byte == 0).unwrap_or(name.len())];
            if is_dir {
                if let Ok(text) = core::str::from_utf8(name) {
                    if let Some(pid) = parse_pid(text) {
                        if only.is_some_and(|wanted| wanted != pid) {
                            offset += reclen;
                            continue;
                        }
                        print(" ");
                        print_number(pid);
                        print(" ttyS0        ");
                        show_status(pid);
                        print_byte(b'\n');
                    }
                }
            }
            offset += reclen;
        }
    }
    close(fd);
    exit(0)
}
