//! Native `tar` (zoldos-tar): USTAR subset — create, list, extract.
//!
//! Subset by design: plain USTAR (no compression, no sparse files, no
//! long-name extensions beyond a 100-byte name field plus the standard
//! `prefix` field on read).  Creation stores regular files only (pass
//! files, not directories); extraction creates parent directories as
//! needed.  Archive modes come from `stat`, uid/gid are stored as 0.
#![no_std]
#![no_main]

use zoldrt::*;

const BLOCK: usize = 512;
const S_IFMT: i64 = 0o170000;
const S_IFREG: i64 = 0o100000;
const S_IFDIR: i64 = 0o040000;

fn cpath<'a>(text: &str, buffer: &'a mut [u8; 512]) -> &'a [u8] {
    let count = text.len().min(buffer.len().saturating_sub(1));
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

fn put_octal(field: &mut [u8], value: u64) {
    // USTAR numeric fields: zero-padded octal, NUL terminated.  The digits
    // are right-aligned inside the fixed-width field, so 15 becomes
    // "00000000017" and not "17000000000".
    let digits = field.len().saturating_sub(1);
    for byte in field.iter_mut().take(digits) {
        *byte = b'0';
    }
    if field.len() > digits {
        field[digits] = 0;
    }
    // 64-bit values need at most 22 octal digits.
    let mut tmp = [b'0'; 24];
    let mut value = value;
    let mut pos = tmp.len();
    loop {
        pos -= 1;
        tmp[pos] = b'0' + (value % 8) as u8;
        value /= 8;
        if value == 0 {
            break;
        }
    }
    let src = &tmp[pos..];
    let take = src.len().min(digits);
    let dest = digits - take;
    field[dest..dest + take].copy_from_slice(&src[src.len() - take..]);
}

fn get_octal(field: &[u8]) -> u64 {
    let mut value: u64 = 0;
    let mut seen = false;
    for &byte in field {
        if byte == 0 || byte == b' ' {
            if seen {
                break;
            }
            continue;
        }
        if (b'0'..=b'7').contains(&byte) {
            seen = true;
            value = value.wrapping_mul(8).wrapping_add((byte - b'0') as u64);
        } else {
            break;
        }
    }
    value
}

fn field_str(field: &[u8]) -> &[u8] {
    match field.iter().position(|&b| b == 0) {
        Some(end) => &field[..end],
        None => field,
    }
}

fn stored_name(path: &str) -> &str {
    let mut name = path;
    while let Some(rest) = name.strip_prefix('/') {
        name = rest;
    }
    while let Some(rest) = name.strip_prefix("./") {
        name = rest;
    }
    if name.is_empty() {
        "."
    } else {
        name
    }
}

/// Build one 512-byte USTAR header block.
fn header(name: &str, mode: u64, size: u64, typeflag: u8) -> [u8; BLOCK] {
    let mut block = [0u8; BLOCK];
    block[..name.len()].copy_from_slice(name.as_bytes());
    put_octal(&mut block[100..108], mode);
    put_octal(&mut block[108..116], 0); // uid
    put_octal(&mut block[116..124], 0); // gid
    put_octal(&mut block[124..136], size);
    put_octal(&mut block[136..148], 0); // mtime (reproducible archives)
    for byte in &mut block[148..156] {
        *byte = b' ';
    }
    block[156] = typeflag;
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    let sum: u64 = block.iter().map(|&b| b as u64).sum();
    // Checksum field: six octal digits, NUL, space.
    let mut digits = [0u8; 6];
    let mut value = sum;
    for slot in digits.iter_mut().rev() {
        *slot = b'0' + (value % 8) as u8;
        value /= 8;
    }
    block[148..154].copy_from_slice(&digits);
    block[154] = 0;
    block[155] = b' ';
    block
}

fn is_zero(block: &[u8; BLOCK]) -> bool {
    block.iter().all(|&b| b == 0)
}

/// Read exactly `buffer.len()` bytes unless EOF; returns bytes read.
fn read_full(fd: i64, buffer: &mut [u8]) -> usize {
    let mut done = 0usize;
    while done < buffer.len() {
        let read = read_fd(fd, &mut buffer[done..]);
        if read <= 0 {
            break;
        }
        done += read as usize;
    }
    done
}

fn skip_full(fd: i64, mut count: usize) -> bool {
    let mut scratch = [0u8; BLOCK];
    while count > 0 {
        let want = count.min(scratch.len());
        if read_full(fd, &mut scratch[..want]) != want {
            return false;
        }
        count -= want;
    }
    true
}

fn padded(size: u64) -> u64 {
    size.div_ceil(BLOCK as u64) * BLOCK as u64
}

/// Create parent directories of `path` (`a/b/c` -> mkdir a, a/b).
fn ensure_parents(path: &str) {
    let mut buffer = [0u8; 512];
    let bytes = path.as_bytes();
    let count = bytes.len().min(buffer.len() - 1);
    buffer[..count].copy_from_slice(&bytes[..count]);
    for i in 1..count {
        if buffer[i] == b'/' {
            buffer[i] = 0;
            // SAFETY: buffer holds a NUL-terminated prefix of the path.
            mkdir(&buffer[..=i], 0o755);
            buffer[i] = b'/';
        }
    }
}

fn mkdir_p(path: &str) {
    let mut buffer = [0u8; 512];
    let bytes = path.as_bytes();
    let count = bytes.len().min(buffer.len() - 1);
    buffer[..count].copy_from_slice(&bytes[..count]);
    buffer[count] = 0;
    // Build prefixes left to right.
    let mut end = 0usize;
    while end < count {
        // Find next slash or end.
        let mut i = end;
        while i < count && buffer[i] != b'/' {
            i += 1;
        }
        if i == end {
            // Leading slash component: include it in the prefix.
            end = i + 1;
            continue;
        }
        let saved = buffer[i];
        buffer[i] = 0;
        mkdir(&buffer[..=i], 0o755);
        buffer[i] = saved;
        end = i + 1;
    }
    if count > 0 {
        buffer[count] = 0;
        mkdir(&buffer[..=count], 0o755);
    }
}

fn fail(message: &str, detail: &str) -> ! {
    eprint(message);
    if !detail.is_empty() {
        eprint(" ");
        eprint(detail);
    }
    eprint("\n");
    exit(1)
}

fn create(archive: &str, files: &[&str]) -> ! {
    if files.is_empty() {
        fail("tar: create needs at least one file", "");
    }
    let mut archive_buf = [0u8; 512];
    let archive_path = cpath(archive, &mut archive_buf);
    let out = open_write(archive_path, false);
    if out < 0 {
        fail("tar: cannot create archive", archive);
    }
    let mut status = 0;
    for &file in files {
        let mut path_buf = [0u8; 512];
        let path = cpath(file, &mut path_buf);
        let mode = stat_mode(path);
        if mode < 0 {
            eprint("tar: ");
            eprint(file);
            eprint(": cannot stat\n");
            status = 1;
            continue;
        }
        if mode & S_IFMT == S_IFDIR {
            eprint("tar: ");
            eprint(file);
            eprint(": directories are not supported by create (subset)\n");
            status = 1;
            continue;
        }
        if mode & S_IFMT != S_IFREG {
            eprint("tar: ");
            eprint(file);
            eprint(": not a regular file\n");
            status = 1;
            continue;
        }
        let size = file_size(path);
        if size < 0 {
            status = 1;
            continue;
        }
        let name = stored_name(file);
        if name.len() > 100 {
            eprint("tar: ");
            eprint(file);
            eprint(": name too long for USTAR subset\n");
            status = 1;
            continue;
        }
        let block = header(name, (mode & 0o7777) as u64, size as u64, b'0');
        write_all(out as i32, &block);
        let input = open_read(path);
        if input < 0 {
            eprint("tar: cannot read ");
            eprint(file);
            eprint("\n");
            status = 1;
            break;
        }
        let mut remaining = size as usize;
        let mut chunk = [0u8; 1024];
        while remaining > 0 {
            let want = remaining.min(chunk.len());
            let got = read_full(input, &mut chunk[..want]);
            if got == 0 {
                break;
            }
            write_all(out as i32, &chunk[..got]);
            remaining -= got;
        }
        close(input);
        let tail = (BLOCK - (size as usize % BLOCK)) % BLOCK;
        if tail > 0 {
            let zeros = [0u8; BLOCK];
            write_all(out as i32, &zeros[..tail]);
        }
    }
    let zeros = [0u8; BLOCK];
    write_all(out as i32, &zeros);
    write_all(out as i32, &zeros);
    close(out);
    exit(status)
}

fn entry_name(block: &[u8; BLOCK], storage: &mut [u8; 512]) -> usize {
    let name = field_str(&block[0..100]);
    let prefix = field_str(&block[345..500]);
    let mut len = 0usize;
    if !prefix.is_empty() {
        storage[..prefix.len()].copy_from_slice(prefix);
        len += prefix.len();
        if len < storage.len() {
            storage[len] = b'/';
            len += 1;
        }
    }
    let take = name.len().min(storage.len() - len);
    storage[len..len + take].copy_from_slice(&name[..take]);
    len += take;
    len
}

fn list_or_extract(archive: &str, extract: bool) -> ! {
    let mut archive_buf = [0u8; 512];
    let archive_path = cpath(archive, &mut archive_buf);
    let input = open_read(archive_path);
    if input < 0 {
        fail("tar: cannot open archive", archive);
    }
    let mut status = 0;
    let mut name_storage = [0u8; 512];
    loop {
        let mut block = [0u8; BLOCK];
        let got = read_full(input, &mut block);
        if got == 0 {
            break;
        }
        if got < BLOCK {
            eprint("tar: truncated archive\n");
            status = 1;
            break;
        }
        if is_zero(&block) {
            break;
        }
        let size = get_octal(&block[124..136]);
        let typeflag = block[156];
        let name_len = entry_name(&block, &mut name_storage);
        let name_bytes = &name_storage[..name_len];
        let name = core::str::from_utf8(name_bytes).unwrap_or("");
        if !extract {
            print(name);
            print("\n");
        } else if typeflag == b'5' {
            mkdir_p(name);
        } else if typeflag == b'0' || typeflag == 0 {
            ensure_parents(name);
            let mut written = 0u64;
            let mut out: i64 = -1;
            let mut path_buf = [0u8; 512];
            if name_len < path_buf.len() {
                path_buf[..name_len].copy_from_slice(name_bytes);
                path_buf[name_len] = 0;
                out = open_write(&path_buf[..=name_len], false);
            }
            if out < 0 {
                eprint("tar: cannot extract ");
                eprint(name);
                eprint("\n");
                status = 1;
            }
            let mut chunk = [0u8; 1024];
            while written < size {
                let want = ((size - written) as usize).min(chunk.len());
                let got = read_full(input, &mut chunk[..want]);
                if got == 0 {
                    break;
                }
                if out >= 0 {
                    write_all(out as i32, &chunk[..got]);
                }
                written += got as u64;
            }
            if out >= 0 {
                close(out);
            }
            let tail = padded(size) - size;
            if tail > 0 && !skip_full(input, tail as usize) {
                status = 1;
                break;
            }
            continue;
        } else {
            eprint("tar: unsupported entry type for ");
            eprint(name);
            eprint("\n");
            status = 1;
        }
        if !skip_full(input, padded(size) as usize) {
            eprint("tar: truncated archive\n");
            status = 1;
            break;
        }
    }
    close(input);
    exit(status)
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut mode: u8 = 0; // b'c' | b't' | b'x'
    let mut archive: Option<&str> = None;
    let mut operands: [&str; 64] = [""; 64];
    let mut operand_count = 0usize;

    let usage = |code: i32| -> ! {
        eprint("usage: tar -cf archive file... | tar -tf archive | tar -xf archive\n");
        exit(code)
    };

    let mut index = 1usize;
    let mut first_token = true;
    while index < argc as usize {
        let Some(arg) = get_arg(argv, index) else {
            index += 1;
            continue;
        };
        index += 1;

        // A flag token is `-ctf`-style before the archive is known, or an
        // old-style bundled first word (`tar tf a.tar`).  After the archive
        // is set, every remaining word is an operand (even if it starts
        // with '-').
        let flag_text: Option<&str> = if archive.is_some() {
            None
        } else if let Some(stripped) = arg.strip_prefix('-') {
            if !stripped.is_empty()
                && stripped.bytes().all(|b| matches!(b, b'c' | b't' | b'x' | b'f'))
            {
                Some(stripped)
            } else {
                None
            }
        } else if first_token
            && !arg.is_empty()
            && arg.bytes().all(|b| matches!(b, b'c' | b't' | b'x' | b'f'))
        {
            Some(arg)
        } else {
            None
        };
        first_token = false;

        if let Some(flags) = flag_text {
            for &flag in flags.as_bytes() {
                match flag {
                    b'c' | b't' | b'x' => {
                        if mode != 0 && mode != flag {
                            eprint("tar: conflicting modes\n");
                            exit(2);
                        }
                        mode = flag;
                    }
                    b'f' => {
                        if archive.is_some() {
                            eprint("tar: archive given twice\n");
                            exit(2);
                        }
                        if index >= argc as usize {
                            eprint("tar: -f needs an archive argument\n");
                            exit(2);
                        }
                        archive = get_arg(argv, index);
                        index += 1;
                    }
                    _ => unreachable!(),
                }
            }
            continue;
        }

        if arg.starts_with('-') && archive.is_none() {
            eprint("tar: unknown option: ");
            eprint(arg);
            eprint("\n");
            exit(2);
        }
        if archive.is_none() && mode != 0 {
            archive = Some(arg);
            continue;
        }
        if operand_count < operands.len() {
            operands[operand_count] = arg;
            operand_count += 1;
        }
    }

    let Some(archive) = archive else {
        usage(2);
    };
    match mode {
        b'c' => create(archive, &operands[..operand_count]),
        b't' => list_or_extract(archive, false),
        b'x' => list_or_extract(archive, true),
        _ => usage(2),
    }
}

