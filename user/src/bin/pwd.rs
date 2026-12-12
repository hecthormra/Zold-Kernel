//! Native `pwd` (zoldos-coreutils): print the working directory.
#![no_std]
#![no_main]

use zoldrt::*;

#[no_mangle]
pub extern "C" fn _start_rust(_argc: u64, _argv: *const *const u8) -> ! {
    let mut buffer = [0u8; 256];
    match getcwd(&mut buffer) {
        Ok(len) => {
            write_all(1, &buffer[..len]);
            print("\n");
            exit(0)
        }
        Err(_) => exit(1),
    }
}
