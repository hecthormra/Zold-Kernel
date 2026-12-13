//! Native `login`: authenticate against `/etc/shadow` with SHA-512-crypt.
//!
//! The account database uses the traditional colon-separated format:
//!
//! ```text
//! /etc/shadow:  name:$6$[rounds=N$]salt$digest:...
//! /etc/passwd:  name:x:uid:gid:gecos:home:shell
//! ```
//!
//! This program is deliberately fail-closed: a missing or unreadable shadow
//! file, an unknown user, a locked (`!`/`*`) entry, or a wrong password all
//! end with a non-zero exit after three attempts.  On success it resolves the
//! account in `/etc/passwd`, drops privileges with `setgroups`/`setgid`/
//! `setuid`, and execs the user's shell with `HOME`/`USER` set.

#![no_std]
#![no_main]

use zoldrt::*;

const MAX_USER: usize = 32;
const MAX_PASSWORD: usize = 256;
const MAX_SHADOW: usize = 4096;
const ATTEMPTS: usize = 3;

fn read_flags(termios: &[u8; TERMIOS_SIZE], offset: usize) -> u32 {
    u32::from_le_bytes([
        termios[offset],
        termios[offset + 1],
        termios[offset + 2],
        termios[offset + 3],
    ])
}

fn write_flags(termios: &mut [u8; TERMIOS_SIZE], offset: usize, value: u32) {
    termios[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

/// Prompt and read a line.  When `hidden` is set, console echo is disabled
/// for the duration of the read and restored afterwards.
fn prompt(label: &str, buffer: &mut [u8], hidden: bool) -> usize {
    print(label);
    let mut saved = [0u8; TERMIOS_SIZE];
    let have_termios = tcgetattr(0, &mut saved) == 0;
    if hidden && have_termios {
        let mut quiet = saved;
        let flags = read_flags(&quiet, TERMIOS_LFLAG) & !TERM_ECHO;
        write_flags(&mut quiet, TERMIOS_LFLAG, flags);
        let _ = tcsetattr(0, &quiet);
    }
    let count = read_line(0, buffer);
    if hidden && have_termios {
        let _ = tcsetattr(0, &saved);
        print("\n");
    }
    count
}

/// Find `name` in the shadow text and return its password field.
fn lookup_hash<'a>(shadow: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    for line in shadow.split(|&byte| byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let mut fields = line.split(|&byte| byte == b':');
        let Some(user) = fields.next() else {
            continue;
        };
        if user != name {
            continue;
        }
        return fields.next();
    }
    None
}

fn read_shadow(buffer: &mut [u8; MAX_SHADOW]) -> isize {
    let mut path = [0u8; 32];
    let path = cstr(b"/etc/shadow", &mut path);
    let fd = open_read(path);
    if fd < 0 {
        return -1;
    }
    let read = read_fd(fd, buffer);
    close(fd);
    read as isize
}

fn read_passwd(buffer: &mut [u8; MAX_SHADOW]) -> isize {
    let mut path = [0u8; 32];
    let path = cstr(b"/etc/passwd", &mut path);
    let fd = open_read(path);
    if fd < 0 {
        return -1;
    }
    let read = read_fd(fd, buffer);
    close(fd);
    read as isize
}

/// One account record resolved from `/etc/passwd`.
struct Account<'a> {
    uid: u32,
    gid: u32,
    home: &'a [u8],
    shell: &'a [u8],
}

fn parse_decimal(field: &[u8]) -> Option<u32> {
    let mut value: u32 = 0;
    let mut seen = false;
    for &byte in field {
        if !(b'0'..=b'9').contains(&byte) {
            return None;
        }
        seen = true;
        value = value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))?;
    }
    if seen {
        Some(value)
    } else {
        None
    }
}

/// Find `name` in passwd text and return its ids, home and shell.
fn lookup_account<'a>(passwd: &'a [u8], name: &[u8]) -> Option<Account<'a>> {
    for line in passwd.split(|&byte| byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let mut fields = line.split(|&byte| byte == b':');
        if fields.next() != Some(name) {
            continue;
        }
        // A malformed account line is skipped; if no well-formed entry
        // matches, the caller still fails closed below.
        let Some(_password) = fields.next() else { continue };
        let Some(uid) = fields.next().and_then(parse_decimal) else {
            continue;
        };
        let Some(gid) = fields.next().and_then(parse_decimal) else {
            continue;
        };
        let _gecos = fields.next();
        let home = fields.next().unwrap_or(b"/");
        let shell = fields.next().unwrap_or(b"/bin/ksh");
        let home = if home.is_empty() { b"/" as &[u8] } else { home };
        let shell = if shell.is_empty() {
            b"/bin/ksh" as &[u8]
        } else {
            shell
        };
        return Some(Account {
            uid,
            gid,
            home,
            shell,
        });
    }
    None
}

/// Build `"KEY=value"` into `buffer` and return it as text.
fn env_entry<'a>(key: &str, value: &[u8], buffer: &'a mut [u8; 160]) -> &'a str {
    let mut len = 0usize;
    for &byte in key.as_bytes() {
        buffer[len] = byte;
        len += 1;
    }
    buffer[len] = b'=';
    len += 1;
    let take = value.len().min(buffer.len() - 1 - len);
    buffer[len..len + take].copy_from_slice(&value[..take]);
    len += take;
    core::str::from_utf8(&buffer[..len]).unwrap_or("")
}

#[no_mangle]
pub extern "C" fn _start_rust(_argc: u64, _argv: *const *const u8) -> ! {
    let mut shadow = [0u8; MAX_SHADOW];
    let read = read_shadow(&mut shadow);
    if read <= 0 {
        eprint("login: cannot read /etc/shadow\n");
        exit(1);
    }
    let shadow = &shadow[..read as usize];

    for _ in 0..ATTEMPTS {
        let mut user = [0u8; MAX_USER];
        let mut password = [0u8; MAX_PASSWORD];

        let user_len = prompt("zold login: ", &mut user, false);
        if user_len == 0 {
            print("login: empty user name\n");
            continue;
        }
        let user = &user[..user_len];
        let password_len = prompt("Password: ", &mut password, true);
        let password = &password[..password_len];

        let Some(stored) = lookup_hash(shadow, user) else {
            eprint("login: unknown user or locked account\n");
            continue;
        };
        if sha512crypt::verify(password, stored) {
            print("Welcome, ");
            write_all(1, user);
            print("\n");

            // Resolve ids/home/shell, then drop privileges before exec.
            // Any failure here is fatal: never hand a shell to an account
            // whose credentials could not be applied.
            let mut passwd = [0u8; MAX_SHADOW];
            let read = read_passwd(&mut passwd);
            let account = if read > 0 {
                lookup_account(&passwd[..read as usize], user)
            } else {
                None
            };
            let Some(account) = account else {
                eprint("login: account not found in /etc/passwd\n");
                exit(1);
            };
            let shell = core::str::from_utf8(account.shell).unwrap_or("/bin/ksh");

            let groups = [account.gid];
            let dropped = setgroups(&groups) >= 0
                && setgid(account.gid) >= 0
                && setuid(account.uid) >= 0;
            if !dropped {
                eprint("login: cannot assume the account identities\n");
                exit(1);
            }

            let mut home_env = [0u8; 160];
            let mut user_env = [0u8; 160];
            let mut logname_env = [0u8; 160];
            let home_text = env_entry("HOME", account.home, &mut home_env);
            let user_text = env_entry("USER", user, &mut user_env);
            let logname_text = env_entry("LOGNAME", user, &mut logname_env);
            let argv: [&str; 1] = [shell];
            let envp: [&str; 4] = ["PATH=/bin", home_text, user_text, logname_text];
            let result = execve(shell, &argv, &envp);
            eprint("login: cannot exec ");
            eprint(shell);
            print(" (error ");
            let mut digits = [0u8; 20];
            let mut value = if result < 0 { (-result) as u64 } else { result as u64 };
            let mut at = digits.len();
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
            print(")\n");
            exit(127);
        }
        eprint("login: incorrect password\n");
    }

    exit(1)
}

/// NUL-terminate `text` in `buffer` and return the C string.
fn cstr<'a>(text: &[u8], buffer: &'a mut [u8]) -> &'a [u8] {
    let count = text.len().min(buffer.len() - 1);
    buffer[..count].copy_from_slice(&text[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}
