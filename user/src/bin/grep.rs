//! Native `grep` (zoldos-grep): fixed-string line search.
//!
//! Subset by design (there is no regex engine in zoldrt): the pattern is a
//! literal string, matched byte for byte.  Supported flags: `-i` (ASCII
//! case-insensitive), `-v` (invert), `-n` (line numbers), `-c` (count only).
//! With no file operand, or `-`, standard input is searched.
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

fn fold(byte: u8, insensitive: bool) -> u8 {
    if insensitive && byte.is_ascii_uppercase() {
        byte + 32
    } else {
        byte
    }
}

fn contains(haystack: &[u8], needle: &[u8], insensitive: bool) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|window| {
        window
            .iter()
            .zip(needle.iter())
            .all(|(&a, &b)| fold(a, insensitive) == fold(b, insensitive))
    })
}

struct Grep {
    pattern: [u8; 256],
    pattern_len: usize,
    insensitive: bool,
    invert: bool,
    numbers: bool,
    count_only: bool,
    selected: u64,
    had_error: bool,
}

impl Grep {
    fn process_line(&mut self, filename: Option<&str>, line_no: u64, line: &[u8], newline: bool, prefix_name: bool) {
        let body = if newline && line.last() == Some(&b'\n') {
            &line[..line.len() - 1]
        } else {
            line
        };
        let matched = contains(body, &self.pattern[..self.pattern_len], self.insensitive);
        if matched != self.invert {
            self.selected += 1;
            if self.count_only {
                return;
            }
            if prefix_name {
                if let Some(name) = filename {
                    print(name);
                    print(":");
                }
            }
            if self.numbers {
                print_u64(line_no);
                print(":");
            }
            write_all(1, body);
            if newline || !body.is_empty() {
                print("\n");
            }
        }
    }

    fn search(&mut self, input: i64, filename: Option<&str>, prefix_name: bool) -> bool {
        let mut line = [0u8; 4096];
        let mut len = 0usize;
        let mut line_no: u64 = 0;
        let mut chunk = [0u8; 1024];
        loop {
            let read = read_fd(input, &mut chunk);
            if read < 0 {
                if let Some(name) = filename {
                    eprint("grep: ");
                    eprint(name);
                    eprint(": read error\n");
                }
                self.had_error = true;
                return false;
            }
            if read == 0 {
                break;
            }
            for &byte in &chunk[..read as usize] {
                if len < line.len() {
                    line[len] = byte;
                    len += 1;
                }
                if byte == b'\n' {
                    line_no += 1;
                    self.process_line(filename, line_no, &line[..len], true, prefix_name);
                    len = 0;
                } else if len == line.len() {
                    // Overlong line: process the segment and continue.
                    line_no += 1;
                    self.process_line(filename, line_no, &line[..len], false, prefix_name);
                    len = 0;
                }
            }
        }
        if len > 0 {
            line_no += 1;
            self.process_line(filename, line_no, &line[..len], false, prefix_name);
        }
        if self.count_only {
            if prefix_name {
                if let Some(name) = filename {
                    print(name);
                    print(":");
                }
            }
            print_u64(self.selected);
            print("\n");
        }
        self.selected > 0
    }
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut grep = Grep {
        pattern: [0u8; 256],
        pattern_len: 0,
        insensitive: false,
        invert: false,
        numbers: false,
        count_only: false,
        selected: 0,
        had_error: false,
    };
    let mut pattern: Option<&str> = None;
    let mut files: [&str; 32] = [""; 32];
    let mut file_count = 0usize;
    let mut flags_done = false;

    for index in 1..argc as usize {
        let Some(arg) = get_arg(argv, index) else {
            continue;
        };
        if pattern.is_none() && !flags_done && arg.starts_with('-') && arg.len() > 1 {
            if arg == "--" {
                flags_done = true;
                continue;
            }
            let mut bad = false;
            for &flag in &arg.as_bytes()[1..] {
                match flag {
                    b'i' => grep.insensitive = true,
                    b'v' => grep.invert = true,
                    b'n' => grep.numbers = true,
                    b'c' => grep.count_only = true,
                    _ => bad = true,
                }
            }
            if bad {
                eprint("grep: unknown option: ");
                eprint(arg);
                eprint("\nusage: grep [-inv c] pattern [file...]\n");
                exit(2);
            }
            continue;
        }
        if pattern.is_none() {
            pattern = Some(arg);
        } else if file_count < files.len() {
            files[file_count] = arg;
            file_count += 1;
        }
    }

    let Some(pattern) = pattern else {
        eprint("usage: grep [-i] [-v] [-n] [-c] pattern [file...]\n");
        exit(2);
    };
    if pattern.len() > grep.pattern.len() {
        eprint("grep: pattern too long\n");
        exit(2);
    }
    grep.pattern[..pattern.len()].copy_from_slice(pattern.as_bytes());
    grep.pattern_len = pattern.len();

    let mut any_selected = false;
    if file_count == 0 {
        any_selected = grep.search(0, None, false);
    } else {
        let prefix_name = file_count > 1 || grep.count_only;
        for &file in &files[..file_count] {
            grep.selected = 0;
            if file == "-" {
                if grep.search(0, None, prefix_name) {
                    any_selected = true;
                }
                continue;
            }
            let mut path_buf = [0u8; 256];
            let path = cpath(file, &mut path_buf);
            let fd = open_read(path);
            if fd < 0 {
                eprint("grep: ");
                eprint(file);
                eprint(": cannot open\n");
                grep.had_error = true;
                continue;
            }
            if grep.search(fd, Some(file), prefix_name) {
                any_selected = true;
            }
            close(fd);
        }
    }

    if grep.had_error {
        exit(2);
    }
    exit(if any_selected { 0 } else { 1 })
}
