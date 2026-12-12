//! Native `cat` (zoldos-coreutils): copy files (or stdin) to stdout.
#![no_std]
#![no_main]

use zoldrt::*;

fn copy_fd(fd: i64) -> i32 {
    let mut buffer = [0u8; 512];
    loop {
        let count = read_fd(fd, &mut buffer);
        if count < 0 {
            return 1;
        }
        if count == 0 {
            return 0;
        }
        write_all(1, &buffer[..count as usize]);
    }
}

fn cpath<'a>(text: &str, buffer: &'a mut [u8; 256]) -> &'a [u8] {
    let count = text.len().min(buffer.len().saturating_sub(1));
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    if argc <= 1 {
        exit(copy_fd(0));
    }
    let mut status = 0;
    let mut path_buf = [0u8; 256];
    for index in 1..argc as usize {
        let Some(arg) = get_arg(argv, index) else {
            continue;
        };
        let path = cpath(arg, &mut path_buf);
        let fd = open_read(path);
        if fd < 0 {
            eprint("cat: ");
            eprint(arg);
            eprint(": cannot open\n");
            status = 1;
            continue;
        }
        if copy_fd(fd) != 0 {
            status = 1;
        }
        close(fd);
    }
    exit(status)
}
