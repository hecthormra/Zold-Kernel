//! Native `head` (zoldos-ultils-unix): print the first lines of a file.
//! Usage: head [-n count] [file]   (default count: 10; `-` or none: stdin)
#![no_std]
#![no_main]

use zoldrt::*;

fn cpath<'a>(text: &str, buffer: &'a mut [u8; 256]) -> &'a [u8] {
    let count = text.len().min(buffer.len().saturating_sub(1));
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

fn parse_count(text: &str) -> Option<usize> {
    if text.is_empty() {
        return None;
    }
    let mut value: usize = 0;
    for &b in text.as_bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add((b - b'0') as usize)?;
    }
    Some(value)
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut count: usize = 10;
    let mut file: Option<&str> = None;
    let mut index = 1usize;
    while index < argc as usize {
        let Some(arg) = get_arg(argv, index) else {
            index += 1;
            continue;
        };
        index += 1;
        if file.is_some() {
            eprint("head: unexpected extra operand\n");
            exit(2);
        }
        if arg == "-n" {
            let Some(value) = get_arg(argv, index) else {
                eprint("head: -n needs a count\n");
                exit(2);
            };
            index += 1;
            match parse_count(value) {
                Some(parsed) => count = parsed,
                None => {
                    eprint("head: invalid count: ");
                    eprint(value);
                    eprint("\n");
                    exit(2);
                }
            }
        } else if let Some(num) = arg.strip_prefix('-') {
            match parse_count(num) {
                Some(parsed) => count = parsed,
                None => {
                    eprint("head: unknown option: ");
                    eprint(arg);
                    eprint("\n");
                    exit(2);
                }
            }
        } else {
            file = Some(arg);
        }
    }

    let mut input: i64 = 0;
    let mut path_buf = [0u8; 256];
    if let Some(name) = file {
        if name != "-" {
            let path = cpath(name, &mut path_buf);
            input = open_read(path);
            if input < 0 {
                eprint("head: cannot open ");
                eprint(name);
                eprint("\n");
                exit(1);
            }
        }
    }

    let mut remaining = count;
    let mut buffer = [0u8; 1024];
    loop {
        if remaining == 0 {
            break;
        }
        let read = read_fd(input, &mut buffer);
        if read <= 0 {
            break;
        }
        let mut upto = read as usize;
        for (pos, &byte) in buffer[..upto].iter().enumerate() {
            if byte == b'\n' {
                remaining -= 1;
                if remaining == 0 {
                    upto = pos + 1;
                    break;
                }
            }
        }
        write_all(1, &buffer[..upto]);
    }
    if input != 0 {
        close(input);
    }
    exit(0)
}
