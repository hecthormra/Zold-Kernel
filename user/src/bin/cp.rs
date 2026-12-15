//! Native `cp` (zoldos-coreutils): copy files, and with `-R` copy trees.
//!
//! Subset by design: `cp [-R] <src>... <dest>`.  A single file source copies
//! to a file or into a directory destination.  With `-R`, a directory
//! source copies to a new directory (or into an existing directory), and a
//! trailing `/.` operand copies the *contents* of the source directory —
//! the form `kpkg` uses when staging a local source tree.  Permissions are
//! not preserved (the guest FS creates files with the caller's umask):
//! that is fine for package staging, which only needs payload bytes.
#![no_std]
#![no_main]

use zoldrt::*;

const S_IFMT: i64 = 0o170000;
const S_IFDIR: i64 = 0o040000;
const MAX_PATH: usize = 512;

fn nul_buf<'a>(bytes: &[u8], buffer: &'a mut [u8; MAX_PATH]) -> &'a [u8] {
    let count = bytes.len().min(buffer.len().saturating_sub(1));
    buffer[..count].copy_from_slice(&bytes[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

fn join_into(out: &mut [u8; MAX_PATH], len: &mut usize, part: &[u8]) -> bool {
    if *len > 0 && out[*len - 1] != b'/' {
        if *len + 1 >= MAX_PATH {
            return false;
        }
        out[*len] = b'/';
        *len += 1;
    }
    if *len + part.len() >= MAX_PATH {
        return false;
    }
    out[*len..*len + part.len()].copy_from_slice(part);
    *len += part.len();
    true
}

fn report(op: &str, path: &[u8]) {
    eprint("cp: ");
    eprint(op);
    eprint(" ");
    eprint(core::str::from_utf8(path).unwrap_or(""));
    eprint("\n");
}

fn copy_file(src: &[u8; MAX_PATH], src_len: usize, dst: &[u8; MAX_PATH], dst_len: usize) -> i32 {
    let mut in_buf = [0u8; MAX_PATH];
    let in_path = nul_buf(&src[..src_len], &mut in_buf);
    let fd_in = open_read(in_path);
    if fd_in < 0 {
        report("cannot open", &src[..src_len]);
        return 1;
    }
    let mut out_buf = [0u8; MAX_PATH];
    let out_path = nul_buf(&dst[..dst_len], &mut out_buf);
    let fd_out = open_write(out_path, false);
    if fd_out < 0 {
        report("cannot create", &dst[..dst_len]);
        close(fd_in);
        return 1;
    }
    let mut buffer = [0u8; 512];
    let mut status = 0;
    loop {
        let count = read_fd(fd_in, &mut buffer);
        if count < 0 {
            status = 1;
            break;
        }
        if count == 0 {
            break;
        }
        write_all(fd_out as i32, &buffer[..count as usize]);
    }
    close(fd_in);
    close(fd_out);
    status
}

fn is_dir(path: &[u8; MAX_PATH], len: usize) -> bool {
    let mut buf = [0u8; MAX_PATH];
    let p = nul_buf(&path[..len], &mut buf);
    let mode = stat_mode(p);
    mode >= 0 && mode & S_IFMT == S_IFDIR
}

/// Recursively copy the *contents* of `src` into `dst` (dst must exist).
fn copy_contents(
    src: &[u8; MAX_PATH],
    src_len: usize,
    dst: &[u8; MAX_PATH],
    dst_len: usize,
    depth: usize,
) -> i32 {
    if depth > 16 {
        report("cannot copy (too deep)", &src[..src_len]);
        return 1;
    }
    let mut path_buf = [0u8; MAX_PATH];
    let open_path = nul_buf(&src[..src_len], &mut path_buf);
    let fd = open_read(open_path);
    if fd < 0 {
        report("cannot open", &src[..src_len]);
        return 1;
    }
    let mut status = 0;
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
            if name != b"." && name != b".." {
                let mut child_src = *src;
                let mut child_len = src_len;
                let mut child_dst = *dst;
                let mut child_dst_len = dst_len;
                if join_into(&mut child_src, &mut child_len, name)
                    && join_into(&mut child_dst, &mut child_dst_len, name)
                {
                    if dtype == 4 {
                        // Directory: create the counterpart, then recurse.
                        let mut mk_buf = [0u8; MAX_PATH];
                        let mk_path = nul_buf(&child_dst[..child_dst_len], &mut mk_buf);
                        let _ = mkdir(mk_path, 0o755);
                        if copy_contents(
                            &child_src,
                            child_len,
                            &child_dst,
                            child_dst_len,
                            depth + 1,
                        ) != 0
                        {
                            status = 1;
                        }
                    } else if copy_file(&child_src, child_len, &child_dst, child_dst_len) != 0 {
                        status = 1;
                    }
                } else {
                    report("name too long", &child_src[..child_len]);
                    status = 1;
                }
            }
            offset += reclen;
        }
    }
    close(fd);
    status
}

fn trim_slashes(path: &str) -> &str {
    let mut end = path.len();
    while end > 1 && path.as_bytes()[end - 1] == b'/' {
        end -= 1;
    }
    &path[..end]
}

fn basename<'a>(path: &'a str) -> &'a str {
    match path.rfind('/') {
        Some(at) => &path[at + 1..],
        None => path,
    }
}

fn copy_one(src_arg: &str, dst_arg: &str, recursive: bool) -> i32 {
    let src = trim_slashes(src_arg);
    let dst = trim_slashes(dst_arg);
    let contents_only = src.ends_with("/.");
    let src_dir_path = if contents_only {
        trim_slashes(&src[..src.len() - 2])
    } else {
        src
    };

    let mut src_buf = [0u8; MAX_PATH];
    let src_len = src_dir_path.len().min(MAX_PATH - 1);
    src_buf[..src_len].copy_from_slice(&src_dir_path.as_bytes()[..src_len]);
    let mut probe = [0u8; MAX_PATH];
    let probe_path = nul_buf(&src_buf[..src_len], &mut probe);
    if stat_mode(probe_path) < 0 {
        report("cannot stat", src_dir_path.as_bytes());
        return 1;
    }
    let src_is_dir = is_dir(&src_buf, src_len);

    let mut dst_buf = [0u8; MAX_PATH];
    let dst_len = dst.len().min(MAX_PATH - 1);
    dst_buf[..dst_len].copy_from_slice(&dst.as_bytes()[..dst_len]);
    let dst_is_dir = is_dir(&dst_buf, dst_len);

    if src_is_dir {
        if !recursive {
            report("omitting directory", src_dir_path.as_bytes());
            return 1;
        }
        // Resolve the real destination directory.
        let (mut real_dst, mut real_len) = (dst_buf, dst_len);
        if contents_only {
            // `cp -R src/. dst` copies contents into dst itself.
        } else if dst_is_dir {
            let name = basename(src_dir_path);
            if !join_into(&mut real_dst, &mut real_len, name.as_bytes()) {
                report("name too long", dst.as_bytes());
                return 1;
            }
        }
        let mut mk = [0u8; MAX_PATH];
        let mk_path = nul_buf(&real_dst[..real_len], &mut mk);
        let created = mkdir(mk_path, 0o755);
        const EEXIST: i64 = -17;
        if created < 0 && created != EEXIST {
            report("cannot create directory", &real_dst[..real_len]);
            return 1;
        }
        copy_contents(&src_buf, src_len, &real_dst, real_len, 0)
    } else {
        if contents_only {
            report("not a directory", src_dir_path.as_bytes());
            return 1;
        }
        if dst_is_dir {
            let name = basename(src_dir_path);
            let mut file_dst = dst_buf;
            let mut file_len = dst_len;
            if !join_into(&mut file_dst, &mut file_len, name.as_bytes()) {
                report("name too long", dst.as_bytes());
                return 1;
            }
            copy_file(&src_buf, src_len, &file_dst, file_len)
        } else {
            copy_file(&src_buf, src_len, &dst_buf, dst_len)
        }
    }
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut recursive = false;
    let mut operands: [&str; 64] = [""; 64];
    let mut count = 0usize;
    for index in 1..argc as usize {
        let Some(arg) = get_arg(argv, index) else {
            continue;
        };
        if arg == "-R" || arg == "-r" || arg == "--recursive" {
            recursive = true;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            // Combined short flags such as `-Rf`.
            if arg[1..].chars().all(|c| c == 'R' || c == 'r' || c == 'f') {
                recursive = true;
                continue;
            }
            eprint("cp: unknown option: ");
            eprint(arg);
            eprint("\nusage: cp [-R] <src>... <dest>\n");
            exit(2);
        }
        if count < operands.len() {
            operands[count] = arg;
            count += 1;
        }
    }
    if count < 2 {
        eprint("usage: cp [-R] <src>... <dest>\n");
        exit(2);
    }
    let dest = operands[count - 1];
    let mut dst_buf = [0u8; MAX_PATH];
    let dst_len = dest.len().min(MAX_PATH - 1);
    dst_buf[..dst_len].copy_from_slice(&dest.as_bytes()[..dst_len]);
    let multi = count > 2;
    if multi && !is_dir(&dst_buf, dst_len) {
        eprint("cp: destination must be a directory with multiple sources\n");
        exit(1);
    }
    let mut status = 0;
    for src in &operands[..count - 1] {
        if copy_one(src, dest, recursive) != 0 {
            status = 1;
        }
    }
    exit(status)
}
