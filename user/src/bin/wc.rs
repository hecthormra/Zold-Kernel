//! Native `wc` (zoldos-ultils-unix): count lines, words and bytes.
//! Usage: wc [-l] [-w] [-c] [file]   (default: all three; no file: stdin)
//! Output is the counts separated by single spaces (no field padding).
#![no_std]
#![no_main]

use zoldrt::*;

fn cpath<'a>(text: &str, buffer: &'a mut [u8; 256]) -> &'a [u8] {
    let count = text.len().min(buffer.len().saturating_sub(1));
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

fn print_u64(mut value: u64) {
    let mut digits = [0u8; 20];
    let mut pos = digits.len();
    if value == 0 {
        print_byte(b'0');
        return;
    }
    while value > 0 {
        pos -= 1;
        digits[pos] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    for &b in &digits[pos..] {
        print_byte(b);
    }
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut show_lines = false;
    let mut show_words = false;
    let mut show_bytes = false;
    let mut any_flag = false;
    let mut file: Option<&str> = None;

    for index in 1..argc as usize {
        let Some(arg) = get_arg(argv, index) else {
            continue;
        };
        if file.is_none() && arg.starts_with('-') && arg.len() > 1 {
            for &flag in &arg.as_bytes()[1..] {
                match flag {
                    b'l' => show_lines = true,
                    b'w' => show_words = true,
                    b'c' => show_bytes = true,
                    _ => {
                        eprint("wc: unknown option: ");
                        eprint(arg);
                        eprint("\n");
                        exit(2);
                    }
                }
                any_flag = true;
            }
            continue;
        }
        if file.is_some() {
            eprint("wc: unexpected extra operand\n");
            exit(2);
        }
        file = Some(arg);
    }
    if !any_flag {
        show_lines = true;
        show_words = true;
        show_bytes = true;
    }

    let mut input: i64 = 0;
    let mut path_buf = [0u8; 256];
    if let Some(name) = file {
        if name != "-" {
            let path = cpath(name, &mut path_buf);
            input = open_read(path);
            if input < 0 {
                eprint("wc: cannot open ");
                eprint(name);
                eprint("\n");
                exit(1);
            }
        }
    }

    let mut lines: u64 = 0;
    let mut words: u64 = 0;
    let mut bytes: u64 = 0;
    let mut in_word = false;
    let mut buffer = [0u8; 1024];
    loop {
        let read = read_fd(input, &mut buffer);
        if read <= 0 {
            break;
        }
        for &byte in &buffer[..read as usize] {
            bytes += 1;
            if byte == b'\n' {
                lines += 1;
            }
            let whitespace = matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C);
            if whitespace {
                in_word = false;
            } else if !in_word {
                in_word = true;
                words += 1;
            }
        }
    }
    if input != 0 {
        close(input);
    }

    let mut first = true;
    let mut emit = |value: u64| {
        if !first {
            print(" ");
        }
        first = false;
        print_u64(value);
    };
    if show_lines {
        emit(lines);
    }
    if show_words {
        emit(words);
    }
    if show_bytes {
        emit(bytes);
    }
    if let Some(name) = file {
        if name != "-" {
            print(" ");
            print(name);
        }
    }
    print("\n");
    exit(0)
}
