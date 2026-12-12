//! Native `test` (zoldos-ultils-unix): conditional expression evaluation.
//!
//! Subset: leading `!` negation; 1-arg non-empty; unary `-z -n -e -f -d -s`;
//! binary string `=`/`!=` and integer `-eq -ne -lt -le -gt -ge`.
//! Exit status 0 = true, 1 = false, 2 = usage error.
#![no_std]
#![no_main]

use zoldrt::*;

fn cpath<'a>(text: &str, buffer: &'a mut [u8; 256]) -> &'a [u8] {
    let count = text.len().min(buffer.len().saturating_sub(1));
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

fn parse_int(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let (negative, digits) = if bytes[0] == b'-' {
        (true, &bytes[1..])
    } else if bytes[0] == b'+' {
        (false, &bytes[1..])
    } else {
        (false, bytes)
    };
    if digits.is_empty() {
        return None;
    }
    let mut value: i64 = 0;
    for &b in digits {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add((b - b'0') as i64)?;
    }
    Some(if negative { -value } else { value })
}

fn unary(op: &str, operand: &str) -> Option<bool> {
    match op {
        "-z" => Some(operand.is_empty()),
        "-n" => Some(!operand.is_empty()),
        "-e" | "-f" | "-d" | "-s" => {
            let mut buf = [0u8; 256];
            let path = cpath(operand, &mut buf);
            let mode = stat_mode(path);
            if mode < 0 {
                return Some(false);
            }
            match op {
                "-e" => Some(true),
                "-f" => Some(mode & 0o170000 == 0o100000),
                "-d" => Some(mode & 0o170000 == 0o040000),
                _ => Some(file_size(path) > 0),
            }
        }
        _ => None,
    }
}

fn binary(left: &str, op: &str, right: &str) -> Option<bool> {
    match op {
        "=" => Some(left == right),
        "!=" => Some(left != right),
        "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
            let a = parse_int(left)?;
            let b = parse_int(right)?;
            Some(match op {
                "-eq" => a == b,
                "-ne" => a != b,
                "-lt" => a < b,
                "-le" => a <= b,
                "-gt" => a > b,
                _ => a >= b,
            })
        }
        _ => None,
    }
}

fn evaluate(args: &[&str]) -> Option<bool> {
    match args.len() {
        0 => Some(false),
        1 => Some(!args[0].is_empty()),
        2 => {
            if args[0] == "!" {
                evaluate(&args[1..]).map(|v| !v)
            } else {
                unary(args[0], args[1])
            }
        }
        3 => {
            if args[0] == "!" {
                evaluate(&args[1..]).map(|v| !v)
            } else {
                binary(args[0], args[1], args[2])
            }
        }
        4 => {
            if args[0] == "!" {
                evaluate(&args[1..]).map(|v| !v)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut args: [&str; 16] = [""; 16];
    let mut count = 0usize;
    for index in 1..argc as usize {
        let Some(arg) = get_arg(argv, index) else {
            continue;
        };
        if count < args.len() {
            args[count] = arg;
            count += 1;
        }
    }
    // Tolerate being invoked as `[ expr ]`.
    if count > 0 && args[count - 1] == "]" {
        count -= 1;
    }
    match evaluate(&args[..count]) {
        Some(true) => exit(0),
        Some(false) => exit(1),
        None => {
            eprint("test: unsupported expression\n");
            exit(2);
        }
    }
}
