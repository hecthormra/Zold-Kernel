//! Native `mkdir` (zoldos-coreutils): create directories.
#![no_std]
#![no_main]

use zoldrt::*;

fn cpath<'a>(text: &str, buffer: &'a mut [u8; 256]) -> &'a [u8] {
    let count = text.len().min(buffer.len().saturating_sub(1));
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

/// Create every component of `path`, ignoring components that already exist.
fn make_parents(path: &str) -> i32 {
    const EEXIST: i32 = -17;
    let mut buffer = [0u8; 256];
    let mut length = 0usize;
    if path.starts_with('/') {
        buffer[0] = b'/';
        length = 1;
    }
    let mut status = 0i32;
    for component in path.split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        if length + component.len() + 1 >= buffer.len() {
            return -36; // ENAMETOOLONG
        }
        if length > 0 && buffer[length - 1] != b'/' {
            buffer[length] = b'/';
            length += 1;
        }
        buffer[length..length + component.len()].copy_from_slice(component.as_bytes());
        length += component.len();
        buffer[length] = 0;
        let result = mkdir(&buffer[..=length], 0o755) as i32;
        if result < 0 && result != EEXIST {
            {
                let mut probe = [0u8; 256];
                probe[..=length].copy_from_slice(&buffer[..=length]);
                // `mkdir -p` on an existing directory is success, whatever
                // errno the host/kernel reports for it (some return EACCES
                // style errors for the root or a read-only parent).  Only a
                // missing component, or one that is not a directory, fails.
                let mode = stat_mode(&probe[..=length]);
                if mode < 0 || mode & 0o170000 != 0o040000 {
                    return result;
                }
            }
        }
        status = 0;
    }
    status
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut parents = false;
    let mut status = 0i32;
    for index in 1..argc as usize {
        let Some(argument) = get_arg(argv, index) else {
            continue;
        };
        if argument == "-p" {
            parents = true;
            continue;
        }
        let mut path_buf = [0u8; 256];
        let path = cpath(argument, &mut path_buf);
        let result = if parents {
            make_parents(argument)
        } else {
            mkdir(path, 0o755) as i32
        };
        if result < 0 {
            eprint("mkdir: ");
            eprint(argument);
            eprint(": cannot create\n");
            status = 1;
        }
    }
    if argc <= 1 {
        eprint("usage: mkdir [-p] <path>...\n");
        status = 1;
    }
    exit(status)
}
