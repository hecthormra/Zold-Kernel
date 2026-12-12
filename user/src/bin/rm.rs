//! Native `rm` (zoldos-coreutils): remove files and empty directories.
#![no_std]
#![no_main]

use zoldrt::*;

fn cpath<'a>(text: &str, buffer: &'a mut [u8; 256]) -> &'a [u8] {
    let count = text.len().min(buffer.len().saturating_sub(1));
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut status = 0i32;
    for index in 1..argc as usize {
        let Some(argument) = get_arg(argv, index) else {
            continue;
        };
        if argument == "-f" || argument == "-r" || argument == "-rf" || argument == "-fr" {
            continue;
        }
        let mut path_buf = [0u8; 256];
        let path = cpath(argument, &mut path_buf);
        if unlink(path) < 0 && rmdir(path) < 0 {
            eprint("rm: ");
            eprint(argument);
            eprint(": cannot remove\n");
            status = 1;
        }
    }
    if argc <= 1 {
        eprint("usage: rm <path>...\n");
        status = 1;
    }
    exit(status)
}
