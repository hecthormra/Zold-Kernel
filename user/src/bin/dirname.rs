//! Native `dirname` (zoldos-ultils-unix): strip the last component.
//! Usage: dirname <path>
#![no_std]
#![no_main]

use zoldrt::*;

#[no_mangle]
pub extern "C" fn _start_rust(_argc: u64, argv: *const *const u8) -> ! {
    let Some(arg) = get_arg(argv, 1) else {
        eprint("usage: dirname <path>\n");
        exit(1);
    };
    let mut path = arg;
    if path.is_empty() {
        print(".\n");
        exit(0);
    }
    while path.len() > 1 && path.ends_with('/') {
        path = &path[..path.len() - 1];
    }
    let result = match path.rfind('/') {
        None => ".",
        Some(0) => "/",
        Some(pos) => {
            let mut dir = &path[..pos];
            while dir.len() > 1 && dir.ends_with('/') {
                dir = &dir[..dir.len() - 1];
            }
            if dir.is_empty() {
                "/"
            } else {
                dir
            }
        }
    };
    print(result);
    print("\n");
    exit(0)
}
