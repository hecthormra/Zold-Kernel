//! Native `uptime` (zold-ultils-system): seconds since kernel boot from
//! /proc/uptime.
#![no_std]
#![no_main]

use zoldrt::*;

fn cstr<'a>(text: &str, buffer: &'a mut [u8; 64]) -> &'a [u8] {
    let count = text.len().min(buffer.len() - 1);
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

#[no_mangle]
pub extern "C" fn _start_rust(_argc: u64, _argv: *const *const u8) -> ! {
    let mut path = [0u8; 64];
    let fd = open_read(cstr("/proc/uptime", &mut path));
    if fd < 0 {
        eprint("uptime: /proc/uptime unavailable\n");
        exit(1);
    }
    let mut buffer = [0u8; 64];
    let read = read_fd(fd, &mut buffer);
    close(fd);
    if read <= 0 {
        eprint("uptime: /proc/uptime is empty\n");
        exit(1);
    }
    let text = core::str::from_utf8(&buffer[..read as usize]).unwrap_or("");
    let up = text.split_whitespace().next().unwrap_or("0");
    print("up ");
    print(up);
    print(" seconds\n");
    exit(0)
}
