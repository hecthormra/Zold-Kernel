//! Native `echo` (zoldos-coreutils): print arguments separated by spaces.
#![no_std]
#![no_main]

use zoldrt::*;

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut newline = true;
    let mut first = true;
    for index in 1..argc as usize {
        let Some(arg) = get_arg(argv, index) else {
            continue;
        };
        if first && arg == "-n" {
            newline = false;
            first = false;
            continue;
        }
        if !first {
            print(" ");
        }
        print(arg);
        first = false;
    }
    if newline {
        print("\n");
    }
    exit(0)
}
