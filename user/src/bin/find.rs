//! Native `find` (zoldos-coreutils): find files matching criteria.
#![no_std]
#![no_main]

use zoldrt::{
    exit, getcwd, open_read, close, write_all, syscall,
    get_arg, SYS_GETDENTS64,
};

const BUF_SIZE: usize = 8192;

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    // Minimal find: only handles `find <path> -type f -print`
    // We don't parse args fully, just do the common case
    
    // Get starting path from argv[1] or default to "."
    let start_path = if argc > 1 {
        get_arg(argv, 1).unwrap_or(".")
    } else {
        "."
    };
    
    let mut out = [0u8; 32768];
    let mut out_len = 0usize;
    
    find_recursive(start_path, &mut out, &mut out_len);
    
    if out_len > 0 {
        write_all(1, &out[..out_len]);
    }
    exit(0)
}

fn find_recursive(path: &str, out: &mut [u8], out_len: &mut usize) {
    let fd = open_read(path.as_bytes());
    if fd < 0 {
        return;
    }
    
    let mut buffer = [0u8; BUF_SIZE];
    loop {
        let read = unsafe {
            syscall(
                SYS_GETDENTS64,
                fd as u64,
                buffer.as_mut_ptr() as u64,
                buffer.len() as u64,
                0, 0, 0,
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
            
            if name != b"." && name != b".." {
                let mut full = [0u8; 256];
                let mut flen = 0;
                append_str(&mut full, &mut flen, path);
                if flen > 0 && full[flen - 1] != b'/' {
                    append_byte(&mut full, &mut flen, b'/');
                }
                append_bytes(&mut full, &mut flen, name);
                
                if dtype == 8 {
                    // Regular file - print it
                    let out_str = core::str::from_utf8(&full[..flen]).unwrap();
                    for b in out_str.as_bytes() {
                        if *out_len < out.len() - 1 {
                            out[*out_len] = *b;
                            *out_len += 1;
                        }
                    }
                    if *out_len < out.len() - 1 {
                        out[*out_len] = b'\n';
                        *out_len += 1;
                    }
                } else if dtype == 4 {
                    // Directory - recurse
                    find_recursive(core::str::from_utf8(&full[..flen]).unwrap(), out, out_len);
                }
            }
            offset += reclen;
        }
    }
    close(fd);
}

fn append_str(dst: &mut [u8], len: &mut usize, src: &str) {
    let count = src.len().min(dst.len().saturating_sub(*len).saturating_sub(1));
    dst[*len..*len + count].copy_from_slice(&src.as_bytes()[..count]);
    *len += count;
}

fn append_byte(dst: &mut [u8], len: &mut usize, byte: u8) {
    if *len < dst.len() - 1 {
        dst[*len] = byte;
        *len += 1;
    }
}

fn append_bytes(dst: &mut [u8], len: &mut usize, src: &[u8]) {
    let count = src.len().min(dst.len().saturating_sub(*len).saturating_sub(1));
    dst[*len..*len + count].copy_from_slice(&src[..count]);
    *len += count;
}