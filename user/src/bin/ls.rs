//! Native `ls` (zoldos-coreutils): list a directory from the initramfs.
#![no_std]
#![no_main]

use zoldrt::*;

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let target = if argc > 1 {
        get_arg(argv, 1).unwrap_or("/")
    } else {
        "/"
    };
    let mut path_buf = [0u8; 256];
    let count = target.len().min(path_buf.len() - 1);
    path_buf[..count].copy_from_slice(&target.as_bytes()[..count]);
    path_buf[count] = 0;
    let fd = open_read(&path_buf[..=count]);
    if fd < 0 {
        eprint("ls: cannot open ");
        eprint(target);
        eprint("\n");
        exit(1);
    }

    let mut buffer = [0u8; 2048];
    loop {
        // SAFETY: `buffer` is a valid user range for the duration of the call.
        let read = unsafe {
            syscall(
                SYS_GETDENTS64,
                fd as u64,
                buffer.as_mut_ptr() as u64,
                buffer.len() as u64,
                0,
                0,
                0,
            )
        };
        if read <= 0 {
            break;
        }
        let data = &buffer[..read as usize];
        let mut offset = 0usize;
        while offset + 19 <= data.len() {
            let reclen = u16::from_le_bytes([data[offset + 16], data[offset + 17]]) as usize;
            if reclen == 0 || offset + reclen > data.len() {
                break;
            }
            let dtype = data[offset + 18];
            let name_start = offset + 19;
            let name_end = data[name_start..offset + reclen]
                .iter()
                .position(|&byte| byte == 0)
                .map(|pos| name_start + pos)
                .unwrap_or(offset + reclen);
            let name = &data[name_start..name_end];
            write_all(1, name);
            if dtype == 4 {
                print_byte(b'/');
            }
            print_byte(b'\n');
            offset += reclen;
        }
    }
    close(fd);
    exit(0)
}
