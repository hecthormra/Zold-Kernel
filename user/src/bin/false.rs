//! Native `false` (zoldos-coreutils).
#![no_std]
#![no_main]

use zoldrt::{exit};

#[no_mangle]
pub extern "C" fn _start_rust(_argc: u64, _argv: *const *const u8) -> ! {
    exit(1)
}
