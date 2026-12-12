//! Native `basename` (zoldos-ultils-unix): strip directory components.
//! Usage: basename <path> [suffix]
#![no_std]
#![no_main]

use zoldrt::*;

#[no_mangle]
pub extern "C" fn _start_rust(_argc: u64, argv: *const *const u8) -> ! {
    let Some(arg) = get_arg(argv, 1) else {
        eprint("usage: basename <path> [suffix]\n");
        exit(1);
    };
    let mut name = arg;
    if name.is_empty() {
        print(".\n");
        exit(0);
    }
    // Strip trailing slashes (but keep a lone "/").
    while name.len() > 1 && name.ends_with('/') {
        name = &name[..name.len() - 1];
    }
    let base = match name.rfind('/') {
        Some(pos) => &name[pos + 1..],
        None => name,
    };
    let mut result = if base.is_empty() { "/" } else { base };
    if let Some(suffix) = get_arg(argv, 2) {
        if !suffix.is_empty() && result.len() > suffix.len() && result.ends_with(suffix) {
            result = &result[..result.len() - suffix.len()];
        }
    }
    print(result);
    print("\n");
    exit(0)
}
