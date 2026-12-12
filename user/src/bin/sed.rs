//! Native `sed` (zoldos-sed): stream editor subset.
//!
//! Subset by design (no regex engine in zoldrt): patterns and replacements
//! are literal strings.  Commands, separated by `;`: `s/pat/repl/[g]`,
//! `d` (delete) and `p` (print), each optionally preceded by a line-number
//! address.  In replacements, `&` expands to the matched text, `\&` is a
//! literal `&` and `\\` a literal backslash.  Flags: `-n` (suppress the
//! automatic print) and repeatable `-e script`; without `-e`, the first
//! non-flag argument is the script and the rest is the input file
//! (standard input when none, or `-`).
#![no_std]
#![no_main]

use zoldrt::*;

const MAX_CMDS: usize = 16;
const MAX_PART: usize = 256;
const MAX_LINE: usize = 4096;

#[derive(Clone, Copy)]
enum Cmd {
    Sub {
        addr: u32,
        pat: [u8; MAX_PART],
        pat_len: usize,
        repl: [u8; MAX_PART],
        repl_len: usize,
        global: bool,
        print_after: bool,
    },
    Delete {
        addr: u32,
    },
    Print {
        addr: u32,
    },
}

impl Cmd {
    fn addr(&self) -> u32 {
        match self {
            Cmd::Sub { addr, .. } | Cmd::Delete { addr } | Cmd::Print { addr } => *addr,
        }
    }
}

fn cpath<'a>(text: &str, buffer: &'a mut [u8; 256]) -> &'a [u8] {
    let count = text.len().min(buffer.len().saturating_sub(1));
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_separators(&mut self) {
        while matches!(self.peek(), Some(b';') | Some(b'\n') | Some(b' ') | Some(b'\t')) {
            self.pos += 1;
        }
    }

    /// Read until `delim` (honouring `\<delim>` as a literal delimiter).
    /// Returns length written, or None on overflow/unterminated input.
    fn read_part(&mut self, delim: u8, out: &mut [u8; MAX_PART]) -> Option<usize> {
        let mut len = 0usize;
        loop {
            let byte = self.peek()?;
            self.pos += 1;
            if byte == delim {
                return Some(len);
            }
            let byte = if byte == b'\\' {
                let next = self.peek()?;
                self.pos += 1;
                next
            } else {
                byte
            };
            if len >= out.len() {
                return None;
            }
            out[len] = byte;
            len += 1;
        }
    }

    fn parse(&mut self, cmds: &mut [Cmd], count: &mut usize) -> Result<(), ()> {
        loop {
            self.skip_separators();
            let Some(first) = self.peek() else {
                return Ok(());
            };
            // Optional numeric address.
            let mut addr: u32 = 0;
            if first.is_ascii_digit() {
                let mut value: u32 = 0;
                while let Some(b) = self.peek() {
                    if b.is_ascii_digit() {
                        value = value.wrapping_mul(10).wrapping_add((b - b'0') as u32);
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                addr = value;
                while matches!(self.peek(), Some(b' ') | Some(b'\t')) {
                    self.pos += 1;
                }
            }
            let Some(command) = self.peek() else {
                return Err(());
            };
            self.pos += 1;
            if *count >= cmds.len() {
                return Err(());
            }
            match command {
                b's' => {
                    let Some(delim) = self.peek() else {
                        return Err(());
                    };
                    if delim.is_ascii_alphanumeric() || delim == b'\\' {
                        return Err(());
                    }
                    self.pos += 1;
                    let mut pat = [0u8; MAX_PART];
                    let mut repl = [0u8; MAX_PART];
                    let pat_len = self.read_part(delim, &mut pat).ok_or(())?;
                    let repl_len = self.read_part(delim, &mut repl).ok_or(())?;
                    let mut global = false;
                    let mut print_after = false;
                    while let Some(flag) = self.peek() {
                        self.pos += 1;
                        match flag {
                            b'g' => global = true,
                            b'p' => print_after = true,
                            b';' | b'\n' => break,
                            _ => return Err(()),
                        }
                    }
                    cmds[*count] = Cmd::Sub {
                        addr,
                        pat,
                        pat_len,
                        repl,
                        repl_len,
                        global,
                        print_after,
                    };
                }
                b'd' => cmds[*count] = Cmd::Delete { addr },
                b'p' => cmds[*count] = Cmd::Print { addr },
                _ => return Err(()),
            }
            *count += 1;
        }
    }
}

/// Append `src` to `out[*len..]`; false when it would overflow.
fn append(out: &mut [u8], len: &mut usize, src: &[u8]) -> bool {
    if *len + src.len() > out.len() {
        return false;
    }
    out[*len..*len + src.len()].copy_from_slice(src);
    *len += src.len();
    true
}

fn substitute(cmd: &Cmd, line: &mut [u8; MAX_LINE], scratch: &mut [u8; MAX_LINE]) -> Result<usize, ()> {
    let Cmd::Sub {
        pat,
        pat_len,
        repl,
        repl_len,
        global,
        ..
    } = cmd
    else {
        return Err(());
    };
    let pat = &pat[..*pat_len];
    let repl = &repl[..*repl_len];
    let current_len = {
        // The caller keeps the authoritative length in a parallel slot by
        // storing a sentinel: line content never contains the marker byte
        // 0xFF as data from our reader (input is text).  We instead take
        // the length from the trailing NUL scan done by the caller.
        line.iter().position(|&b| b == 0).unwrap_or(MAX_LINE)
    };
    if pat.is_empty() {
        return Ok(current_len);
    }
    let mut out_len = 0usize;
    let mut index = 0usize;
    let mut replaced_any = false;
    while index < current_len {
        if index + pat.len() <= current_len
            && &line[index..index + pat.len()] == pat
            && (*global || !replaced_any)
        {
            // Expand the replacement, with `&` = the matched text.
            let mut r = 0usize;
            while r < repl.len() {
                if repl[r] == b'&' {
                    if !append(scratch, &mut out_len, pat) {
                        return Err(());
                    }
                    r += 1;
                } else if repl[r] == b'\\' && r + 1 < repl.len() && repl[r + 1] == b'&' {
                    if !append(scratch, &mut out_len, b"&") {
                        return Err(());
                    }
                    r += 2;
                } else if repl[r] == b'\\' && r + 1 < repl.len() && repl[r + 1] == b'\\' {
                    if !append(scratch, &mut out_len, b"\\") {
                        return Err(());
                    }
                    r += 2;
                } else {
                    if !append(scratch, &mut out_len, &repl[r..r + 1]) {
                        return Err(());
                    }
                    r += 1;
                }
            }
            index += pat.len();
            replaced_any = true;
        } else {
            if !append(scratch, &mut out_len, &line[index..index + 1]) {
                return Err(());
            }
            index += 1;
        }
    }
    line[..out_len].copy_from_slice(&scratch[..out_len]);
    if out_len < MAX_LINE {
        line[out_len] = 0;
    }
    Ok(out_len)
}

fn print_line(line: &[u8; MAX_LINE], len: usize) {
    write_all(1, &line[..len]);
    print("\n");
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut suppress = false;
    let mut scripts: [&str; 8] = [""; 8];
    let mut script_count = 0usize;
    let mut file: Option<&str> = None;

    let mut index = 1usize;
    while index < argc as usize {
        let Some(arg) = get_arg(argv, index) else {
            index += 1;
            continue;
        };
        index += 1;
        if script_count == 0 && file.is_none() && arg == "-n" {
            suppress = true;
            continue;
        }
        if arg == "-e" && file.is_none() {
            let Some(script) = get_arg(argv, index) else {
                eprint("sed: -e needs a script argument\n");
                exit(2);
            };
            index += 1;
            if script_count < scripts.len() {
                scripts[script_count] = script;
                script_count += 1;
            }
            continue;
        }
        if script_count == 0 && file.is_none() {
            // First non-flag argument is the script.
            scripts[0] = arg;
            script_count = 1;
            continue;
        }
        if file.is_some() {
            eprint("sed: unexpected extra operand\n");
            exit(2);
        }
        file = Some(arg);
    }
    if script_count == 0 {
        eprint("usage: sed [-n] [-e script] [file]\n");
        exit(2);
    }

    let mut cmds = [Cmd::Delete { addr: 0 }; MAX_CMDS];
    let mut cmd_count = 0usize;
    for &script in &scripts[..script_count] {
        let mut parser = Parser {
            bytes: script.as_bytes(),
            pos: 0,
        };
        if parser.parse(&mut cmds, &mut cmd_count).is_err() {
            eprint("sed: invalid script: ");
            eprint(script);
            eprint("\n");
            exit(2);
        }
    }

    let mut input: i64 = 0;
    let mut path_buf = [0u8; 256];
    if let Some(name) = file {
        if name != "-" {
            let path = cpath(name, &mut path_buf);
            input = open_read(path);
            if input < 0 {
                eprint("sed: cannot open ");
                eprint(name);
                eprint("\n");
                exit(1);
            }
        }
    }

    let mut line = [0u8; MAX_LINE];
    let mut work = [0u8; MAX_LINE];
    let mut scratch = [0u8; MAX_LINE];
    let process = |work: &mut [u8; MAX_LINE],
                     has_newline: bool,
                     line_no: u32,
                     scratch: &mut [u8; MAX_LINE]|
     -> Result<(), ()> {
        let mut current = work.iter().position(|&b| b == 0).unwrap_or(MAX_LINE);
        if has_newline && current > 0 && work[current - 1] == b'\n' {
            current -= 1;
            work[current] = 0;
        }
        let mut deleted = false;
        for cmd in &cmds[..cmd_count] {
            let addr = cmd.addr();
            if addr != 0 && addr != line_no {
                continue;
            }
            match cmd {
                Cmd::Sub { print_after, .. } => {
                    current = substitute(cmd, work, scratch)?;
                    if *print_after {
                        print_line(work, current);
                    }
                }
                Cmd::Delete { .. } => {
                    deleted = true;
                    break;
                }
                Cmd::Print { .. } => {
                    print_line(work, current);
                }
            }
        }
        if !deleted && !suppress {
            print_line(work, current);
        }
        Ok(())
    };

    let mut len = 0usize;
    let mut line_no: u32 = 0;
    let mut failed = false;
    let mut chunk = [0u8; 1024];
    loop {
        let read = read_fd(input, &mut chunk);
        if read <= 0 {
            break;
        }
        for &byte in &chunk[..read as usize] {
            if len < line.len() {
                line[len] = byte;
                len += 1;
            }
            let complete = byte == b'\n' || len == line.len();
            if complete {
                line_no += 1;
                work[..len].copy_from_slice(&line[..len]);
                if len < work.len() {
                    work[len] = 0;
                }
                if process(&mut work, byte == b'\n', line_no, &mut scratch).is_err() {
                    failed = true;
                }
                len = 0;
            }
            if failed {
                break;
            }
        }
        if failed {
            eprint("sed: line too long\n");
            break;
        }
    }
    if !failed && len > 0 {
        line_no += 1;
        work[..len].copy_from_slice(&line[..len]);
        if len < work.len() {
            work[len] = 0;
        }
        if process(&mut work, false, line_no, &mut scratch).is_err() {
            failed = true;
        }
    }
    if input != 0 {
        close(input);
    }
    exit(if failed { 1 } else { 0 })
}
