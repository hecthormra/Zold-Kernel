//! Native `ksh` — the ZoldOS shell.
//!
//! A small POSIX-flavoured shell written directly on the Linux syscall ABI
//! through `zoldrt`.  It intentionally uses no allocator: scripts are read
//! line by line into fixed buffers, lexed into a fixed token table and
//! interpreted by a recursive-descent parser that expands words at execution
//! time (so loop variables and function arguments behave correctly).
//!
//! Supported: quoting and `$` expansion (including `${name:-def}`, prefix /
//! suffix removal and `$?`/`$#`/`$@`), comments, `;`, `&&`, `||`, `!`
//! pipelines, `<`/`>`/`>>`/`>&fd` redirection, simple glob expansion,
//! assignments and temporary assignments, `if`/`while`/`until`/`for`/`case`,
//! brace groups, subshells `( ... )`, function definitions, `.`/`source`,
//! `eval`, `exec`, a `run` alias, and the builtins documented by `help`.
//! Job control, command substitution and arithmetic expansion are not
//! implemented; background `&` runs synchronously.

#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

use zoldrt::*;

const MAX_WORD: usize = 96;
const MAX_TOKENS: usize = 1024;
const MAX_COMMAND: usize = 16384;
const MAX_LINE: usize = 512;
const MAX_ARGS: usize = 64;
const MAX_VARS: usize = 64;
const MAX_PARAMS: usize = 16;
const MAX_FUNCTIONS: usize = 8;
const MAX_STAGES: usize = 8;
const MAX_REDIRECTS: usize = 4;
const MAX_ASSIGNMENTS: usize = 8;
const MAX_SOURCE_DEPTH: u8 = 2;
const MAX_CALL_DEPTH: u8 = 8;

// ---------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Word,
    Sep,
    Pipe,
    AndIf,
    OrIf,
    Amp,
    Less,
    Great,
    DGreat,
    DoubleSemi,
    LParen,
    RParen,
    IoNumber,
}

#[derive(Clone, Copy)]
struct Token {
    kind: TokenKind,
    len: u8,
    fd: u8,
    buf: [u8; MAX_WORD],
}

impl Token {
    const EMPTY: Token = Token {
        kind: TokenKind::Word,
        len: 0,
        fd: 0,
        buf: [0; MAX_WORD],
    };

    fn text(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len as usize]).unwrap_or("")
    }

    fn is_word(&self, word: &str) -> bool {
        self.kind == TokenKind::Word && self.text() == word
    }
}

fn push_token(out: &mut [Token], count: &mut usize, token: Token) -> bool {
    if *count < out.len() {
        out[*count] = token;
        *count += 1;
        true
    } else {
        false
    }
}

/// Append a token during lexing; on overflow, report it once and stop the
/// lexer instead of silently truncating the block (which used to surface
/// later as a misleading "if without fi").
macro_rules! emit_token {
    ($out:expr, $count:expr, $token:expr) => {
        if !push_token($out, $count, $token) {
            eprint("ksh: too many tokens in one command block (limit ");
            eprint("1024");
            eprint("); refusing to parse a truncated block\n");
            return usize::MAX;
        }
    };
}

fn token_append(token: &mut Token, byte: u8) {
    let len = token.len as usize;
    if len < MAX_WORD - 1 {
        token.buf[len] = byte;
        token.len = (len + 1) as u8;
    }
}

fn lex(input: &[u8], out: &mut [Token]) -> usize {
    let mut count = 0usize;
    let mut i = 0usize;
    while i < input.len() && count < out.len() {
        let b = input[i];
        if b == b'\n' {
            emit_token!(out, &mut count, Token { kind: TokenKind::Sep, ..Token::EMPTY });
            i += 1;
            continue;
        }
        if b == b' ' || b == b'\t' || b == b'\r' {
            i += 1;
            continue;
        }
        if b == b'#' {
            while i < input.len() && input[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b';' {
            if i + 1 < input.len() && input[i + 1] == b';' {
                emit_token!(out, &mut count, Token { kind: TokenKind::DoubleSemi, ..Token::EMPTY });
                i += 2;
            } else {
                emit_token!(out, &mut count, Token { kind: TokenKind::Sep, ..Token::EMPTY });
                i += 1;
            }
            continue;
        }
        if b == b'|' {
            if i + 1 < input.len() && input[i + 1] == b'|' {
                emit_token!(out, &mut count, Token { kind: TokenKind::OrIf, ..Token::EMPTY });
                i += 2;
            } else {
                emit_token!(out, &mut count, Token { kind: TokenKind::Pipe, ..Token::EMPTY });
                i += 1;
            }
            continue;
        }
        if b == b'&' {
            if i + 1 < input.len() && input[i + 1] == b'&' {
                emit_token!(out, &mut count, Token { kind: TokenKind::AndIf, ..Token::EMPTY });
                i += 2;
            } else {
                emit_token!(out, &mut count, Token { kind: TokenKind::Amp, ..Token::EMPTY });
                i += 1;
            }
            continue;
        }
        if b == b'<' {
            emit_token!(out, &mut count, Token { kind: TokenKind::Less, ..Token::EMPTY });
            i += 1;
            continue;
        }
        if b == b'>' {
            if i + 1 < input.len() && input[i + 1] == b'>' {
                emit_token!(out, &mut count, Token { kind: TokenKind::DGreat, ..Token::EMPTY });
                i += 2;
            } else {
                emit_token!(out, &mut count, Token { kind: TokenKind::Great, ..Token::EMPTY });
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            emit_token!(out, &mut count, Token { kind: TokenKind::LParen, ..Token::EMPTY });
            i += 1;
            continue;
        }
        if b == b')' {
            emit_token!(out, &mut count, Token { kind: TokenKind::RParen, ..Token::EMPTY });
            i += 1;
            continue;
        }
        if b.is_ascii_digit() {
            let mut j = i;
            while j < input.len() && input[j].is_ascii_digit() {
                let _ = j;
                j += 1;
            }
            if j < input.len() && (input[j] == b'<' || input[j] == b'>') {
                let mut fd: u16 = 0;
                for &d in &input[i..j] {
                    fd = fd.saturating_mul(10).saturating_add((d - b'0') as u16);
                }
                emit_token!(out, &mut count, Token { kind: TokenKind::IoNumber, fd: fd.min(255) as u8, ..Token::EMPTY });
                i = j;
                continue;
            }
        }

        // One word, honouring quotes, escapes, `` `...` `` and $(...) spans.
        let mut token = Token::EMPTY;
        let mut state = 0u8; // 0 normal, 1 single, 2 double
        while i < input.len() {
            let c = input[i];
            if state != 1 && c == b'$' && i + 1 < input.len() && input[i + 1] == b'(' {
                token_append(&mut token, b'$');
                token_append(&mut token, b'(');
                i += 2;
                let mut depth = 1i32;
                while i < input.len() && depth > 0 {
                    let d = input[i];
                    token_append(&mut token, d);
                    i += 1;
                    if d == b'(' {
                        depth += 1;
                    } else if d == b')' {
                        depth -= 1;
                    }
                }
                continue;
            }
            if state != 1 && c == b'`' {
                token_append(&mut token, c);
                i += 1;
                while i < input.len() {
                    let d = input[i];
                    token_append(&mut token, d);
                    i += 1;
                    if d == b'`' {
                        break;
                    }
                }
                continue;
            }
            if state == 1 {
                token_append(&mut token, c);
                i += 1;
                if c == b'\'' {
                    state = 0;
                }
                continue;
            }
            if state == 2 {
                if c == b'\\' && i + 1 < input.len() {
                    token_append(&mut token, c);
                    token_append(&mut token, input[i + 1]);
                    i += 2;
                    continue;
                }
                token_append(&mut token, c);
                i += 1;
                if c == b'"' {
                    state = 0;
                }
                continue;
            }
            // Normal state.
            if c == b' '
                || c == b'\t'
                || c == b'\r'
                || c == b'\n'
                || c == b';'
                || c == b'|'
                || c == b'&'
                || c == b'<'
                || c == b'>'
                || c == b'('
                || c == b')'
            {
                break;
            }
            if c == b'\\' {
                token_append(&mut token, c);
                i += 1;
                if i < input.len() {
                    token_append(&mut token, input[i]);
                    i += 1;
                }
                continue;
            }
            if c == b'\'' {
                token_append(&mut token, c);
                state = 1;
                i += 1;
                continue;
            }
            if c == b'"' {
                token_append(&mut token, c);
                state = 2;
                i += 1;
                continue;
            }
            token_append(&mut token, c);
            i += 1;
        }
        emit_token!(out, &mut count, token);
    }
    count
}

// ---------------------------------------------------------------------------
// Small byte-string helpers
// ---------------------------------------------------------------------------

fn bytes_to_str(bytes: &[u8]) -> &str {
    core::str::from_utf8(bytes).unwrap_or("")
}

fn append_byte(out: &mut [u8], len: &mut usize, byte: u8) {
    if *len < out.len() {
        out[*len] = byte;
        *len += 1;
    }
}

fn append_bytes(out: &mut [u8], len: &mut usize, bytes: &[u8]) {
    for &b in bytes {
        append_byte(out, len, b);
    }
}

fn append_str(out: &mut [u8], len: &mut usize, text: &str) {
    append_bytes(out, len, text.as_bytes());
}

fn append_decimal(out: &mut [u8], len: &mut usize, value: i64) {
    if value < 0 {
        append_byte(out, len, b'-');
    }
    let mut magnitude = value.unsigned_abs();
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    loop {
        digits[count] = b'0' + (magnitude % 10) as u8;
        count += 1;
        magnitude /= 10;
        if magnitude == 0 {
            break;
        }
    }
    while count > 0 {
        count -= 1;
        append_byte(out, len, digits[count]);
    }
}

fn parse_i64(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut index = 0usize;
    let mut neg = false;
    if bytes[0] == b'-' || bytes[0] == b'+' {
        neg = bytes[0] == b'-';
        index = 1;
        if bytes.len() == 1 {
            return None;
        }
    }
    let mut value: i64 = 0;
    while index < bytes.len() {
        let b = bytes[index];
        if !b.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add((b - b'0') as i64)?;
        index += 1;
    }
    Some(if neg { -value } else { value })
}

fn is_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn valid_name(bytes: &[u8]) -> bool {
    !bytes.is_empty() && is_name_start(bytes[0]) && bytes[1..].iter().all(|&b| is_name_char(b))
}

fn starts_with(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.len() >= prefix.len() && &bytes[..prefix.len()] == prefix
}

fn nul_path<'a>(text: &str, buffer: &'a mut [u8; 256]) -> &'a [u8] {
    let count = text.len().min(buffer.len() - 1);
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

fn nul_bytes<'a>(bytes: &[u8], buffer: &'a mut [u8; 256]) -> &'a [u8] {
    let count = bytes.len().min(buffer.len() - 1);
    buffer[..count].copy_from_slice(&bytes[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

// ---------------------------------------------------------------------------
// Argument lists (fixed storage)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Args {
    entries: [[u8; 128]; MAX_ARGS],
    lens: [u8; MAX_ARGS],
    count: u8,
}

impl Args {
    fn new() -> Self {
        Self { entries: [[0; 128]; MAX_ARGS], lens: [0; MAX_ARGS], count: 0 }
    }

    fn len(&self) -> usize {
        self.count as usize
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        if self.len() >= MAX_ARGS {
            return;
        }
        let index = self.len();
        let count = bytes.len().min(127);
        self.entries[index][..count].copy_from_slice(&bytes[..count]);
        self.entries[index][count] = 0;
        self.lens[index] = count as u8;
        self.count += 1;
    }

    fn push_str(&mut self, text: &str) {
        self.push_bytes(text.as_bytes());
    }

    fn text(&self, index: usize) -> &str {
        if index >= self.len() {
            return "";
        }
        bytes_to_str(&self.entries[index][..self.lens[index] as usize])
    }

    fn bytes(&self, index: usize) -> &[u8] {
        if index >= self.len() {
            return &[];
        }
        &self.entries[index][..self.lens[index] as usize]
    }

    fn shift_left(&mut self) {
        if self.len() == 0 {
            return;
        }
        for index in 0..self.len() - 1 {
            self.entries[index] = self.entries[index + 1];
            self.lens[index] = self.lens[index + 1];
        }
        self.count -= 1;
    }
}

// ---------------------------------------------------------------------------
// Shell state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct FunctionDef {
    name: [u8; 32],
    len: u8,
    start: u16,
    end: u16,
}

impl FunctionDef {
    const EMPTY: FunctionDef = FunctionDef { name: [0; 32], len: 0, start: 0, end: 0 };
}

struct Shell {
    vars: [[u8; 128]; MAX_VARS],
    var_lens: [u8; MAX_VARS],
    var_exported: [bool; MAX_VARS],
    var_count: u8,
    params: [[u8; 128]; MAX_PARAMS],
    param_lens: [u8; MAX_PARAMS],
    param_count: u8,
    program: [u8; 128],
    program_len: u8,
    functions: [FunctionDef; MAX_FUNCTIONS],
    function_count: u8,
    last_status: i32,
    should_exit: bool,
    exit_status: i32,
    return_flag: bool,
    return_status: i32,
    break_flag: bool,
    continue_flag: bool,
    loop_depth: u8,
    call_depth: u8,
    source_depth: u8,
}

impl Shell {
    fn new() -> Self {
        Self {
            vars: [[0; 128]; MAX_VARS],
            var_lens: [0; MAX_VARS],
            var_exported: [false; MAX_VARS],
            var_count: 0,
            params: [[0; 128]; MAX_PARAMS],
            param_lens: [0; MAX_PARAMS],
            param_count: 0,
            program: [0; 128],
            program_len: 0,
            functions: [FunctionDef::EMPTY; MAX_FUNCTIONS],
            function_count: 0,
            last_status: 0,
            should_exit: false,
            exit_status: 0,
            return_flag: false,
            return_status: 0,
            break_flag: false,
            continue_flag: false,
            loop_depth: 0,
            call_depth: 0,
            source_depth: 0,
        }
    }

    fn program_text(&self) -> &str {
        bytes_to_str(&self.program[..self.program_len as usize])
    }

    fn set_program(&mut self, text: &str) {
        let count = text.len().min(127);
        self.program[..count].copy_from_slice(&text.as_bytes()[..count]);
        self.program[count] = 0;
        self.program_len = count as u8;
    }

    fn var_index(&self, name: &str) -> Option<usize> {
        for index in 0..self.var_count as usize {
            let entry = &self.vars[index][..self.var_lens[index] as usize];
            if let Some(eq) = entry.iter().position(|&b| b == b'=') {
                if bytes_to_str(&entry[..eq]) == name {
                    return Some(index);
                }
            }
        }
        None
    }

    fn get_var(&self, name: &str) -> Option<&str> {
        let index = self.var_index(name)?;
        let entry = &self.vars[index][..self.var_lens[index] as usize];
        let eq = entry.iter().position(|&b| b == b'=')?;
        Some(bytes_to_str(&entry[eq + 1..]))
    }

    /// Shell flavor: 0 = ksh, 1 = kzsh, 2 = kash.  Set via the exported
    /// `SHELL_FLAVOR` variable by the launcher wrappers (`kash`/`kzsh`).
    fn flavor(&self) -> u8 {
        match self.get_var("SHELL_FLAVOR") {
            Some("kzsh") => 1,
            Some("kash") => 2,
            _ => 0,
        }
    }

    fn set_var(&mut self, name: &str, value: &str) {
        if !valid_name(name.as_bytes()) {
            return;
        }
        let mut entry = [0u8; 128];
        let mut len = 0usize;
        append_str(&mut entry, &mut len, name);
        append_byte(&mut entry, &mut len, b'=');
        append_str(&mut entry, &mut len, value);
        self.set_var_entry(&entry[..len], false);
    }

    fn set_var_exported(&mut self, name: &str, value: &str) {
        if !valid_name(name.as_bytes()) {
            return;
        }
        let mut entry = [0u8; 128];
        let mut len = 0usize;
        append_str(&mut entry, &mut len, name);
        append_byte(&mut entry, &mut len, b'=');
        append_str(&mut entry, &mut len, value);
        self.set_var_entry(&entry[..len], true);
    }

    fn set_var_entry(&mut self, entry: &[u8], exported: bool) {
        // Overflow of the variable table is reported by the caller-facing
        // wrappers below (and once per environment import), not here.
        let _ = self.set_var_entry_inner(entry, exported, true);
    }

    /// Returns false when the table is full and the variable was dropped.
    fn set_var_entry_inner(&mut self, entry: &[u8], exported: bool, warn: bool) -> bool {
        let Some(eq) = entry.iter().position(|&b| b == b'=') else {
            return false;
        };
        let name = bytes_to_str(&entry[..eq]);
        if !valid_name(name.as_bytes()) {
            return false;
        }
        let stored = entry.len().min(127);
        if let Some(index) = self.var_index(name) {
            self.vars[index] = [0; 128];
            self.vars[index][..stored].copy_from_slice(&entry[..stored]);
            self.var_lens[index] = stored as u8;
            self.var_exported[index] = exported;
            return true;
        }
        if (self.var_count as usize) < MAX_VARS {
            let index = self.var_count as usize;
            self.vars[index] = [0; 128];
            self.vars[index][..stored].copy_from_slice(&entry[..stored]);
            self.var_lens[index] = stored as u8;
            self.var_exported[index] = exported;
            self.var_count += 1;
            true
        } else {
            // Never drop a variable silently: an inherited environment with
            // more entries than the table holds (common on dev machines)
            // used to lose variables with no warning at all.
            if warn {
                eprint("ksh: warning: too many shell variables (limit 64), ignoring '");
                eprint(name);
                eprint("'\n");
            }
            false
        }
    }

    fn set_var_from_entry(&mut self, entry: &str) {
        self.set_var_entry(entry.as_bytes(), false);
    }

    fn set_var_from_entry_exported(&mut self, entry: &str) {
        self.set_var_entry(entry.as_bytes(), true);
    }

    fn unset_var(&mut self, name: &str) {
        let Some(index) = self.var_index(name) else {
            return;
        };
        for i in index..(self.var_count as usize - 1) {
            self.vars[i] = self.vars[i + 1];
            self.var_lens[i] = self.var_lens[i + 1];
            self.var_exported[i] = self.var_exported[i + 1];
        }
        self.var_count -= 1;
    }

    fn set_params_from_args(&mut self, args: &Args, skip: usize) {
        self.param_count = 0;
        for index in skip..args.len() {
            if (self.param_count as usize) >= MAX_PARAMS {
                break;
            }
            let at = self.param_count as usize;
            let bytes = args.bytes(index);
            self.params[at] = [0; 128];
            self.params[at][..bytes.len()].copy_from_slice(bytes);
            self.param_lens[at] = bytes.len() as u8;
            self.param_count += 1;
        }
    }

    fn set_params_from_argv(&mut self, argc: u64, argv: *const *const u8, start: usize) {
        self.param_count = 0;
        let mut index = start;
        while (index as u64) < argc && (self.param_count as usize) < MAX_PARAMS {
            let Some(text) = get_arg(argv, index) else {
                break;
            };
            let at = self.param_count as usize;
            let count = text.len().min(127);
            self.params[at] = [0; 128];
            self.params[at][..count].copy_from_slice(&text.as_bytes()[..count]);
            self.param_lens[at] = count as u8;
            self.param_count += 1;
            index += 1;
        }
    }

    fn find_function(&self, name: &str) -> Option<FunctionDef> {
        for def in &self.functions[..self.function_count as usize] {
            if bytes_to_str(&def.name[..def.len as usize]) == name {
                return Some(*def);
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Pattern matching and expansion
// ---------------------------------------------------------------------------

fn fnmatch(pattern: &[u8], text: &[u8]) -> bool {
    fnmatch_at(pattern, 0, text, 0)
}

fn fnmatch_at(pattern: &[u8], mut p: usize, text: &[u8], mut t: usize) -> bool {
    while p < pattern.len() {
        match pattern[p] {
            b'*' => {
                while p < pattern.len() && pattern[p] == b'*' {
                    p += 1;
                }
                if p == pattern.len() {
                    return true;
                }
                let mut skip = t;
                loop {
                    if fnmatch_at(pattern, p, text, skip) {
                        return true;
                    }
                    if skip >= text.len() {
                        return false;
                    }
                    skip += 1;
                }
            }
            b'?' => {
                if t >= text.len() {
                    return false;
                }
                p += 1;
                t += 1;
            }
            b'[' => {
                if t >= text.len() {
                    return false;
                }
                let mut j = p + 1;
                let mut neg = false;
                if j < pattern.len() && (pattern[j] == b'!' || pattern[j] == b'^') {
                    neg = true;
                    j += 1;
                }
                let mut matched = false;
                let mut first = true;
                let mut closed = false;
                while j < pattern.len() {
                    if pattern[j] == b']' && !first {
                        closed = true;
                        break;
                    }
                    first = false;
                    if j + 2 < pattern.len() && pattern[j + 1] == b'-' && pattern[j + 2] != b']' {
                        if pattern[j] <= text[t] && text[t] <= pattern[j + 2] {
                            matched = true;
                        }
                        j += 3;
                    } else {
                        if pattern[j] == text[t] {
                            matched = true;
                        }
                        j += 1;
                    }
                }
                if !closed {
                    if text[t] != b'[' {
                        return false;
                    }
                    p += 1;
                    t += 1;
                    continue;
                }
                if matched == neg {
                    return false;
                }
                p = j + 1;
                t += 1;
            }
            b'\\' if p + 1 < pattern.len() => {
                if t >= text.len() || text[t] != pattern[p + 1] {
                    return false;
                }
                p += 2;
                t += 1;
            }
            c => {
                if t >= text.len() || text[t] != c {
                    return false;
                }
                p += 1;
                t += 1;
            }
        }
    }
    t == text.len()
}

fn append_param(shell: &Shell, name: &[u8], out: &mut [u8], len: &mut usize) -> bool {
    if name == b"?" {
        append_decimal(out, len, shell.last_status as i64);
        return true;
    }
    if name == b"#" {
        append_decimal(out, len, shell.param_count as i64);
        return true;
    }
    if name == b"$" {
        append_decimal(out, len, getpid());
        return true;
    }
    if name == b"-" {
        return true;
    }
    if name == b"@" || name == b"*" {
        for index in 0..shell.param_count as usize {
            if index > 0 {
                append_byte(out, len, b' ');
            }
            append_bytes(out, len, &shell.params[index][..shell.param_lens[index] as usize]);
        }
        return true;
    }
    if !name.is_empty() && name.iter().all(|b| b.is_ascii_digit()) {
        let mut number = 0usize;
        for &b in name {
            number = number.saturating_mul(10).saturating_add((b - b'0') as usize);
        }
        if number == 0 {
            append_str(out, len, shell.program_text());
            return true;
        }
        if number <= shell.param_count as usize {
            let slot = number - 1;
            append_bytes(out, len, &shell.params[slot][..shell.param_lens[slot] as usize]);
            return true;
        }
        return false;
    }
    if valid_name(name) {
        if let Some(value) = shell.get_var(bytes_to_str(name)) {
            append_str(out, len, value);
            return true;
        }
    }
    false
}

fn param_snapshot(shell: &Shell, name: &[u8], out: &mut [u8; 128]) -> (usize, bool) {
    let mut len = 0usize;
    let exists = append_param(shell, name, out, &mut len);
    (len, exists)
}

fn remove_prefix(value: &[u8], pattern: &[u8], longest: bool, out: &mut [u8], len: &mut usize) {
    if longest {
        let mut end = value.len();
        loop {
            if fnmatch(pattern, &value[..end]) {
                append_bytes(out, len, &value[end..]);
                return;
            }
            if end == 0 {
                break;
            }
            end -= 1;
        }
    } else {
        for end in 0..=value.len() {
            if fnmatch(pattern, &value[..end]) {
                append_bytes(out, len, &value[end..]);
                return;
            }
        }
    }
    append_bytes(out, len, value);
}

fn remove_suffix(value: &[u8], pattern: &[u8], longest: bool, out: &mut [u8], len: &mut usize) {
    if longest {
        let mut start = 0usize;
        loop {
            if fnmatch(pattern, &value[start..]) {
                append_bytes(out, len, &value[..start]);
                return;
            }
            if start >= value.len() {
                break;
            }
            start += 1;
        }
    } else {
        let mut start = value.len();
        loop {
            if fnmatch(pattern, &value[start..]) {
                append_bytes(out, len, &value[..start]);
                return;
            }
            if start == 0 {
                break;
            }
            start -= 1;
        }
    }
    append_bytes(out, len, value);
}

fn expand_braced(
    shell: &Shell,
    inner: &[u8],
    out: &mut [u8],
    len: &mut usize,
    had_glob: &mut bool,
) -> bool {
    if inner.is_empty() {
        return false;
    }
    if inner[0] == b'#' && inner.len() > 1 && valid_name(&inner[1..]) {
        let mut buffer = [0u8; 128];
        let (value_len, _) = param_snapshot(shell, &inner[1..], &mut buffer);
        append_decimal(out, len, value_len as i64);
        return true;
    }
    let mut name_end = 0usize;
    if inner[0].is_ascii_digit() {
        while name_end < inner.len() && inner[name_end].is_ascii_digit() {
            name_end += 1;
        }
    } else if is_name_start(inner[0]) {
        while name_end < inner.len() && is_name_char(inner[name_end]) {
            name_end += 1;
        }
    } else if matches!(inner[0], b'?' | b'#' | b'$' | b'-' | b'@' | b'*') {
        name_end = 1;
    } else {
        return false;
    }
    let name = &inner[..name_end];
    let rest = &inner[name_end..];
    if rest.is_empty() {
        append_param(shell, name, out, len);
        return true;
    }

    let mut value = [0u8; 128];
    let (value_len, exists) = param_snapshot(shell, name, &mut value);
    let value = &value[..value_len];

    if starts_with(rest, b":-") || starts_with(rest, b"-") {
        let (word, colon) = if rest[0] == b':' {
            (&rest[2..], true)
        } else {
            (&rest[1..], false)
        };
        if !exists || (colon && value_len == 0) {
            return expand_fragment(shell, word, out, len, had_glob);
        }
        append_bytes(out, len, value);
        return true;
    }
    if starts_with(rest, b":+") || starts_with(rest, b"+") {
        let (word, colon) = if rest[0] == b':' {
            (&rest[2..], true)
        } else {
            (&rest[1..], false)
        };
        if exists && (!colon || value_len > 0) {
            return expand_fragment(shell, word, out, len, had_glob);
        }
        return true;
    }
    if starts_with(rest, b"##") || starts_with(rest, b"#") {
        let longest = rest.len() > 1 && rest[1] == b'#';
        let pattern_raw = if longest { &rest[2..] } else { &rest[1..] };
        let mut pattern = [0u8; 128];
        let mut plen = 0usize;
        let mut dummy = false;
        if !expand_fragment(shell, pattern_raw, &mut pattern, &mut plen, &mut dummy) {
            return false;
        }
        remove_prefix(value, &pattern[..plen], longest, out, len);
        return true;
    }
    if starts_with(rest, b"%%") || starts_with(rest, b"%") {
        let longest = rest.len() > 1 && rest[1] == b'%';
        let pattern_raw = if longest { &rest[2..] } else { &rest[1..] };
        let mut pattern = [0u8; 128];
        let mut plen = 0usize;
        let mut dummy = false;
        if !expand_fragment(shell, pattern_raw, &mut pattern, &mut plen, &mut dummy) {
            return false;
        }
        remove_suffix(value, &pattern[..plen], longest, out, len);
        return true;
    }
    false
}

fn expand_dollar(
    shell: &Shell,
    raw: &[u8],
    index: &mut usize,
    out: &mut [u8],
    len: &mut usize,
    had_glob: &mut bool,
) -> bool {
    let start = *index;
    if start + 1 >= raw.len() {
        append_byte(out, len, b'$');
        *index += 1;
        return true;
    }
    let next = raw[start + 1];
    if next == b'(' {
        // Command substitution is intentionally unsupported: skip the span
        // and report failure so the command is not executed half-expanded.
        let mut depth = 0i32;
        let mut j = start + 1;
        while j < raw.len() {
            if raw[j] == b'(' {
                depth += 1;
            } else if raw[j] == b')' {
                depth -= 1;
                if depth == 0 {
                    j += 1;
                    break;
                }
            }
            j += 1;
        }
        *index = j;
        return false;
    }
    if next == b'{' {
        let mut depth = 1i32;
        let mut j = start + 2;
        while j < raw.len() {
            if raw[j] == b'{' {
                depth += 1;
            } else if raw[j] == b'}' {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            j += 1;
        }
        if j >= raw.len() {
            return false;
        }
        let ok = expand_braced(shell, &raw[start + 2..j], out, len, had_glob);
        *index = j + 1;
        return ok;
    }
    if is_name_start(next) {
        let mut j = start + 1;
        while j < raw.len() && is_name_char(raw[j]) {
            j += 1;
        }
        append_param(shell, &raw[start + 1..j], out, len);
        *index = j;
        return true;
    }
    if next.is_ascii_digit() || matches!(next, b'?' | b'#' | b'$' | b'-' | b'@' | b'*') {
        append_param(shell, &raw[start + 1..start + 2], out, len);
        *index = start + 2;
        return true;
    }
    append_byte(out, len, b'$');
    *index = start + 1;
    true
}

fn expand_fragment(
    shell: &Shell,
    raw: &[u8],
    out: &mut [u8],
    len: &mut usize,
    had_glob: &mut bool,
) -> bool {
    let mut index = 0usize;
    let mut state = 0u8;
    if *len == 0 && !raw.is_empty() && raw[0] == b'~' && (raw.len() == 1 || raw[1] == b'/') {
        if let Some(home) = shell.get_var("HOME") {
            append_str(out, len, home);
        }
        index = 1;
    }
    while index < raw.len() {
        let c = raw[index];
        if state == 1 {
            if c == b'\'' {
                state = 0;
            } else {
                append_byte(out, len, c);
            }
            index += 1;
            continue;
        }
        if state == 2 {
            if c == b'"' {
                state = 0;
                index += 1;
                continue;
            }
            if c == b'\\'
                && index + 1 < raw.len()
                && matches!(raw[index + 1], b'$' | b'"' | b'\\' | b'`' | b'\n')
            {
                if raw[index + 1] != b'\n' {
                    append_byte(out, len, raw[index + 1]);
                }
                index += 2;
                continue;
            }
            if c == b'$' {
                if !expand_dollar(shell, raw, &mut index, out, len, had_glob) {
                    return false;
                }
                continue;
            }
            if c == b'`' {
                return false;
            }
            append_byte(out, len, c);
            index += 1;
            continue;
        }
        if c == b'\'' {
            state = 1;
            index += 1;
            continue;
        }
        if c == b'"' {
            state = 2;
            index += 1;
            continue;
        }
        if c == b'\\' {
            if index + 1 < raw.len() {
                if raw[index + 1] != b'\n' {
                    append_byte(out, len, raw[index + 1]);
                }
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if c == b'$' {
            if !expand_dollar(shell, raw, &mut index, out, len, had_glob) {
                return false;
            }
            continue;
        }
        if c == b'`' {
            return false;
        }
        if c == b'*' || c == b'?' || c == b'[' {
            *had_glob = true;
        }
        append_byte(out, len, c);
        index += 1;
    }
    state == 0
}

fn glob_expand(expanded: &[u8], args: &mut Args) -> usize {
    // Expand one path component at a time so patterns with several
    // metacharacter components (`/kports/*/recipe.sh`) work, not only a
    // single trailing component.  Literal components are pruned with
    // stat(2) so a non-existent literal prefix yields no matches and the
    // caller falls back to the literal word, as POSIX requires.
    if expanded.is_empty() {
        return 0;
    }
    let mut current = Args::new();
    if expanded[0] == b'/' {
        current.push_bytes(b"/");
    } else {
        current.push_bytes(b"");
    }
    let mut any_meta = false;
    let mut start = if expanded[0] == b'/' { 1 } else { 0 };
    loop {
        let end = expanded[start..]
            .iter()
            .position(|&b| b == b'/')
            .map(|pos| start + pos)
            .unwrap_or(expanded.len());
        let component = &expanded[start..end];
        if !component.is_empty() {
            let meta = component
                .iter()
                .any(|&b| b == b'*' || b == b'?' || b == b'[');
            if meta {
                any_meta = true;
            }
            let mut next = Args::new();
            for index in 0..current.len() {
                let mut cand = [0u8; 128];
                let cand_len = current.bytes(index).len();
                cand[..cand_len].copy_from_slice(current.bytes(index));
                let candidate = &cand[..cand_len];
                if meta {
                    let dir_text: &str = if candidate.is_empty() {
                        "."
                    } else {
                        bytes_to_str(candidate)
                    };
                    let mut prefix = [0u8; 128];
                    let mut prefix_len = 0usize;
                    if candidate == b"/" {
                        append_byte(&mut prefix, &mut prefix_len, b'/');
                    } else if !candidate.is_empty() {
                        append_bytes(&mut prefix, &mut prefix_len, candidate);
                        append_byte(&mut prefix, &mut prefix_len, b'/');
                    }
                    let mut found = Args::new();
                    glob_in(
                        dir_text,
                        component,
                        if prefix_len > 0 { Some(&prefix[..prefix_len]) } else { None },
                        &mut found,
                    );
                    for found_index in 0..found.len() {
                        let mut owned = [0u8; 128];
                        let found_len = found.bytes(found_index).len();
                        owned[..found_len].copy_from_slice(found.bytes(found_index));
                        next.push_bytes(&owned[..found_len]);
                    }
                } else {
                    let mut full = [0u8; 128];
                    let mut full_len = 0usize;
                    if candidate == b"/" {
                        append_byte(&mut full, &mut full_len, b'/');
                    } else if !candidate.is_empty() {
                        append_bytes(&mut full, &mut full_len, candidate);
                        append_byte(&mut full, &mut full_len, b'/');
                    }
                    append_bytes(&mut full, &mut full_len, component);
                    let mut path_buf = [0u8; 256];
                    let path = nul_path(bytes_to_str(&full[..full_len]), &mut path_buf);
                    if stat_mode(path) >= 0 {
                        next.push_bytes(&full[..full_len]);
                    }
                }
            }
            current = next;
            if current.len() == 0 {
                return 0;
            }
        }
        if end >= expanded.len() {
            break;
        }
        start = end + 1;
    }
    if !any_meta {
        return 0;
    }
    let count = current.len();
    for index in 0..count {
        let mut owned = [0u8; 128];
        let len = current.bytes(index).len();
        owned[..len].copy_from_slice(current.bytes(index));
        args.push_bytes(&owned[..len]);
    }
    count
}

fn glob_in(dir_text: &str, pattern: &[u8], prefix: Option<&[u8]>, args: &mut Args) -> usize {
    let mut dir_buf = [0u8; 256];
    let dir_path = nul_path(dir_text, &mut dir_buf);
    let fd = open_read(dir_path);
    if fd < 0 {
        return 0;
    }
    let mut matches = Args::new();
    let mut buffer = [0u8; 2048];
    loop {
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
                .position(|&b| b == 0)
                .map(|pos| name_start + pos)
                .unwrap_or(offset + reclen);
            let name = &data[name_start..name_end];
            if name != b"." && name != b".." {
                let hidden_ok = !name.is_empty() && name[0] == b'.' && !pattern.is_empty() && pattern[0] == b'.';
                if (hidden_ok || (!name.is_empty() && name[0] != b'.')) && fnmatch(pattern, name) {
                    let mut full = [0u8; 128];
                    let mut flen = 0usize;
                    if let Some(pfx) = prefix {
                        append_bytes(&mut full, &mut flen, pfx);
                    }
                    append_bytes(&mut full, &mut flen, name);
                    matches.push_bytes(&full[..flen]);
                }
            }
            offset += reclen;
        }
    }
    close(fd);
    // Sort matches for deterministic script behaviour.
    for i in 0..matches.len() {
        for j in (i + 1)..matches.len() {
            if matches.bytes(j) < matches.bytes(i) {
                let entry = matches.entries[i];
                let len = matches.lens[i];
                matches.entries[i] = matches.entries[j];
                matches.lens[i] = matches.lens[j];
                matches.entries[j] = entry;
                matches.lens[j] = len;
            }
        }
    }
    let count = matches.len();
    for i in 0..count {
        let bytes = matches.bytes(i);
        let mut owned = [0u8; 128];
        owned[..bytes.len()].copy_from_slice(bytes);
        args.push_bytes(&owned[..bytes.len()]);
    }
    count
}

fn expand_word_to_args(shell: &Shell, raw: &str, args: &mut Args) -> bool {
    // "$@" / $@ expand to the positional parameters as separate fields.
    let trimmed = raw.trim();
    if trimmed == "\"$@\"" || trimmed == "$@" {
        for index in 0..shell.param_count as usize {
            args.push_bytes(&shell.params[index][..shell.param_lens[index] as usize]);
        }
        return true;
    }
    if trimmed == "\"$*\"" {
        let mut joined = [0u8; 128];
        let mut jlen = 0usize;
        for index in 0..shell.param_count as usize {
            if index > 0 {
                append_byte(&mut joined, &mut jlen, b' ');
            }
            append_bytes(&mut joined, &mut jlen, &shell.params[index][..shell.param_lens[index] as usize]);
        }
        args.push_bytes(&joined[..jlen]);
        return true;
    }

    let mut buffer = [0u8; 128];
    let mut len = 0usize;
    let mut had_glob = false;
    if !expand_fragment(shell, raw.as_bytes(), &mut buffer, &mut len, &mut had_glob) {
        eprint("ksh: unsupported expansion in word\n");
        return false;
    }

    // Unquoted expansions undergo field splitting, and an unquoted empty
    // expansion produces no field at all (so `for x in $empty` never runs).
    let has_quote = raw.bytes().any(|b| b == b'\'' || b == b'"');
    let has_dollar = raw.bytes().any(|b| b == b'$');
    if !has_quote && has_dollar {
        let mut field_start: Option<usize> = None;
        for index in 0..=len {
            let at_space = index == len
                || buffer[index] == b' '
                || buffer[index] == b'\t'
                || buffer[index] == b'\n';
            if at_space {
                if let Some(start) = field_start.take() {
                    let field = &buffer[start..index];
                    let mut owned = [0u8; 128];
                    owned[..field.len()].copy_from_slice(field);
                    if had_glob && glob_expand(&owned[..field.len()], args) > 0 {
                        // glob_expand appended the matches
                    } else {
                        args.push_bytes(&owned[..field.len()]);
                    }
                }
            } else if field_start.is_none() {
                let _ = index;
                field_start = Some(index);
            }
        }
        return true;
    }

    if had_glob && glob_expand(&buffer[..len], args) > 0 {
        return true;
    }
    args.push_bytes(&buffer[..len]);
    true
}

// ---------------------------------------------------------------------------
// Simple commands, assignments and redirections
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum RedirKind {
    Input,
    Output,
    Append,
    Dup,
    Close,
}

#[derive(Clone, Copy)]
struct Redirect {
    fd: u8,
    kind: RedirKind,
    path: [u8; 128],
    path_len: u8,
    dup_fd: i16,
}

impl Redirect {
    const EMPTY: Redirect = Redirect { fd: 0, kind: RedirKind::Input, path: [0; 128], path_len: 0, dup_fd: -1 };
}

#[derive(Clone, Copy)]
struct Assignment {
    entry: [u8; 128],
    len: u8,
}

impl Assignment {
    const EMPTY: Assignment = Assignment { entry: [0; 128], len: 0 };
}

#[derive(Clone, Copy)]
struct SimpleCommand {
    args: Args,
    assigns: [Assignment; MAX_ASSIGNMENTS],
    assign_count: u8,
    redirects: [Redirect; MAX_REDIRECTS],
    redirect_count: u8,
    parse_error: bool,
}

impl SimpleCommand {
    fn new() -> Self {
        Self {
            args: Args::new(),
            assigns: [Assignment::EMPTY; MAX_ASSIGNMENTS],
            assign_count: 0,
            redirects: [Redirect::EMPTY; MAX_REDIRECTS],
            redirect_count: 0,
            parse_error: false,
        }
    }

    fn push_redirect(&mut self, redirect: Redirect) {
        if (self.redirect_count as usize) >= MAX_REDIRECTS {
            self.parse_error = true;
            return;
        }
        self.redirects[self.redirect_count as usize] = redirect;
        self.redirect_count += 1;
    }
}

fn assignment_span(raw: &[u8]) -> Option<usize> {
    if raw.is_empty() || !is_name_start(raw[0]) {
        return None;
    }
    let mut i = 1;
    while i < raw.len() && is_name_char(raw[i]) {
        i += 1;
    }
    if i < raw.len() && raw[i] == b'=' {
        Some(i)
    } else {
        None
    }
}

fn parse_stage(shell: &Shell, tokens: &[Token]) -> SimpleCommand {
    let mut cmd = SimpleCommand::new();
    let mut index = 0usize;
    let mut assign_phase = true;
    let mut pending_fd: Option<u8> = None;
    while index < tokens.len() {
        let token = &tokens[index];
        match token.kind {
            TokenKind::IoNumber => {
                pending_fd = Some(token.fd);
                index += 1;
            }
            TokenKind::Less | TokenKind::Great | TokenKind::DGreat => {
                let default_fd = if token.kind == TokenKind::Less { 0 } else { 1 };
                let fd = pending_fd.take().unwrap_or(default_fd);
                let op = token.kind;
                index += 1;
                if index < tokens.len() && tokens[index].kind == TokenKind::Amp {
                    index += 1;
                    if index >= tokens.len() || tokens[index].kind != TokenKind::Word {
                        cmd.parse_error = true;
                        break;
                    }
                    let mut buffer = [0u8; 128];
                    let mut len = 0usize;
                    let mut dummy = false;
                    if !expand_fragment(shell, tokens[index].text().as_bytes(), &mut buffer, &mut len, &mut dummy) {
                        cmd.parse_error = true;
                    }
                    let target = bytes_to_str(&buffer[..len]);
                    let mut redirect = Redirect::EMPTY;
                    redirect.fd = fd;
                    if target == "-" {
                        redirect.kind = RedirKind::Close;
                    } else if let Some(value) = parse_i64(target) {
                        redirect.kind = RedirKind::Dup;
                        redirect.dup_fd = value as i16;
                    } else {
                        cmd.parse_error = true;
                    }
                    cmd.push_redirect(redirect);
                    index += 1;
                } else {
                    if index >= tokens.len() || tokens[index].kind != TokenKind::Word {
                        cmd.parse_error = true;
                        break;
                    }
                    let mut redirect = Redirect::EMPTY;
                    redirect.fd = fd;
                    redirect.kind = match op {
                        TokenKind::Less => RedirKind::Input,
                        TokenKind::DGreat => RedirKind::Append,
                        _ => RedirKind::Output,
                    };
                    let mut dummy = false;
                    let mut plen = 0usize;
                    if !expand_fragment(shell, tokens[index].text().as_bytes(), &mut redirect.path, &mut plen, &mut dummy) {
                        cmd.parse_error = true;
                    }
                    redirect.path_len = plen as u8;
                    cmd.push_redirect(redirect);
                    index += 1;
                }
                assign_phase = false;
            }
            TokenKind::Word => {
                if pending_fd.is_some() {
                    cmd.parse_error = true;
                    pending_fd = None;
                }
                if assign_phase {
                    if let Some(eq) = assignment_span(token.text().as_bytes()) {
                        let raw = token.text().as_bytes();
                        let mut assign = Assignment::EMPTY;
                        let mut len = 0usize;
                        append_bytes(&mut assign.entry, &mut len, &raw[..=eq]);
                        let mut dummy = false;
                        if !expand_fragment(shell, &raw[eq + 1..], &mut assign.entry, &mut len, &mut dummy) {
                            cmd.parse_error = true;
                        }
                        assign.len = len as u8;
                        if (cmd.assign_count as usize) < MAX_ASSIGNMENTS {
                            cmd.assigns[cmd.assign_count as usize] = assign;
                            cmd.assign_count += 1;
                        } else {
                            cmd.parse_error = true;
                        }
                        index += 1;
                        continue;
                    }
                }
                assign_phase = false;
                if !expand_word_to_args(shell, token.text(), &mut cmd.args) {
                    cmd.parse_error = true;
                }
                if cmd.args.len() >= MAX_ARGS {
                    // expand_word_to_args silently drops overflow; flag only
                    // when the token itself could not be stored.  The count
                    // check above is approximate but keeps behaviour honest
                    // for the small commands this shell targets.
                }
                index += 1;
            }
            TokenKind::Amp => {
                index += 1;
            }
            _ => {
                cmd.parse_error = true;
                index += 1;
            }
        }
    }
    if pending_fd.is_some() {
        cmd.parse_error = true;
    }
    cmd
}

struct SavedAssignments {
    old_entries: [Assignment; MAX_ASSIGNMENTS],
    existed: [bool; MAX_ASSIGNMENTS],
    count: u8,
}

fn apply_assignments(shell: &mut Shell, cmd: &SimpleCommand) -> SavedAssignments {
    let mut saved = SavedAssignments {
        old_entries: [Assignment::EMPTY; MAX_ASSIGNMENTS],
        existed: [false; MAX_ASSIGNMENTS],
        count: 0,
    };
    for assign in &cmd.assigns[..cmd.assign_count as usize] {
        let entry = bytes_to_str(&assign.entry[..assign.len as usize]);
        let Some(eq) = entry.find('=') else {
            continue;
        };
        let name = &entry[..eq];
        let slot = saved.count as usize;
        if let Some(index) = shell.var_index(name) {
            saved.old_entries[slot] = Assignment { entry: shell.vars[index], len: shell.var_lens[index] };
            saved.existed[slot] = true;
        }
        saved.count += 1;
        shell.set_var(name, &entry[eq + 1..]);
    }
    saved
}

fn restore_assignments(shell: &mut Shell, cmd: &SimpleCommand, saved: &SavedAssignments) {
    let mut slot = saved.count as usize;
    while slot > 0 {
        slot -= 1;
        let assign = &cmd.assigns[slot];
        let entry = bytes_to_str(&assign.entry[..assign.len as usize]);
        let Some(eq) = entry.find('=') else {
            continue;
        };
        let name = &entry[..eq];
        if saved.existed[slot] {
            let old = &saved.old_entries[slot];
            shell.set_var_entry(&old.entry[..old.len as usize], false);
        } else {
            shell.unset_var(name);
        }
    }
}

fn apply_permanent_assignments(shell: &mut Shell, cmd: &SimpleCommand) {
    for assign in &cmd.assigns[..cmd.assign_count as usize] {
        shell.set_var_entry(&assign.entry[..assign.len as usize], false);
    }
}

struct SavedFds {
    targets: [u8; MAX_REDIRECTS],
    saved: [i64; MAX_REDIRECTS],
    existed: [bool; MAX_REDIRECTS],
    count: u8,
}

fn save_redirect_fds(cmd: &SimpleCommand) -> SavedFds {
    let mut saved = SavedFds { targets: [0; MAX_REDIRECTS], saved: [-1; MAX_REDIRECTS], existed: [false; MAX_REDIRECTS], count: 0 };
    for redirect in &cmd.redirects[..cmd.redirect_count as usize] {
        if saved.targets[..saved.count as usize].contains(&redirect.fd) {
            continue;
        }
        let slot = saved.count as usize;
        if slot >= MAX_REDIRECTS {
            break;
        }
        saved.targets[slot] = redirect.fd;
        let value = dup(redirect.fd as i64);
        if value >= 0 {
            saved.saved[slot] = value;
            saved.existed[slot] = true;
        }
        saved.count += 1;
    }
    saved
}

fn restore_redirect_fds(saved: &SavedFds) {
    let mut slot = saved.count as usize;
    while slot > 0 {
        slot -= 1;
        if saved.existed[slot] {
            dup2(saved.saved[slot], saved.targets[slot] as i64);
            close(saved.saved[slot]);
        } else {
            close(saved.targets[slot] as i64);
        }
    }
}

fn apply_redirects(cmd: &SimpleCommand) -> bool {
    for redirect in &cmd.redirects[..cmd.redirect_count as usize] {
        let path_bytes = &redirect.path[..redirect.path_len as usize];
        match redirect.kind {
            RedirKind::Input => {
                let mut buffer = [0u8; 256];
                let path = nul_bytes(path_bytes, &mut buffer);
                let fd = open_read(path);
                if fd < 0 {
                    eprint("ksh: ");
                    write_all(2, path_bytes);
                    eprint(": cannot open for reading\n");
                    return false;
                }
                dup2(fd, redirect.fd as i64);
                close(fd);
            }
            RedirKind::Output | RedirKind::Append => {
                let mut buffer = [0u8; 256];
                let path = nul_bytes(path_bytes, &mut buffer);
                let fd = open_write(path, redirect.kind == RedirKind::Append);
                if fd < 0 {
                    eprint("ksh: ");
                    write_all(2, path_bytes);
                    eprint(": cannot open for writing\n");
                    return false;
                }
                dup2(fd, redirect.fd as i64);
                close(fd);
            }
            RedirKind::Dup => {
                if dup2(redirect.dup_fd as i64, redirect.fd as i64) < 0 {
                    return false;
                }
            }
            RedirKind::Close => {
                close(redirect.fd as i64);
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// External execution
// ---------------------------------------------------------------------------

fn env_refs<'a>(shell: &'a Shell, refs: &mut [&'a str]) -> usize {
    let mut count = 0usize;
    let mut has_path = false;
    for index in 0..shell.var_count as usize {
        if count >= refs.len().saturating_sub(1) {
            break;
        }
        if shell.var_exported[index] {
            let entry = bytes_to_str(&shell.vars[index][..shell.var_lens[index] as usize]);
            if entry.starts_with("PATH=") {
                has_path = true;
            }
            refs[count] = entry;
            count += 1;
        }
    }
    // Always ensure PATH is present for child processes.
    if !has_path && count < refs.len().saturating_sub(1) {
        refs[count] = "PATH=/bin";
        count += 1;
    }
    refs[count] = "";
    count
}

fn exec_external_current(shell: &Shell, args: &Args) -> ! {
    let argv0 = args.text(0);
    let mut path = [0u8; 256];
    let mut plen = 0usize;
    if argv0.contains('/') {
        append_str(&mut path, &mut plen, argv0);
    } else {
        append_str(&mut path, &mut plen, "/bin/");
        append_str(&mut path, &mut plen, argv0);
    }
    let path_text = bytes_to_str(&path[..plen]);

    let mut argv_refs: [&str; MAX_ARGS + 1] = [""; MAX_ARGS + 1];
    for index in 0..args.len() {
        argv_refs[index] = args.text(index);
    }
    let mut env_holder: [&str; MAX_VARS + 1] = [""; MAX_VARS + 1];
    let env_count = env_refs(shell, &mut env_holder);
    let env_refs_slice = &env_holder[..env_count];

    let result = execve(path_text, &argv_refs[..args.len()], env_refs_slice);
    if result == -8 {
        // ENOEXEC: a text script.  Re-exec through ksh with the script as
        // its first operand (this is how /bin/kpkg and /etc/kinit.d run).
        let mut interp = Args::new();
        interp.push_str("/bin/ksh");
        interp.push_str(path_text);
        for index in 1..args.len() {
            interp.push_str(args.text(index));
        }
        let mut irefs: [&str; MAX_ARGS + 1] = [""; MAX_ARGS + 1];
        for index in 0..interp.len() {
            irefs[index] = interp.text(index);
        }
        let retry = execve("/bin/ksh", &irefs[..interp.len()], env_refs_slice);
        let _ = retry;
    }
    eprint("ksh: ");
    eprint(argv0);
    eprint(": cannot execute\n");
    exit(127)
}

fn wait_status() -> i32 {
    let mut word = 0i32;
    let pid = wait_any(&mut word);
    if pid < 0 {
        1
    } else {
        exit_code_of(word)
    }
}

fn fork_wait_external_current(shell: &Shell, args: &Args) -> i32 {
    let pid = fork();
    if pid == 0 {
        exec_external_current(shell, args);
    }
    if pid < 0 {
        eprint("ksh: fork failed\n");
        return 1;
    }
    wait_status()
}

// ---------------------------------------------------------------------------
// Pure builtins
// ---------------------------------------------------------------------------

/// True when the current command is being parsed/executed inside a loop
/// (while/until/for), so `break`/`continue` are meaningful.
fn in_loop(shell: &Shell) -> bool {
    shell.loop_depth > 0
}

fn is_builtin_name(name: &str) -> bool {
    matches!(
        name,
        ":" | "true" | "false" | "echo" | "pwd" | "cd" | "chdir" | "exit" | "export"
            | "unset" | "set" | "shift" | "return" | "break" | "continue" | "test"
            | "[" | "read" | "help" | "version" | "jail" | "chroot" | "poweroff"
            | "reboot" | "halt"
    )
}

fn print_cwd() -> bool {
    let mut buffer = [0u8; 256];
    match getcwd(&mut buffer) {
        Ok(len) => {
            write_all(1, &buffer[..len]);
            print("\n");
            true
        }
        Err(_) => false,
    }
}

fn eval_test(shell: &Shell, args: &Args, bracket: bool) -> i32 {
    let _ = shell;
    let mut start = 1usize;
    let mut end = args.len();
    if bracket {
        if end == 0 || args.text(end - 1) != "]" {
            return 2;
        }
        end -= 1;
    }
    let mut negate = false;
    while start < end && args.text(start) == "!" {
        negate = !negate;
        start += 1;
    }
    let result: Option<bool> = if start >= end {
        Some(false)
    } else if end - start == 1 {
        Some(!args.text(start).is_empty())
    } else if end - start == 2 {
        let op = args.text(start);
        let operand = args.text(start + 1);
        match op {
            "-z" => Some(operand.is_empty()),
            "-n" => Some(!operand.is_empty()),
            "-e" | "-f" | "-d" | "-x" => {
                let mut buffer = [0u8; 256];
                let path = nul_path(operand, &mut buffer);
                let mode = stat_mode(path);
                if mode < 0 {
                    Some(false)
                } else {
                    let kind = (mode as u32) & 0o170000;
                    match op {
                        "-e" | "-x" => Some(true),
                        "-f" => Some(kind == 0o100000),
                        _ => Some(kind == 0o040000),
                    }
                }
            }
            _ => None,
        }
    } else if end - start == 3 {
        let left = args.text(start);
        let op = args.text(start + 1);
        let right = args.text(start + 2);
        match op {
            "=" | "==" => Some(left == right),
            "!=" => Some(left != right),
            "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
                let (Some(a), Some(b)) = (parse_i64(left), parse_i64(right)) else {
                    return 2;
                };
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
    } else {
        None
    };
    match result {
        Some(value) => {
            let value = if negate { !value } else { value };
            if value { 0 } else { 1 }
        }
        None => 2,
    }
}

fn run_builtin_pure(shell: &mut Shell, cmd: &SimpleCommand) -> i32 {
    let args = &cmd.args;
    let name = args.text(0);
    match name {
        ":" | "true" => 0,
        "false" => 1,
        "echo" => {
            let mut newline = true;
            let mut index = 1usize;
            while index < args.len() {
                let arg = args.text(index);
                if index == 1 && arg.len() > 1 && arg.starts_with('-') && arg[1..].chars().all(|c| c == 'n') {
                    newline = false;
                    index += 1;
                    continue;
                }
                break;
            }
            for pos in index..args.len() {
                if pos > index {
                    print(" ");
                }
                print(args.text(pos));
            }
            if newline {
                print("\n");
            }
            0
        }
        "pwd" => {
            if print_cwd() { 0 } else { 1 }
        }
        "cd" | "chdir" => {
            let mut target_owned: [u8; 128];
            let target: &str = if args.len() > 1 {
                args.text(1)
            } else if shell.get_var("HOME").is_some() {
                shell.get_var("HOME").unwrap_or("/")
            } else {
                "/"
            };
            let target = if target == "-" {
                match shell.get_var("OLDPWD") {
                    Some(old) => {
                        target_owned = [0; 128];
                        let count = old.len().min(127);
                        target_owned[..count].copy_from_slice(&old.as_bytes()[..count]);
                        bytes_to_str(&target_owned[..count])
                    }
                    None => "/",
                }
            } else {
                target
            };
            let mut old_pwd = [0u8; 128];
            let mut old_len = 0usize;
            if let Some(old) = shell.get_var("PWD") {
                append_str(&mut old_pwd, &mut old_len, old);
            }
            let mut buffer = [0u8; 256];
            let path = nul_path(target, &mut buffer);
            if chdir(path) < 0 {
                eprint("ksh: cd: ");
                eprint(target);
                eprint(": cannot change directory\n");
                return 1;
            }
            let mut cwd = [0u8; 256];
            if let Ok(len) = getcwd(&mut cwd) {
                shell.set_var("OLDPWD", bytes_to_str(&old_pwd[..old_len]));
                shell.set_var("PWD", bytes_to_str(&cwd[..len]));
                if args.len() > 1 && args.text(1) == "-" {
                    write_all(1, &cwd[..len]);
                    print("\n");
                }
            }
            0
        }
        "exit" => {
            let code = if args.len() > 1 {
                parse_i64(args.text(1)).unwrap_or(-1) as i32
            } else {
                shell.last_status
            };
            if code < 0 {
                eprint("ksh: exit: bad number\n");
                return 2;
            }
            shell.should_exit = true;
            shell.exit_status = code & 0xFF;
            code & 0xFF
        }
        "poweroff" => {
            print("ksh: powering off\n");
            zoldrt::poweroff();
            0
        }
        "halt" => {
            print("ksh: halting\n");
            zoldrt::halt();
            0
        }
        "reboot" => {
            print("ksh: rebooting\n");
            zoldrt::reboot();
            0
        }
        "export" => {
            if args.len() == 1 {
                for index in 0..shell.var_count as usize {
                    if shell.var_exported[index] {
                        let entry = bytes_to_str(&shell.vars[index][..shell.var_lens[index] as usize]);
                        print("export ");
                        print(entry);
                        print("\n");
                    }
                }
                return 0;
            }
            let mut status = 0;
            for index in 1..args.len() {
                let arg = args.text(index);
                if let Some(eq) = arg.find('=') {
                    if valid_name(arg[..eq].as_bytes()) {
                        let name_part = &arg[..eq];
                        let value = &arg[eq + 1..];
                        let mut name_buf = [0u8; 64];
                        let count = name_part.len().min(63);
                        name_buf[..count].copy_from_slice(&name_part.as_bytes()[..count]);
                        let name_text = bytes_to_str(&name_buf[..count]);
                        let mut value_buf = [0u8; 128];
                        let vcount = value.len().min(127);
                        value_buf[..vcount].copy_from_slice(&value.as_bytes()[..vcount]);
                        shell.set_var_exported(name_text, bytes_to_str(&value_buf[..vcount]));
                    } else {
                        status = 2;
                    }
                } else if valid_name(arg.as_bytes()) {
                    if let Some(var_index) = shell.var_index(arg) {
                        shell.var_exported[var_index] = true;
                    } else if shell.get_var(arg).is_none() {
                        let mut name_buf = [0u8; 64];
                        let count = arg.len().min(63);
                        name_buf[..count].copy_from_slice(&arg.as_bytes()[..count]);
                        shell.set_var_exported(bytes_to_str(&name_buf[..count]), "");
                    }
                } else {
                    status = 2;
                }
            }
            status
        }
        "unset" => {
            let mut status = 0;
            for index in 1..args.len() {
                if valid_name(args.text(index).as_bytes()) {
                    let mut owned = [0u8; 64];
                    let text = args.text(index);
                    let count = text.len().min(63);
                    owned[..count].copy_from_slice(&text.as_bytes()[..count]);
                    shell.unset_var(bytes_to_str(&owned[..count]));
                } else {
                    status = 2;
                }
            }
            status
        }
        "set" => {
            if args.len() == 1 {
                for index in 0..shell.var_count as usize {
                    let entry = bytes_to_str(&shell.vars[index][..shell.var_lens[index] as usize]);
                    print(entry);
                    print("\n");
                }
                return 0;
            }
            if args.text(1).starts_with('-') || args.text(1).starts_with('+') {
                if args.text(1) == "--" {
                    shell.set_params_from_args(args, 2);
                    return 0;
                }
                eprint("ksh: set: unsupported option\n");
                return 2;
            }
            shell.set_params_from_args(args, 1);
            0
        }
        "shift" => {
            let count = if args.len() > 1 {
                match parse_i64(args.text(1)) {
                    Some(value) if value >= 0 => value as usize,
                    _ => return 2,
                }
            } else {
                1
            };
            if count > shell.param_count as usize {
                return 2;
            }
            for index in count..shell.param_count as usize {
                shell.params[index - count] = shell.params[index];
                shell.param_lens[index - count] = shell.param_lens[index];
            }
            shell.param_count = (shell.param_count as usize - count) as u8;
            0
        }
        "return" => {
            if shell.call_depth == 0 {
                eprint("ksh: return: not in a function\n");
                return 2;
            }
            let code = if args.len() > 1 {
                parse_i64(args.text(1)).unwrap_or(-1) as i32
            } else {
                shell.last_status
            };
            if code < 0 {
                return 2;
            }
            shell.return_flag = true;
            shell.return_status = code & 0xFF;
            code & 0xFF
        }
        "break" => {
            if shell.call_depth == 0 && !in_loop(shell) {
                eprint("ksh: break: only meaningful in a loop\n");
                return 2;
            }
            shell.break_flag = true;
            0
        }
        "continue" => {
            if shell.call_depth == 0 && !in_loop(shell) {
                eprint("ksh: continue: only meaningful in a loop\n");
                return 2;
            }
            shell.continue_flag = true;
            0
        }
        "test" => eval_test(shell, args, false),
        "[" => eval_test(shell, args, true),
        "read" => {
            let mut line = [0u8; 256];
            let Some(mut len) = read_raw_line(0, &mut line) else {
                return 1;
            };
            while len > 0 && (line[len - 1] == b'\n' || line[len - 1] == b'\r') {
                len -= 1;
            }
            let value = bytes_to_str(&line[..len]);
            let mut owned = [0u8; 128];
            let count = value.len().min(127);
            owned[..count].copy_from_slice(&value.as_bytes()[..count]);
            let first = if args.len() > 1 { args.text(1) } else { "REPLY" };
            let mut first_buf = [0u8; 64];
            let fcount = first.len().min(63);
            first_buf[..fcount].copy_from_slice(&first.as_bytes()[..fcount]);
            shell.set_var(bytes_to_str(&first_buf[..fcount]), bytes_to_str(&owned[..count]));
            for index in 2..args.len() {
                shell.set_var(args.text(index), "");
            }
            0
        }
        "help" => {
            print("ksh builtins: cd chdir echo pwd exit export unset set shift return poweroff reboot halt\n");
            print("  test [ read true false : help version jail chroot . source eval exec run\n");
            print("external commands are searched in /bin; scripts ending in ENOEXEC run under /bin/ksh.\n");
            0
        }
        "version" => {
            print("ksh (ZoldOS native shell)\n");
            0
        }
        "jail" | "chroot" => {
            if args.len() < 2 {
                eprint("usage: jail <directory>\n");
                return 2;
            }
            let mut buffer = [0u8; 256];
            let path = nul_path(args.text(1), &mut buffer);
            if chroot(path) < 0 {
                eprint("ksh: jail: cannot enter\n");
                return 1;
            }
            shell.set_var("PWD", "/");
            0
        }
        _ => 2,
    }
}

// ---------------------------------------------------------------------------
// Parser / interpreter
// ---------------------------------------------------------------------------

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    shell: &'a mut Shell,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn peek_kind(&self) -> Option<TokenKind> {
        self.peek().map(|t| t.kind)
    }

    fn at_word(&self, word: &str) -> bool {
        self.peek().map(|t| t.is_word(word)).unwrap_or(false)
    }

    fn at_stop(&self, stops: &[&str]) -> bool {
        let Some(token) = self.peek() else {
            return false;
        };
        token.kind == TokenKind::Word && stops.iter().any(|&s| token.is_word(s))
    }

    fn at_eof(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn skip_seps(&mut self) {
        while matches!(self.peek_kind(), Some(TokenKind::Sep) | Some(TokenKind::Amp)) {
            self.pos += 1;
        }
    }

    fn consume_word(&mut self, word: &str) -> bool {
        if self.at_word(word) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// Consume tokens until a stop token, skipping over nested compound
    /// commands.  Used after `break`/`continue` to leave the current list
    /// without executing the remaining commands.
    fn skip_to_stop(&mut self, stops: &[&str]) {
        let mut if_depth: i32 = 0;
        let mut loop_depth: i32 = 0;
        let mut paren_depth: i32 = 0;
        let mut brace_depth: i32 = 0;
        loop {
            self.skip_seps();
            if self.at_eof() {
                return;
            }
            if if_depth == 0 && loop_depth == 0 && paren_depth == 0 && brace_depth == 0
                && self.at_stop(stops)
            {
                return;
            }
            match self.peek_kind() {
                Some(TokenKind::Word) => {
                    let word = self.peek().map(|t| t.text()).unwrap_or("");
                    match word {
                        "if" => if_depth += 1,
                        "fi" => if_depth -= 1,
                        "while" | "until" | "for" => loop_depth += 1,
                        "done" => loop_depth -= 1,
                        "case" => {}
                        "esac" => {}
                        "{" => brace_depth += 1,
                        "}" => brace_depth -= 1,
                        _ => {}
                    }
                    self.pos += 1;
                }
                Some(TokenKind::LParen) => {
                    paren_depth += 1;
                    self.pos += 1;
                }
                Some(TokenKind::RParen) => {
                    paren_depth -= 1;
                    self.pos += 1;
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
    }

    fn syntax_error(&mut self, message: &str) -> i32 {
        eprint("ksh: syntax error: ");
        eprint(message);
        eprint("\n");
        self.pos = self.tokens.len();
        2
    }

    fn expect_word(&mut self, word: &str) -> bool {
        if self.consume_word(word) {
            true
        } else {
            false
        }
    }

    fn parse_list(&mut self, stops: &[&str], stop_double_semi: bool, run: bool) -> i32 {
        let mut status = 0i32;
        loop {
            self.skip_seps();
            if self.at_eof() {
                break;
            }
            if stop_double_semi && self.peek_kind() == Some(TokenKind::DoubleSemi) {
                break;
            }
            if self.at_stop(stops) {
                break;
            }
            status = self.parse_and_or(run);
            if run {
                self.shell.last_status = status;
            }
            if self.shell.should_exit || self.shell.return_flag {
                break;
            }
            if run && (self.shell.break_flag || self.shell.continue_flag) {
                // Skip the rest of the body up to (but not including) the
                // loop's `done`; the loop construct consumes `done` itself.
                self.skip_to_stop(stops);
                break;
            }
            if self.at_eof() || self.at_stop(stops) {
                break;
            }
            if stop_double_semi && self.peek_kind() == Some(TokenKind::DoubleSemi) {
                break;
            }
            if !matches!(self.peek_kind(), Some(TokenKind::Sep) | Some(TokenKind::Amp)) {
                return self.syntax_error("unexpected token");
            }
        }
        status
    }

    fn parse_and_or(&mut self, run: bool) -> i32 {
        let mut status = self.parse_pipeline(run);
        loop {
            let op = self.peek_kind();
            if op != Some(TokenKind::AndIf) && op != Some(TokenKind::OrIf) {
                break;
            }
            self.pos += 1;
            self.skip_seps();
            let should_run = run
                && ((op == Some(TokenKind::AndIf) && status == 0)
                    || (op == Some(TokenKind::OrIf) && status != 0));
            let next = self.parse_pipeline(should_run);
            if should_run {
                status = next;
            }
            if self.shell.should_exit || self.shell.return_flag {
                break;
            }
        }
        status
    }

    fn function_def_ahead(&self) -> bool {
        let (Some(first), Some(second), Some(third)) = (self.peek(), self.peek_at(1), self.peek_at(2)) else {
            return false;
        };
        first.kind == TokenKind::Word
            && second.kind == TokenKind::LParen
            && third.kind == TokenKind::RParen
            && valid_name(first.text().as_bytes())
            && !matches!(first.text(), "if" | "for" | "while" | "until" | "case")
    }

    fn compound_starts(&self) -> bool {
        match self.peek_kind() {
            Some(TokenKind::LParen) => true,
            Some(TokenKind::Word) => {
                let text = self.peek().unwrap().text();
                matches!(text, "if" | "for" | "while" | "until" | "case" | "{")
                    || self.function_def_ahead()
            }
            _ => false,
        }
    }

    fn scan_redirects(&self, start: usize) -> usize {
        let mut index = start;
        let mut expect_target = false;
        while index < self.tokens.len() {
            let kind = self.tokens[index].kind;
            if expect_target {
                if kind == TokenKind::Word {
                    index += 1;
                    expect_target = false;
                    continue;
                }
                if kind == TokenKind::Amp {
                    index += 1;
                    continue;
                }
                return start;
            }
            match kind {
                TokenKind::IoNumber | TokenKind::Less | TokenKind::Great | TokenKind::DGreat => {
                    index += 1;
                    expect_target = true;
                }
                TokenKind::Amp => {
                    index += 1;
                    expect_target = true;
                }
                _ => break,
            }
        }
        if expect_target {
            start
        } else {
            index
        }
    }

    fn parse_pipeline(&mut self, run: bool) -> i32 {
        let mut negate = false;
        if self.at_word("!") {
            if let Some(next) = self.peek_at(1) {
                if next.kind != TokenKind::Sep {
                    self.pos += 1;
                    negate = true;
                }
            }
        }

        let status = if self.compound_starts() {
            let start = self.pos;
            let _ = self.parse_compound(false);
            let compound_end = self.pos;
            if self.peek_kind() == Some(TokenKind::Pipe) {
                self.pos = self.tokens.len();
                eprint("ksh: compound command in pipeline is unsupported\n");
                2
            } else {
                let redir_start = self.pos;
                let redir_end = self.scan_redirects(redir_start);
                if redir_start == redir_end {
                    self.pos = compound_end;
                    if run {
                        self.pos = start;
                        self.parse_compound(true)
                    } else {
                        0
                    }
                } else if !run {
                    self.pos = redir_end;
                    0
                } else {
                    let cmd = parse_stage(self.shell, &self.tokens[redir_start..redir_end]);
                    if cmd.parse_error {
                        self.pos = redir_end;
                        eprint("ksh: syntax error in redirection\n");
                        2
                    } else {
                        let saved = save_redirect_fds(&cmd);
                        let applied = apply_redirects(&cmd);
                        let status = if applied {
                            self.pos = start;
                            self.parse_compound(true)
                        } else {
                            1
                        };
                        restore_redirect_fds(&saved);
                        self.pos = redir_end;
                        status
                    }
                }
            }
        } else {
            self.parse_simple_pipeline(run)
        };

        if negate {
            if status == 0 { 1 } else { 0 }
        } else {
            status
        }
    }

    fn parse_simple_pipeline(&mut self, run: bool) -> i32 {
        let mut stages = [(0usize, 0usize); MAX_STAGES];
        let mut count = 0usize;
        let mut stage_start = self.pos;
        let mut index = self.pos;
        let mut syntax = false;
        // A `&` immediately after `>`/`<` (optionally preceded by an fd
        // number, as in `2>&1`) is not the background operator: it is part
        // of the redirection and is consumed by parse_stage as a dup/close
        // target.  Track that state here so the pipeline scanner does not
        // cut the command in half at the `&` (which used to break `>&2` and
        // `2>&1` in scripts such as kpkg's own error messages).
        let mut expect_redir_target = false;
        while index < self.tokens.len() {
            match self.tokens[index].kind {
                TokenKind::Pipe => {
                    if index == stage_start || count >= MAX_STAGES {
                        syntax = true;
                    } else {
                        stages[count] = (stage_start, index);
                        count += 1;
                    }
                    index += 1;
                    stage_start = index;
                    expect_redir_target = false;
                    if index >= self.tokens.len() {
                        syntax = true;
                    }
                }
                TokenKind::IoNumber => {
                    expect_redir_target = true;
                    index += 1;
                }
                TokenKind::Less | TokenKind::Great | TokenKind::DGreat => {
                    expect_redir_target = true;
                    index += 1;
                }
                TokenKind::Sep
                | TokenKind::AndIf
                | TokenKind::OrIf
                | TokenKind::DoubleSemi => break,
                TokenKind::Amp => {
                    if expect_redir_target {
                        // Duplication/close target of the redirection we
                        // just saw (`>&2`, `2>&1`, `<&0`, `>&-`): belongs to
                        // this stage; parse_stage consumes it and the fd
                        // word that follows.
                        index += 1;
                        continue;
                    }
                    break;
                }
                _ => {
                    expect_redir_target = false;
                    index += 1;
                }
            }
        }
        if !syntax {
            if index == stage_start || count >= MAX_STAGES {
                syntax = true;
            } else {
                stages[count] = (stage_start, index);
                count += 1;
            }
        }
        self.pos = index;
        if syntax {
            return self.syntax_error("bad pipeline");
        }
        if !run {
            return 0;
        }
        if count == 1 {
            return self.execute_simple_range(stages[0].0, stages[0].1);
        }
        self.execute_pipeline(&stages[..count])
    }

    fn is_dispatchable_name(&self, name: &str) -> bool {
        matches!(name, "." | "source" | "eval" | "exec" | "run")
            || self.shell.find_function(name).is_some()
            || is_builtin_name(name)
    }

    fn execute_simple_range(&mut self, start: usize, end: usize) -> i32 {
        let cmd = parse_stage(&*self.shell, &self.tokens[start..end]);
        if cmd.parse_error {
            eprint("ksh: syntax error in command\n");
            self.shell.last_status = 2;
            return 2;
        }
        if cmd.args.len() == 0 {
            apply_permanent_assignments(&mut *self.shell, &cmd);
            if cmd.redirect_count == 0 {
                return 0;
            }
            let saved = save_redirect_fds(&cmd);
            let ok = apply_redirects(&cmd);
            restore_redirect_fds(&saved);
            return if ok { 0 } else { 1 };
        }

        let dispatchable = self.is_dispatchable_name(cmd.args.text(0));
        let saved_assigns = apply_assignments(&mut *self.shell, &cmd);
        let status = if dispatchable {
            if cmd.redirect_count > 0 {
                let saved_fds = save_redirect_fds(&cmd);
                let status = if apply_redirects(&cmd) {
                    self.dispatch_nonexternal(&cmd, false).unwrap_or(2)
                } else {
                    1
                };
                restore_redirect_fds(&saved_fds);
                status
            } else {
                self.dispatch_nonexternal(&cmd, false).unwrap_or(2)
            }
        } else if cmd.redirect_count > 0 {
            let saved_fds = save_redirect_fds(&cmd);
            let status = if apply_redirects(&cmd) {
                let pid = fork();
                if pid == 0 {
                    exec_external_current(&*self.shell, &cmd.args);
                }
                if pid < 0 {
                    eprint("ksh: fork failed\n");
                    1
                } else {
                    wait_status()
                }
            } else {
                1
            };
            restore_redirect_fds(&saved_fds);
            status
        } else {
            let pid = fork();
            if pid == 0 {
                exec_external_current(&*self.shell, &cmd.args);
            }
            if pid < 0 {
                eprint("ksh: fork failed\n");
                1
            } else {
                wait_status()
            }
        };
        restore_assignments(&mut *self.shell, &cmd, &saved_assigns);
        status
    }

    fn execute_pipeline(&mut self, stages: &[(usize, usize)]) -> i32 {
        let mut prev_read: i64 = -1;
        let mut last_status = 0i32;
        for (index, &(start, end)) in stages.iter().enumerate() {
            let is_last = index + 1 == stages.len();
            let cmd = parse_stage(&*self.shell, &self.tokens[start..end]);
            if cmd.parse_error {
                eprint("ksh: syntax error in pipeline stage\n");
                if prev_read >= 0 {
                    close(prev_read);
                }
                return 2;
            }
            let (pipe_read, pipe_write) = if is_last {
                (-1i64, -1i64)
            } else {
                match pipe2() {
                    Ok(pair) => pair,
                    Err(_) => {
                        eprint("ksh: pipe failed\n");
                        if prev_read >= 0 {
                            close(prev_read);
                        }
                        return 1;
                    }
                }
            };

            let saved_assigns = apply_assignments(&mut *self.shell, &cmd);
            let pid = fork();
            if pid == 0 {
                if prev_read >= 0 {
                    dup2(prev_read, 0);
                    close(prev_read);
                }
                if pipe_write >= 0 {
                    dup2(pipe_write, 1);
                    close(pipe_write);
                    close(pipe_read);
                }
                let status = if !apply_redirects(&cmd) {
                    1
                } else {
                    self.execute_parsed_child(&cmd)
                };
                exit(status);
            }
            if pid < 0 {
                eprint("ksh: fork failed\n");
                if pipe_read >= 0 {
                    close(pipe_read);
                }
                if pipe_write >= 0 {
                    close(pipe_write);
                }
                if prev_read >= 0 {
                    close(prev_read);
                }
                restore_assignments(&mut *self.shell, &cmd, &saved_assigns);
                return 1;
            }
            if prev_read >= 0 {
                close(prev_read);
            }
            if pipe_write >= 0 {
                close(pipe_write);
                prev_read = pipe_read;
            } else {
                prev_read = -1;
            }
            last_status = wait_status();
            restore_assignments(&mut *self.shell, &cmd, &saved_assigns);
            if self.shell.should_exit || self.shell.return_flag {
                if prev_read >= 0 {
                    close(prev_read);
                }
                break;
            }
        }
        last_status
    }

    fn execute_parsed_child(&mut self, cmd: &SimpleCommand) -> i32 {
        if cmd.args.len() == 0 {
            return 0;
        }
        if let Some(status) = self.dispatch_nonexternal(cmd, true) {
            return status;
        }
        exec_external_current(&*self.shell, &cmd.args)
    }

    fn dispatch_nonexternal(&mut self, cmd: &SimpleCommand, in_child: bool) -> Option<i32> {
        if cmd.args.len() == 0 {
            return Some(0);
        }
        let name = cmd.args.text(0);
        if name == "." || name == "source" {
            return Some(self.run_source_builtin(cmd));
        }
        if name == "eval" {
            return Some(self.run_eval_builtin(cmd));
        }
        if name == "exec" {
            return Some(self.run_exec_builtin(cmd, in_child));
        }
        if name == "run" {
            return Some(self.run_run_builtin(cmd, in_child));
        }
        if self.shell.find_function(name).is_some() {
            return Some(self.call_function(cmd));
        }
        if is_builtin_name(name) {
            return Some(run_builtin_pure(&mut *self.shell, cmd));
        }
        None
    }

    fn call_function(&mut self, cmd: &SimpleCommand) -> i32 {
        let Some(def) = self.shell.find_function(cmd.args.text(0)) else {
            return 2;
        };
        if self.shell.call_depth >= MAX_CALL_DEPTH {
            eprint("ksh: function call depth exceeded\n");
            return 2;
        }
        let saved_params = self.shell.params;
        let saved_lens = self.shell.param_lens;
        let saved_count = self.shell.param_count;
        self.shell.set_params_from_args(&cmd.args, 1);
        self.shell.call_depth += 1;
        self.shell.return_flag = false;
        self.shell.return_status = 0;
        let status = {
            let body = &self.tokens[def.start as usize..def.end as usize];
            let mut child = Parser { tokens: body, pos: 0, shell: &mut *self.shell };
            child.parse_list(&[], false, true)
        };
        self.shell.call_depth -= 1;
        self.shell.params = saved_params;
        self.shell.param_lens = saved_lens;
        self.shell.param_count = saved_count;
        if self.shell.return_flag {
            let status = self.shell.return_status;
            self.shell.return_flag = false;
            status
        } else {
            status
        }
    }

    fn run_source_builtin(&mut self, cmd: &SimpleCommand) -> i32 {
        if cmd.args.len() < 2 {
            eprint("usage: . <file> [args...]\n");
            return 2;
        }
        if self.shell.source_depth >= MAX_SOURCE_DEPTH {
            eprint("ksh: source depth exceeded\n");
            return 2;
        }
        let saved_params = self.shell.params;
        let saved_lens = self.shell.param_lens;
        let saved_count = self.shell.param_count;
        self.shell.set_params_from_args(&cmd.args, 2);
        self.shell.source_depth += 1;
        let status = run_script_path(&mut *self.shell, cmd.args.text(1));
        self.shell.source_depth -= 1;
        self.shell.params = saved_params;
        self.shell.param_lens = saved_lens;
        self.shell.param_count = saved_count;
        status
    }

    fn run_eval_builtin(&mut self, cmd: &SimpleCommand) -> i32 {
        if self.shell.source_depth >= MAX_SOURCE_DEPTH {
            eprint("ksh: eval depth exceeded\n");
            return 2;
        }
        let mut text = [0u8; 2048];
        let mut len = 0usize;
        for index in 1..cmd.args.len() {
            if index > 1 {
                append_byte(&mut text, &mut len, b' ');
            }
            append_str(&mut text, &mut len, cmd.args.text(index));
        }
        self.shell.source_depth += 1;
        let status = execute_text(&mut *self.shell, &text[..len]);
        self.shell.source_depth -= 1;
        status
    }

    fn run_exec_builtin(&mut self, cmd: &SimpleCommand, in_child: bool) -> i32 {
        if cmd.args.len() < 2 {
            return 0;
        }
        let mut shifted = *cmd;
        shifted.args.shift_left();
        // Support the subset needed by the kash/kzsh launchers:
        //   exec -a NAME COMMAND [ARGS...]
        // COMMAND is resolved normally, but argv[0] passed to it is NAME.
        if shifted.args.len() >= 3 && shifted.args.text(0) == "-a" {
            let argv0 = shifted.args.text(1);
            // Resolve the real command first.
            let mut resolved = shifted;
            resolved.args.shift_left();
            resolved.args.shift_left();
            if let Some(status) = self.dispatch_nonexternal(&resolved, in_child) {
                self.shell.should_exit = true;
                self.shell.exit_status = status;
                return status;
            }
            // Keep the executable path in text(0) for lookup, then replace
            // it only for the execve argv vector.  exec_external_current
            // derives both from args[0], so use a dedicated path here.
            let command = resolved.args.text(0);
            let mut path = [0u8; 256];
            let mut plen = 0usize;
            if command.contains('/') {
                append_str(&mut path, &mut plen, command);
            } else {
                append_str(&mut path, &mut plen, "/bin/");
                append_str(&mut path, &mut plen, command);
            }
            let path_text = bytes_to_str(&path[..plen]);
            let mut argv_refs: [&str; MAX_ARGS + 1] = [""; MAX_ARGS + 1];
            argv_refs[0] = argv0;
            for index in 1..resolved.args.len() {
                let target = index;
                if target < argv_refs.len() {
                    argv_refs[target] = resolved.args.text(index);
                }
            }
            let mut env_holder: [&str; MAX_VARS + 1] = [""; MAX_VARS + 1];
            let env_count = env_refs(&self.shell, &mut env_holder);
            let env_slice = &env_holder[..env_count];
            let result = execve(path_text, &argv_refs[..resolved.args.len()], env_slice);
            if result == -8 {
                // ENOEXEC script: fall back to external handling with the
                // custom argv[0] preserved as far as the interpreter allows.
                let mut interp = Args::new();
                interp.push_str("/bin/ksh");
                interp.push_str(path_text);
                for index in 1..resolved.args.len() {
                    interp.push_str(resolved.args.text(index));
                }
                let mut irefs: [&str; MAX_ARGS + 1] = [""; MAX_ARGS + 1];
                for index in 0..interp.len() {
                    irefs[index] = interp.text(index);
                }
                let _ = execve("/bin/ksh", &irefs[..interp.len()], env_slice);
            }
            eprint("ksh: ");
            eprint(command);
            eprint(": cannot execute\n");
            exit(127);
        }
        if let Some(status) = self.dispatch_nonexternal(&shifted, in_child) {
            self.shell.should_exit = true;
            self.shell.exit_status = status;
            return status;
        }
        exec_external_current(&*self.shell, &shifted.args)
    }

    fn run_run_builtin(&mut self, cmd: &SimpleCommand, in_child: bool) -> i32 {
        if cmd.args.len() < 2 {
            eprint("usage: run <command> [args...]\n");
            return 2;
        }
        let mut shifted = *cmd;
        shifted.args.shift_left();
        if let Some(status) = self.dispatch_nonexternal(&shifted, in_child) {
            return status;
        }
        if in_child {
            exec_external_current(&*self.shell, &shifted.args);
        }
        fork_wait_external_current(&*self.shell, &shifted.args)
    }

    fn parse_compound(&mut self, run: bool) -> i32 {
        if self.peek_kind() == Some(TokenKind::LParen) {
            return self.parse_subshell(run);
        }
        let Some(token) = self.peek() else {
            return self.syntax_error("missing command");
        };
        let mut word = [0u8; 16];
        let count = token.text().len().min(15);
        word[..count].copy_from_slice(&token.text().as_bytes()[..count]);
        match bytes_to_str(&word[..count]) {
            "if" => self.parse_if(run),
            "while" => self.parse_while(run, false),
            "until" => self.parse_while(run, true),
            "for" => self.parse_for(run),
            "case" => self.parse_case(run),
            "{" => self.parse_brace(run),
            _ if self.function_def_ahead() => self.parse_function_def(run),
            _ => self.syntax_error("unsupported compound command"),
        }
    }

    fn parse_if(&mut self, run: bool) -> i32 {
        self.pos += 1; // if
        let cond = self.parse_list(&["then"], false, run);
        if self.shell.should_exit || self.shell.return_flag {
            return cond;
        }
        if !self.expect_word("then") {
            return self.syntax_error("if without then");
        }
        let mut branch_taken = false;
        let then_run = run && cond == 0;
        let mut status = self.parse_list(&["elif", "else", "fi"], false, then_run);
        if then_run {
            branch_taken = true;
        }
        if self.shell.should_exit || self.shell.return_flag {
            return status;
        }
        while self.at_word("elif") {
            self.pos += 1;
            let base_run = run && !branch_taken;
            let elif_cond = self.parse_list(&["then"], false, base_run);
            if self.shell.should_exit || self.shell.return_flag {
                return status;
            }
            if !self.expect_word("then") {
                return self.syntax_error("elif without then");
            }
            let branch_run = base_run && elif_cond == 0;
            let branch_status = self.parse_list(&["elif", "else", "fi"], false, branch_run);
            if branch_run {
                status = branch_status;
                branch_taken = true;
            }
            if self.shell.should_exit || self.shell.return_flag {
                return status;
            }
        }
        if self.at_word("else") {
            self.pos += 1;
            let else_run = run && !branch_taken;
            let else_status = self.parse_list(&["fi"], false, else_run);
            if else_run {
                status = else_status;
                branch_taken = true;
            }
            if self.shell.should_exit || self.shell.return_flag {
                return status;
            }
        }
        if !self.expect_word("fi") {
            return self.syntax_error("if without fi");
        }
        if !branch_taken && run {
            0
        } else {
            status
        }
    }

    fn parse_while(&mut self, run: bool, until: bool) -> i32 {
        self.pos += 1; // while / until
        let cond_start = self.pos;
        let mut cond = self.parse_list(&["do"], false, run);
        if self.shell.should_exit || self.shell.return_flag {
            return cond;
        }
        if !self.expect_word("do") {
            return self.syntax_error("while without do");
        }
        let body_start = self.pos;
        if !run {
            let _ = self.parse_list(&["done"], false, false);
            if !self.expect_word("done") {
                return self.syntax_error("while without done");
            }
            return 0;
        }
        let mut status = 0i32;
        let mut iterations = 0u32;
        self.shell.loop_depth = self.shell.loop_depth.saturating_add(1);
        self.shell.break_flag = false;
        self.shell.continue_flag = false;
        loop {
            let take_body = if until { cond != 0 } else { cond == 0 };
            if !take_body {
                // Condition false: the body must not run, but we still have
                // to consume it up to the loop's `done` so the trailing
                // expect_word("done") below finds the right token.  With the
                // condition false on the first check the parser is still at
                // body_start, and previously it broke out expecting `done`
                // right there -- producing "while without done" whenever a
                // redirect followed the loop.  parse_list(false) is a pure
                // parse (it respects `run` and never executes), so skipped
                // commands have no side effects.
                self.pos = body_start;
                let _ = self.parse_list(&["done"], false, false);
                break;
            }
            self.pos = body_start;
            status = self.parse_list(&["done"], false, true);
            iterations += 1;
            if self.shell.should_exit || self.shell.return_flag {
                self.shell.loop_depth -= 1;
                return status;
            }
            if self.shell.break_flag {
                self.shell.break_flag = false;
                if !self.expect_word("done") {
                    return self.syntax_error("while without done");
                }
                self.shell.loop_depth -= 1;
                return status;
            }
            if self.shell.continue_flag {
                self.shell.continue_flag = false;
                // Fall through and re-evaluate the condition below.  A
                // `continue` must re-test the condition (re-reading for
                // `while read`) instead of re-running the body with stale
                // state -- otherwise it loops forever on the same line.
            }
            if iterations >= 100_000 {
                eprint("ksh: loop iteration limit exceeded\n");
                self.shell.loop_depth -= 1;
                return 2;
            }
            self.pos = cond_start;
            cond = self.parse_list(&["do"], false, true);
            if self.shell.should_exit || self.shell.return_flag {
                self.shell.loop_depth -= 1;
                return status;
            }
            if !self.expect_word("do") {
                self.syntax_error("while without do");
                self.shell.loop_depth -= 1;
                return 2;
            }
        }
        self.shell.loop_depth -= 1;
        if !self.expect_word("done") {
            return self.syntax_error("while without done");
        }
        status
    }

    fn parse_for(&mut self, run: bool) -> i32 {
        self.pos += 1; // for
        self.skip_seps();
        let Some(var_token) = self.peek().cloned() else {
            return self.syntax_error("for without variable");
        };
        if var_token.kind != TokenKind::Word || !valid_name(var_token.text().as_bytes()) {
            return self.syntax_error("for with bad variable");
        }
        let mut var_name = [0u8; 64];
        let var_count = var_token.text().len().min(63);
        var_name[..var_count].copy_from_slice(&var_token.text().as_bytes()[..var_count]);
        let var_text = bytes_to_str(&var_name[..var_count]);
        self.pos += 1;
        self.skip_seps();

        let mut values = Args::new();
        let mut expand_failed = false;
        if self.consume_word("in") {
            while matches!(self.peek_kind(), Some(TokenKind::Word)) {
                if run {
                    let raw = self.peek().unwrap().text();
                    let mut owned = [0u8; MAX_WORD];
                    let count = raw.len().min(MAX_WORD - 1);
                    owned[..count].copy_from_slice(&raw.as_bytes()[..count]);
                    if !expand_word_to_args(&*self.shell, bytes_to_str(&owned[..count]), &mut values) {
                        expand_failed = true;
                    }
                }
                self.pos += 1;
            }
        } else if run {
            for index in 0..self.shell.param_count as usize {
                let bytes = &self.shell.params[index][..self.shell.param_lens[index] as usize];
                let mut owned = [0u8; 128];
                owned[..bytes.len()].copy_from_slice(bytes);
                values.push_bytes(&owned[..bytes.len()]);
            }
        }
        self.skip_seps();
        if !self.expect_word("do") {
            return self.syntax_error("for without do");
        }
        let body_start = self.pos;
        if !run || values.len() == 0 {
            let _ = self.parse_list(&["done"], false, false);
            if self.shell.should_exit || self.shell.return_flag {
                return 0;
            }
            if !self.expect_word("done") {
                return self.syntax_error("for without done");
            }
            return if expand_failed { 2 } else { 0 };
        }
        if expand_failed {
            let _ = self.parse_list(&["done"], false, false);
            if !self.expect_word("done") {
                return self.syntax_error("for without done");
            }
            return 2;
        }
        let mut status = 0i32;
        self.shell.loop_depth = self.shell.loop_depth.saturating_add(1);
        self.shell.break_flag = false;
        self.shell.continue_flag = false;
        for index in 0..values.len() {
            let mut value_buf = [0u8; 128];
            let bytes = values.bytes(index);
            value_buf[..bytes.len()].copy_from_slice(bytes);
            self.shell.set_var(var_text, bytes_to_str(&value_buf[..bytes.len()]));
            self.pos = body_start;
            status = self.parse_list(&["done"], false, true);
            if self.shell.should_exit || self.shell.return_flag {
                self.shell.loop_depth -= 1;
                return status;
            }
            if self.shell.break_flag {
                self.shell.break_flag = false;
                if !self.expect_word("done") {
                    return self.syntax_error("for without done");
                }
                self.shell.loop_depth -= 1;
                return status;
            }
            if self.shell.continue_flag {
                self.shell.continue_flag = false;
                continue;
            }
        }
        self.shell.loop_depth -= 1;
        if !self.expect_word("done") {
            return self.syntax_error("for without done");
        }
        status
    }

    fn parse_case(&mut self, run: bool) -> i32 {
        self.pos += 1; // case
        if self.at_eof() {
            return self.syntax_error("case without subject");
        }
        let mut subject = [0u8; 128];
        let mut subject_len = 0usize;
        if run {
            let raw = self.peek().unwrap().text();
            let mut dummy = false;
            if !expand_fragment(&*self.shell, raw.as_bytes(), &mut subject, &mut subject_len, &mut dummy) {
                return self.syntax_error("bad case subject");
            }
        }
        self.pos += 1;
        self.skip_seps();
        if !self.expect_word("in") {
            return self.syntax_error("case without in");
        }
        let mut executed = false;
        let mut status = 0i32;
        loop {
            self.skip_seps();
            if self.consume_word("esac") {
                break;
            }
            // `done` closing an enclosing while/for is not a case pattern:
            // hand it back so the loop terminates cleanly (this matters when
            // a redirect follows the loop's `done`).
            if self.shell.loop_depth > 0 && self.at_word("done") {
                return status;
            }
            if self.at_eof() {
                return self.syntax_error("case without esac");
            }
            if self.peek_kind() == Some(TokenKind::LParen) {
                self.pos += 1;
            }
            let mut patterns = Args::new();
            loop {
                if self.at_eof() {
                    return self.syntax_error("case pattern without )");
                }
                match self.peek_kind() {
                    Some(TokenKind::RParen) => {
                        self.pos += 1;
                        break;
                    }
                    Some(TokenKind::Pipe) => {
                        self.pos += 1;
                    }
                    Some(TokenKind::Word) => {
                        if run {
                            let raw = self.peek().unwrap().text();
                            let mut buffer = [0u8; 128];
                            let mut len = 0usize;
                            let mut dummy = false;
                            if !expand_fragment(&*self.shell, raw.as_bytes(), &mut buffer, &mut len, &mut dummy) {
                                return self.syntax_error("bad case pattern");
                            }
                            patterns.push_bytes(&buffer[..len]);
                        }
                        self.pos += 1;
                    }
                    _ => return self.syntax_error("bad case pattern"),
                }
            }
            let matched = run
                && !executed
                && (0..patterns.len()).any(|index| fnmatch(patterns.bytes(index), &subject[..subject_len]));
            let branch_status = self.parse_list(&["esac"], true, matched);
            if matched {
                status = branch_status;
                executed = true;
            }
            if self.shell.should_exit || self.shell.return_flag {
                return status;
            }
            if self.peek_kind() == Some(TokenKind::DoubleSemi) {
                self.pos += 1;
                continue;
            }
            if self.at_word("esac") {
                continue;
            }
            if self.at_eof() {
                return self.syntax_error("case without esac");
            }
            return self.syntax_error("case branch without ;;");
        }
        status
    }

    fn parse_brace(&mut self, run: bool) -> i32 {
        self.pos += 1; // {
        let status = self.parse_list(&["}"], false, run);
        if self.shell.should_exit || self.shell.return_flag {
            return status;
        }
        if !self.expect_word("}") {
            return self.syntax_error("brace group without }");
        }
        status
    }

    fn parse_subshell(&mut self, run: bool) -> i32 {
        self.pos += 1; // (
        let body_start = self.pos;
        let mut depth = 1i32;
        let mut case_depth = 0i32;
        let mut index = self.pos;
        let mut found = false;
        while index < self.tokens.len() {
            let token = &self.tokens[index];
            if token.kind == TokenKind::LParen {
                depth += 1;
            } else if token.kind == TokenKind::RParen {
                if case_depth == 0 {
                    depth -= 1;
                    if depth == 0 {
                        found = true;
                        break;
                    }
                }
            } else if token.is_word("case") {
                case_depth += 1;
            } else if token.is_word("esac") && case_depth > 0 {
                case_depth -= 1;
            }
            index += 1;
        }
        if !found {
            return self.syntax_error("subshell without )");
        }
        let body_end = index;
        self.pos = index + 1;
        if !run {
            return 0;
        }
        let pid = fork();
        if pid == 0 {
            let body = &self.tokens[body_start..body_end];
            let mut child = Parser { tokens: body, pos: 0, shell: &mut *self.shell };
            let status = child.parse_list(&[], false, true);
            exit(status);
        }
        if pid < 0 {
            eprint("ksh: fork failed\n");
            return 1;
        }
        wait_status()
    }

    fn parse_function_def(&mut self, run: bool) -> i32 {
        let Some(name_token) = self.peek().cloned() else {
            return self.syntax_error("bad function definition");
        };
        let mut name = [0u8; 32];
        let count = name_token.text().len().min(31);
        name[..count].copy_from_slice(&name_token.text().as_bytes()[..count]);
        self.pos += 3; // name ( )
        self.skip_seps();
        if !self.expect_word("{") {
            return self.syntax_error("function without {");
        }
        let body_start = self.pos;
        let mut depth = 1i32;
        let mut index = self.pos;
        let mut found = false;
        while index < self.tokens.len() {
            let token = &self.tokens[index];
            if token.is_word("{") {
                depth += 1;
            } else if token.is_word("}") {
                depth -= 1;
                if depth == 0 {
                    found = true;
                    break;
                }
            }
            index += 1;
        }
        if !found {
            return self.syntax_error("function without }");
        }
        let body_end = index;
        self.pos = index + 1;
        if run {
            let def = FunctionDef { name, len: count as u8, start: body_start as u16, end: body_end as u16 };
            let mut replaced = false;
            for slot in 0..self.shell.function_count as usize {
                if bytes_to_str(&self.shell.functions[slot].name[..self.shell.functions[slot].len as usize])
                    == bytes_to_str(&name[..count])
                {
                    self.shell.functions[slot] = def;
                    replaced = true;
                    break;
                }
            }
            if !replaced {
                if (self.shell.function_count as usize) < MAX_FUNCTIONS {
                    self.shell.functions[self.shell.function_count as usize] = def;
                    self.shell.function_count += 1;
                } else {
                    eprint("ksh: too many functions\n");
                    return 2;
                }
            }
        }
        0
    }
}

// ---------------------------------------------------------------------------
// Script input, execute_text and entry point
// ---------------------------------------------------------------------------

struct CompleteScanner {
    if_count: i32,
    loop_count: i32,
    case_count: i32,
    brace_count: i32,
    paren_count: i32,
    cmd_start: bool,
    ends_op: bool,
    word: [u8; 24],
    word_len: usize,
    has_word: bool,
    word_quoted: bool,
}

impl CompleteScanner {
    fn new() -> Self {
        Self {
            if_count: 0,
            loop_count: 0,
            case_count: 0,
            brace_count: 0,
            paren_count: 0,
            cmd_start: true,
            ends_op: false,
            word: [0; 24],
            word_len: 0,
            has_word: false,
            word_quoted: false,
        }
    }

    fn flush_word(&mut self) {
        if !self.has_word {
            return;
        }
        if !self.word_quoted {
            match &self.word[..self.word_len] {
                b"if" if self.cmd_start => {
                    self.if_count += 1;
                    self.cmd_start = true;
                }
                b"fi" if self.cmd_start => {
                    if self.if_count > 0 {
                        self.if_count -= 1;
                    }
                    self.cmd_start = false;
                }
                b"for" if self.cmd_start => {
                    self.loop_count += 1;
                    self.cmd_start = false;
                }
                b"while" | b"until" if self.cmd_start => {
                    self.loop_count += 1;
                    self.cmd_start = true;
                }
                b"done" if self.cmd_start => {
                    if self.loop_count > 0 {
                        self.loop_count -= 1;
                    }
                    self.cmd_start = false;
                }
                b"case" if self.cmd_start => {
                    self.case_count += 1;
                    self.cmd_start = false;
                }
                b"esac" if self.cmd_start => {
                    if self.case_count > 0 {
                        self.case_count -= 1;
                    }
                    self.cmd_start = false;
                }
                b"then" | b"do" | b"else" | b"elif" if self.cmd_start => {
                    self.cmd_start = true;
                }
                _ => {
                    self.cmd_start = false;
                }
            }
        } else {
            self.cmd_start = false;
        }
        self.word_len = 0;
        self.has_word = false;
        self.word_quoted = false;
        self.ends_op = false;
    }
}

fn command_complete(input: &[u8]) -> bool {
    let mut scanner = CompleteScanner::new();
    let mut state = 0u8; // 0 normal, 1 single, 2 double, 3 comment
    let mut escaped = false;
    for &byte in input {
        if state == 3 {
            if byte == b'\n' {
                state = 0;
                scanner.cmd_start = true;
                scanner.ends_op = false;
            }
            continue;
        }
        if escaped {
            escaped = false;
            if state == 0 && byte != b'\n' {
                scanner.has_word = true;
                scanner.word_quoted = true;
                if scanner.word_len < scanner.word.len() {
                    scanner.word[scanner.word_len] = byte;
                    scanner.word_len += 1;
                }
            }
            continue;
        }
        if state == 1 {
            if byte == b'\'' {
                state = 0;
            }
            continue;
        }
        if state == 2 {
            if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                state = 0;
            }
            continue;
        }
        match byte {
            b'\\' => {
                escaped = true;
                scanner.has_word = true;
            }
            b'\'' => {
                state = 1;
                scanner.has_word = true;
                scanner.word_quoted = true;
            }
            b'"' => {
                state = 2;
                scanner.has_word = true;
                scanner.word_quoted = true;
            }
            b'#' if !scanner.has_word => {
                state = 3;
            }
            b' ' | b'\t' | b'\r' => scanner.flush_word(),
            b'\n' | b';' => {
                scanner.flush_word();
                scanner.cmd_start = true;
                scanner.ends_op = false;
            }
            b'|' | b'&' => {
                scanner.flush_word();
                scanner.cmd_start = true;
                scanner.ends_op = true;
            }
            b'<' | b'>' => {
                scanner.flush_word();
                scanner.cmd_start = false;
                scanner.ends_op = true;
            }
            b'(' => {
                scanner.flush_word();
                scanner.paren_count += 1;
                scanner.ends_op = false;
            }
            b')' => {
                scanner.flush_word();
                if scanner.paren_count > 0 {
                    scanner.paren_count -= 1;
                }
                scanner.cmd_start = false;
                scanner.ends_op = false;
            }
            b'{' if !scanner.has_word => {
                scanner.brace_count += 1;
                scanner.cmd_start = true;
                scanner.ends_op = false;
            }
            b'}' if !scanner.has_word => {
                if scanner.brace_count > 0 {
                    scanner.brace_count -= 1;
                }
                scanner.cmd_start = false;
                scanner.ends_op = false;
            }
            _ => {
                scanner.has_word = true;
                if scanner.word_len < scanner.word.len() {
                    scanner.word[scanner.word_len] = byte;
                    scanner.word_len += 1;
                }
            }
        }
    }
    scanner.flush_word();
    (state == 0 || state == 3)
        && !escaped
        && scanner.if_count == 0
        && scanner.loop_count == 0
        && scanner.case_count == 0
        && scanner.brace_count == 0
        && scanner.paren_count == 0
        && !scanner.ends_op
}

/// Token tables for nested `execute_text` calls (source/eval/functions).
///
/// A token table is ~100 KiB at MAX_TOKENS, so keeping one on the stack per
/// nesting level overflowed the 64 KiB user stack as soon as a script used
/// an `if` block.  The shell is single-threaded, so one table per depth
/// lives in static storage instead; forked children inherit a private copy
/// of the depth.  Depth 4 covers source/eval nesting in practice while
/// keeping the static tables near 400 KiB of BSS.
const MAX_EXEC_DEPTH: usize = 4;
static mut EXEC_TOKENS: [[Token; MAX_TOKENS]; MAX_EXEC_DEPTH] =
    [[Token::EMPTY; MAX_TOKENS]; MAX_EXEC_DEPTH];
static mut EXEC_TOKEN_DEPTH: usize = 0;

fn execute_text(shell: &mut Shell, input: &[u8]) -> i32 {
    // SAFETY: single-threaded; the depth slot is exclusively ours until we
    // restore the depth counter below, and nested executions use later slots.
    let (depth, tokens) = unsafe {
        let depth = EXEC_TOKEN_DEPTH;
        if depth >= MAX_EXEC_DEPTH {
            eprint("ksh: execution nesting too deep\n");
            return 2;
        }
        EXEC_TOKEN_DEPTH = depth + 1;
        (depth, &mut EXEC_TOKENS[depth])
    };
    let count = lex(input, tokens);
    if count == usize::MAX {
        // lex() already reported the token overflow; refuse to parse the
        // truncated prefix instead of failing later with a confusing error.
        unsafe {
            EXEC_TOKEN_DEPTH = depth;
        }
        return 2;
    }
    let mut parser = Parser { tokens: &tokens[..count], pos: 0, shell };
    let status = parser.parse_list(&[], false, true);
    // SAFETY: we still own this depth slot; restoring it makes the table
    // available to the next sibling execution at this level.
    unsafe {
        EXEC_TOKEN_DEPTH = depth;
    }
    status
}

fn read_raw_line(fd: i64, buffer: &mut [u8]) -> Option<usize> {
    if fd == 0 {
        // stdin: the kernel's canonical-mode sys_read accumulates the edited
        // line between keystrokes (backspace/DEL and echo).  Reading one byte
        // at a time would start a fresh edit buffer per read and discard
        // backspaces, so request the whole line in one syscall.
        let read = read_fd(fd, buffer);
        if read <= 0 {
            return None;
        }
        let mut count = read as usize;
        // Canonical mode terminates the line with '\n'.
        while count > 0 && (buffer[count - 1] == b'\n' || buffer[count - 1] == b'\r') {
            count -= 1;
        }
        return Some(count);
    }
    // Script files: read exactly one line at a time.  A bulk read here would
    // swallow several lines (and their '#...' comments) into a single
    // command block, breaking the parser.
    let mut count = 0usize;
    let mut seen = false;
    loop {
        let mut one = [0u8; 1];
        let read = read_fd(fd, &mut one);
        if read <= 0 {
            break;
        }
        seen = true;
        let byte = one[0];
        if count < buffer.len() {
            buffer[count] = byte;
            count += 1;
        }
        if byte == b'\n' {
            break;
        }
    }
    if seen {
        Some(count)
    } else {
        None
    }
}

/// Process-wide shell flavor set at startup (0=ksh, 1=kzsh, 2=kash).
static mut SHELL_FLAVOR: u8 = 0;

fn print_prompt() {
    let mut buffer = [0u8; 256];
    // Flavor comes from SHELL_FLAVOR (set from argv[0] / the environment
    // by the kash/kzsh launchers at startup).
    let flavor = match unsafe { core::ptr::addr_of!(SHELL_FLAVOR).read() } {
        1 => "kzsh",
        2 => "kash",
        _ => "ksh",
    };
    print(flavor);
    if let Ok(len) = getcwd(&mut buffer) {
        if !(len == 1 && buffer[0] == b'/') {
            print(":");
            write_all(1, &buffer[..len]);
        }
    }
    print("> ");
}

/// Accumulation buffer for `run_fd`: a full command block can span many
/// lines, and MAX_COMMAND bytes on the (256 KiB) user stack per nesting
/// level is wasteful.  The shell is single-threaded and `run_fd` never
/// re-enters itself on the same fd, so one static buffer is enough;
/// forked children inherit a private copy.
static mut RUN_FD_COMMAND: [u8; MAX_COMMAND] = [0u8; MAX_COMMAND];

fn run_fd(shell: &mut Shell, fd: i64, interactive: bool) -> i32 {
    // SAFETY: single-threaded; nested sourced scripts run on a child
    // frame after this buffer's contents have been handed to execute_text,
    // and script nesting depth is bounded by MAX_SOURCE_DEPTH.
    let command: &mut [u8; MAX_COMMAND] = unsafe { &mut *core::ptr::addr_of_mut!(RUN_FD_COMMAND) };
    let mut len = 0usize;
    let mut status = shell.last_status;
    loop {
        if interactive {
            if len == 0 {
                print_prompt();
            } else {
                print("> ");
            }
        }
        let mut line = [0u8; MAX_LINE];
        let Some(line_len) = read_raw_line(fd, &mut line) else {
            break;
        };
        if len + line_len > MAX_COMMAND {
            // Do not execute the accumulated partial block: parsing a
            // truncated `if` body would only report a misleading
            // "if without fi".  Clear it and fail the whole source unit.
            eprint("ksh: command too long\n");
            status = 2;
            shell.last_status = status;
            len = 0;
            break;
        }
        command[len..len + line_len].copy_from_slice(&line[..line_len]);
        len += line_len;
        if len == 0 || command[len - 1] != b'\n' {
            if len < MAX_COMMAND {
                command[len] = b'\n';
                len += 1;
            }
        }
        if !command_complete(&command[..len]) {
            continue;
        }
        status = execute_text(shell, &command[..len]);
        shell.last_status = status;
        len = 0;
        if shell.should_exit {
            break;
        }
    }
    if len > 0 && !shell.should_exit {
        status = execute_text(shell, &command[..len]);
        shell.last_status = status;
    }
    status
}

fn run_script_path(shell: &mut Shell, path: &str) -> i32 {
    let mut buffer = [0u8; 256];
    let nul = nul_path(path, &mut buffer);
    let fd = open_read(nul);
    if fd < 0 {
        eprint("ksh: ");
        eprint(path);
        eprint(": cannot open\n");
        return 1;
    }
    let status = run_fd(shell, fd, false);
    close(fd);
    status
}

fn init_shell(argc: u64, argv: *const *const u8, envp: *const *const u8) -> Shell {
    let mut shell = Shell::new();
    shell.set_var("PATH", "/bin");
    shell.set_var("HOME", "/");
    shell.set_var("SHELL", "/bin/ksh");
    shell.set_program(get_arg(argv, 0).unwrap_or("/bin/ksh"));
    // Reserve the flavor slot first: on hosts with a large environment
    // the 64-entry table may already be full by the time the flavor is
    // applied below, and a dropped SHELL_FLAVOR would silently lose the
    // kash/kzsh personality.
    shell.set_var("SHELL_FLAVOR", "");
    let mut env_overflow_warned = false;
    for index in 0..MAX_VARS {
        let Some(entry) = get_env(envp, index) else {
            break;
        };
        if entry.is_empty() {
            break;
        }
        // Import silently; if the inherited environment has more entries
        // than the table holds, warn exactly once instead of once per name.
        if !shell.set_var_entry_inner(entry.as_bytes(), true, true) && !env_overflow_warned {
            env_overflow_warned = true;
            eprint("ksh: warning: inherited environment has more than 64 variables; extras ignored\n");
        }
    }
    // Flavor selection: argv[0] basename wins (kash/kzsh symlinks or
    // copies); otherwise the SHELL_FLAVOR variable imported from the
    // environment (exported by the launcher scripts, which exec
    // `/bin/ksh` directly).  Default is plain ksh.
    {
        let prog = get_arg(argv, 0).unwrap_or("");
        let base = prog.rsplit('/').next().unwrap_or(prog);
        let from_argv0 = if base == "kzsh" {
            1
        } else if base == "kash" {
            2
        } else {
            0
        };
        let flavor = if from_argv0 != 0 {
            from_argv0
        } else {
            shell.flavor()
        };
        // SAFETY: single-threaded startup, before any prompt is printed.
        unsafe {
            core::ptr::addr_of_mut!(SHELL_FLAVOR).write(flavor);
        }
        // The slot is already reserved, so these updates cannot overflow.
        if flavor == 1 {
            shell.set_var_exported("SHELL_FLAVOR", "kzsh");
        } else if flavor == 2 {
            shell.set_var_exported("SHELL_FLAVOR", "kash");
        }
    }
    shell.set_params_from_argv(argc, argv, 1);
    let mut cwd = [0u8; 256];
    if let Ok(len) = getcwd(&mut cwd) {
        shell.set_var("PWD", bytes_to_str(&cwd[..len]));
    }
    shell
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8, envp: *const *const u8) -> ! {
    let mut shell = init_shell(argc, argv, envp);
    if argc == 0 {
        exit(2);
    }

    let script_start: Option<usize>;
    if let Some(first) = get_arg(argv, 1) {
        match first {
            "-c" => {
                let Some(command) = get_arg(argv, 2) else {
                    eprint("usage: ksh -c <command> [name [args...]]\n");
                    exit(2);
                };
                if argc > 3 {
                    if let Some(name) = get_arg(argv, 3) {
                        shell.set_program(name);
                    }
                    shell.set_params_from_argv(argc, argv, 4);
                } else {
                    shell.set_params_from_argv(argc, argv, 4);
                }
                let status = execute_text(&mut shell, command.as_bytes());
                exit(if shell.should_exit { shell.exit_status } else { status });
            }
            "-i" | "--interactive" => {
                shell.set_params_from_argv(argc, argv, 2);
                let status = run_fd(&mut shell, 0, true);
                exit(if shell.should_exit { shell.exit_status } else { status });
            }
            "--" => {
                if argc <= 2 {
                    shell.set_params_from_argv(argc, argv, 2);
                    let status = run_fd(&mut shell, 0, true);
                    exit(if shell.should_exit { shell.exit_status } else { status });
                }
                script_start = Some(2);
            }
            "-" => {
                shell.set_params_from_argv(argc, argv, 2);
                let status = run_fd(&mut shell, 0, false);
                exit(if shell.should_exit { shell.exit_status } else { status });
            }
            _ if first.starts_with('-') => {
                eprint("usage: ksh [-i] [-c command] [script [args...]]\n");
                exit(2);
            }
            _ => {
                script_start = Some(1);
            }
        }
    } else {
        let status = run_fd(&mut shell, 0, true);
        exit(if shell.should_exit { shell.exit_status } else { status });
    }

    if let Some(start) = script_start {
        let Some(path) = get_arg(argv, start) else {
            exit(2);
        };
        shell.set_program(path);
        shell.set_params_from_argv(argc, argv, start + 1);
        let status = run_script_path(&mut shell, path);
        exit(if shell.should_exit { shell.exit_status } else { status });
    }
    exit(2)
}
