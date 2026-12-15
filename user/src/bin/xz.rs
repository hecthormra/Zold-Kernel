//! Native `xz` subset: `.xz` container with LZMA2 *uncompressed* chunks.
//!
//! The compressor emits a spec-valid `.xz` stream (header magic + CRC32
//! stream flags, one block, a backward-size index, and the footer) whose
//! payload uses LZMA2 uncompressed chunks (control 0x01/0x02), so any
//! standard `xz`/`unxz` reads it back, while this implementation stays
//! free of a full LZMA2 compressor.  Decompression accepts uncompressed
//! chunks (including block headers that carry compressed/uncompressed
//! sizes, as produced by `xz --check=none`) and rejects compressed
//! chunks with a clear error instead of guessing.  No check
//! (`--check=none`) keeps the subset small and honest.
//!
//! The runtime has no allocator, so compression streams (bounded output
//! blocks, running CRCs) and decompression maps one bounded buffer with
//! `mmap` for the input.  Files handled here are scripts, configs and
//! small archives - the same scale as the rest of the userland.
//!
//! Usage: xz [-c] [-d|-x] [-k] [file...]   (file omitted = stdin/stdout)
#![no_std]
#![no_main]

use zoldrt::*;

const MAGIC: [u8; 6] = [0xFD, b'7', b'z', b'X', b'Z', 0x00];
const IO_BUF: usize = 4096;
const MAX_PATH: usize = 512;
const MAX_XZ_INPUT: u64 = 16 * 1024 * 1024;
const BLOCK_HEADER_LEN: usize = 12;

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    // Bitwise CRC-32 (reflected, poly 0xEDB88320); fine at this scale.
    crc = !crc;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn crc32(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

fn put_u32le(out: &mut [u8], at: usize, value: u32) {
    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn get_u32le(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn vli_decode(data: &[u8], at: usize) -> Option<(u64, usize)> {
    let mut value: u64 = 0;
    let mut shift = 0u32;
    let mut n = 0usize;
    loop {
        if at + n >= data.len() || n >= 9 {
            return None;
        }
        let byte = data[at + n];
        value |= ((byte & 0x7F) as u64) << shift;
        n += 1;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
    Some((value, n))
}

/// VLI encoding (xz): 7 bits per byte, little-endian groups, MSB = more.
fn vli_encode(mut value: u64, out: &mut [u8]) -> usize {
    let mut n = 0usize;
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value > 0 {
            byte |= 0x80;
        }
        out[n] = byte;
        n += 1;
        if value == 0 {
            break;
        }
    }
    n
}

fn cpath<'a>(text: &str, buffer: &'a mut [u8; MAX_PATH]) -> &'a [u8] {
    let count = text.len().min(buffer.len().saturating_sub(1));
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

fn err_file(op: &str, path: &str) {
    eprint("xz: ");
    eprint(path);
    eprint(": ");
    eprint(op);
    eprint("\n");
}

/// One output block: header, LZMA2 chunks, zero padding to a 4-byte
/// boundary, then the index record and footer are emitted by the caller.
struct BlockWriter {
    crc: u32,
    block_len: u64, // unpadded: header + chunks + end marker
    first: bool,
}

impl BlockWriter {
    fn new() -> Self {
        Self { crc: 0, block_len: BLOCK_HEADER_LEN as u64, first: true }
    }

    fn header(&self) -> [u8; BLOCK_HEADER_LEN] {
        let mut header = [0u8; BLOCK_HEADER_LEN];
        header[0] = ((BLOCK_HEADER_LEN / 4) - 1) as u8;
        header[1] = 0x00; // one filter, no compressed/uncompressed sizes
        header[2] = 0x21; // LZMA2
        header[3] = 0x01; // one property byte
        header[4] = 0x00; // dictionary size property (smallest)
        // CRC32 covers the whole block header except the CRC field
        // itself (size byte through the zero padding).
        let hcrc = crc32(&header[..BLOCK_HEADER_LEN - 4]);
        put_u32le(&mut header, 8, hcrc);
        header
    }

    /// Write one uncompressed chunk (`data` must be non-empty, <= 65536).
    fn chunk(&mut self, out_fd: i32, data: &[u8]) {
        let mut head = [0u8; 3];
        head[0] = if self.first { 0x01 } else { 0x02 };
        self.first = false;
        let size_minus_one = (data.len() as u32 - 1) as u16;
        head[1] = (size_minus_one >> 8) as u8;
        head[2] = (size_minus_one & 0xFF) as u8;
        write_all(out_fd, &head);
        write_all(out_fd, data);
        self.crc = crc32_update(self.crc, &head);
        self.crc = crc32_update(self.crc, data);
        self.block_len += 3 + data.len() as u64;
    }

    fn finish(mut self, out_fd: i32, plain_len: u64) {
        // LZMA2 end marker, block padding, index, and stream footer.
        write_all(out_fd, &[0x00]);
        self.crc = crc32_update(self.crc, &[0x00]);
        self.block_len += 1;

        let padding = ((4 - (self.block_len % 4)) % 4) as usize;
        if padding > 0 {
            write_all(out_fd, &[0u8; 3][..padding]);
        }

        // Index: indicator, record count, unpadded size, plain size,
        // padding to 4, CRC32.
        let mut index = [0u8; 32];
        let mut n = 0usize;
        index[n] = 0x00;
        n += 1;
        let mut vli = [0u8; 10];
        let m = vli_encode(1, &mut vli);
        index[n..n + m].copy_from_slice(&vli[..m]);
        n += m;
        let m = vli_encode(self.block_len, &mut vli);
        index[n..n + m].copy_from_slice(&vli[..m]);
        n += m;
        let m = vli_encode(plain_len, &mut vli);
        index[n..n + m].copy_from_slice(&vli[..m]);
        n += m;
        while n % 4 != 0 {
            index[n] = 0;
            n += 1;
        }
        let index_crc = crc32(&index[..n]);
        put_u32le(&mut index, n, index_crc);
        n += 4;
        write_all(out_fd, &index[..n]);

        let backward_size = ((n / 4) - 1) as u32;
        // Footer layout: CRC32, Backward Size, Stream Flags, 'YZ'.
        let mut footer = [0u8; 12];
        put_u32le(&mut footer, 4, backward_size);
        footer[8] = 0;
        footer[9] = 0;
        let fcrc = crc32(&footer[4..10]);
        put_u32le(&mut footer, 0, fcrc);
        footer[10] = b'Y';
        footer[11] = b'Z';
        write_all(out_fd, &footer);
    }
}

/// Stream-compress `in_fd` to `out_fd`.  Returns false on read error.
fn compress_stream(in_fd: i64, out_fd: i32) -> bool {
    // Stream header: magic + flags (00 00 = no check) + CRC32 of flags.
    write_all(out_fd, &MAGIC);
    let flags = [0u8, 0];
    write_all(out_fd, &flags);
    let mut tmp = [0u8; 4];
    tmp.copy_from_slice(&crc32(&flags).to_le_bytes());
    write_all(out_fd, &tmp);

    let mut block = BlockWriter::new();
    write_all(out_fd, &block.header());

    let mut buffer = [0u8; IO_BUF];
    let mut plain_len: u64 = 0;
    loop {
        let count = read_fd(in_fd, &mut buffer);
        if count < 0 {
            return false;
        }
        if count == 0 {
            break;
        }
        block.chunk(out_fd, &buffer[..count as usize]);
        plain_len += count as u64;
    }
    block.finish(out_fd, plain_len);
    true
}

/// Decompress an in-memory `.xz` stream holding only uncompressed LZMA2
/// chunks to `out_fd`.  Returns `None` with a static reason on failure.
fn decompress_to(data: &[u8], out_fd: i32) -> Option<&'static str> {
    if data.len() < 32 || &data[0..6] != &MAGIC {
        return Some("not an xz file (bad magic)");
    }
    if data[6] != 0 || data[7] != 0 {
        return Some("unsupported stream check (only none=00 is handled)");
    }
    if get_u32le(data, 8) != crc32(&data[6..8]) {
        return Some("stream header CRC mismatch");
    }
    // Block header: size byte, flags byte (bits 7/6 = compressed /
    // uncompressed size present, bits 5..0 = filters-1), optional size
    // VLIs, then filter specs, padding, CRC32.
    let header_size = ((data[12] as usize) + 1) * 4;
    if header_size < 8 || 12 + header_size > data.len() {
        return Some("bad block header size");
    }
    if get_u32le(data, 12 + header_size - 4) != crc32(&data[12..12 + header_size - 4]) {
        return Some("block header CRC mismatch");
    }
    if data[13] & 0x3F != 0 {
        return Some("multiple filters are not supported");
    }
    let mut p = 14usize;
    if data[13] & 0x80 != 0 {
        match vli_decode(data, p) {
            Some((_, n)) => p += n,
            None => return Some("bad compressed size VLI"),
        }
    }
    if data[13] & 0x40 != 0 {
        match vli_decode(data, p) {
            Some((_, n)) => p += n,
            None => return Some("bad uncompressed size VLI"),
        }
    }
    if p >= 12 + header_size - 4 || data[p] != 0x21 {
        return Some("unsupported filter (only LZMA2 0x21)");
    }
    let mut pos = 12 + header_size;
    loop {
        if pos >= data.len() {
            return Some("truncated LZMA2 stream");
        }
        let control = data[pos];
        pos += 1;
        if control == 0x00 {
            break;
        }
        if control == 0x01 || control == 0x02 {
            if pos + 2 > data.len() {
                return Some("truncated uncompressed chunk");
            }
            let size = (((data[pos] as usize) << 8) | data[pos + 1] as usize) + 1;
            pos += 2;
            if pos + size > data.len() {
                return Some("truncated uncompressed chunk data");
            }
            write_all(out_fd, &data[pos..pos + size]);
            pos += size;
            continue;
        }
        return Some("compressed LZMA2 chunks are not supported by this xz subset");
    }
    // Validate the footer/index lightly: backward size must land on an
    // index indicator byte at the position it claims.
    if &data[data.len() - 2..] != b"YZ" {
        return Some("bad stream footer");
    }
    let backward = (get_u32le(data, data.len() - 8) as usize + 1) * 4;
    if backward + 12 > data.len() {
        return Some("bad index (backward size out of range)");
    }
    let index_start = data.len() - 12 - backward;
    if data[index_start] != 0x00 {
        return Some("bad index (backward size mismatch)");
    }
    None
}

fn dest_name<'a>(path: &str, decompress: bool, buffer: &'a mut [u8; MAX_PATH]) -> &'a [u8] {
    let base = if decompress {
        match path.strip_suffix(".xz") {
            Some(stripped) => stripped,
            None => path,
        }
    } else {
        path
    };
    let count = base.len().min(buffer.len().saturating_sub(1));
    buffer[..count].copy_from_slice(&base.as_bytes()[..count]);
    let mut len = count;
    if !decompress {
        for &byte in b".xz" {
            if len < buffer.len().saturating_sub(1) {
                buffer[len] = byte;
                len += 1;
            }
        }
    }
    buffer[len] = 0;
    &buffer[..=len]
}

struct Opts {
    decompress: bool,
    keep: bool,
    to_stdout: bool,
}

/// `zoldrt::open_write` passes mode 0 to openat; give the new file the
/// usual 0644 so the result is readable/writable outside the guest too.
fn make_readable(fd: i64) {
    let _ = fchmod(fd, 0o644);
}

fn process_one(path: Option<&str>, opts: &Opts) -> i32 {
    let name = path.unwrap_or("");
    // Open the input.
    let in_fd: i64 = match path {
        None => 0,
        Some(_) => {
            let mut buf = [0u8; MAX_PATH];
            let p = cpath(name, &mut buf);
            let fd = open_read(p);
            if fd < 0 {
                err_file("cannot open", name);
                return 1;
            }
            fd
        }
    };

    if !opts.decompress {
        // Compression streams; only the destination needs a path.
        let out_fd: i32 = if opts.to_stdout || path.is_none() {
            1
        } else {
            let mut buf = [0u8; MAX_PATH];
            let p = dest_name(name, false, &mut buf);
            let fd = open_write(p, false);
            if fd < 0 {
                err_file("cannot create", name);
                if path.is_some() {
                    close(in_fd);
                }
                return 1;
            }
            make_readable(fd);
            fd as i32
        };
        let ok = compress_stream(in_fd, out_fd);
        if path.is_some() {
            close(in_fd);
        }
        if out_fd != 1 {
            close(out_fd as i64);
        }
        if !ok {
            err_file("read error", if path.is_some() { name } else { "stdin" });
            return 1;
        }
        if !opts.keep && path.is_some() && !opts.to_stdout {
            let mut buf = [0u8; MAX_PATH];
            let p = cpath(name, &mut buf);
            let _ = unlink(p);
        }
        return 0;
    }

    // Decompression: bounded input in mmap (no allocator in zoldrt).
    let size = if path.is_some() {
        let mut buf = [0u8; MAX_PATH];
        let p = cpath(name, &mut buf);
        let size = file_size(p);
        if size < 0 {
            err_file("cannot stat", name);
            close(in_fd);
            return 1;
        }
        size as u64
    } else {
        // stdin: read into a growing buffer is not available; cap it.
        MAX_XZ_INPUT
    };
    if size == 0 || size > MAX_XZ_INPUT {
        err_file("input too large for this xz subset", name);
        if path.is_some() {
            close(in_fd);
        }
        return 1;
    }
    let map_len = size;
    let mapping = mmap(map_len);
    if mapping < 0 {
        err_file("out of memory (mmap failed)", name);
        if path.is_some() {
            close(in_fd);
        }
        return 1;
    }
    // SAFETY: the mapping is `size` writable bytes for this call.
    let input: &mut [u8] = unsafe { core::slice::from_raw_parts_mut(mapping as *mut u8, size as usize) };
    let mut got: usize = 0;
    let mut read_ok = true;
    loop {
        let count = read_fd(in_fd, &mut input[got..]);
        if count < 0 {
            read_ok = false;
            break;
        }
        if count == 0 {
            break;
        }
        got += count as usize;
        if got >= size as usize {
            break;
        }
    }
    if path.is_some() {
        close(in_fd);
    }
    if !read_ok {
        err_file("read error", if path.is_some() { name } else { "stdin" });
        munmap(mapping as u64, map_len);
        return 1;
    }

    let out_fd: i32 = if opts.to_stdout || path.is_none() {
        1
    } else {
        let mut buf = [0u8; MAX_PATH];
        let p = dest_name(name, true, &mut buf);
        let fd = open_write(p, false);
        if fd < 0 {
            err_file("cannot create", name);
            munmap(mapping as u64, map_len);
            return 1;
        }
        make_readable(fd);
        fd as i32
    };
    let failure = decompress_to(&input[..got], out_fd);
    if out_fd != 1 {
        close(out_fd as i64);
    }
    munmap(mapping as u64, map_len);
    if let Some(msg) = failure {
        err_file(msg, if path.is_some() { name } else { "stdin" });
        return 1;
    }
    if !opts.keep && path.is_some() && !opts.to_stdout {
        let mut buf = [0u8; MAX_PATH];
        let p = cpath(name, &mut buf);
        let _ = unlink(p);
    }
    0
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut opts = Opts { decompress: false, keep: false, to_stdout: false };
    let mut files: [&str; 64] = [""; 64];
    let mut count = 0usize;
    let mut only_files = false;
    for index in 1..argc as usize {
        let Some(arg) = get_arg(argv, index) else {
            continue;
        };
        if !only_files && arg == "--" {
            only_files = true;
            continue;
        }
        if !only_files && arg.starts_with('-') && arg.len() > 1 {
            if arg == "--decompress" || arg == "--uncompress" {
                opts.decompress = true;
                continue;
            }
            if arg == "--stdout" {
                opts.to_stdout = true;
                continue;
            }
            if arg == "--keep" {
                opts.keep = true;
                continue;
            }
            if arg == "--help" {
                print("usage: xz [-c] [-d] [-k] [file...]\n");
                exit(0);
            }
            // Short flags, alone or combined (e.g. -dkc, -kc).
            let mut valid = true;
            for c in arg[1..].chars() {
                if !matches!(c, 'd' | 'x' | 'c' | 'k' | 'h') {
                    valid = false;
                    break;
                }
            }
            if valid {
                for c in arg[1..].chars() {
                    match c {
                        'd' | 'x' => opts.decompress = true,
                        'c' => opts.to_stdout = true,
                        'k' => opts.keep = true,
                        'h' => {
                            print("usage: xz [-c] [-d] [-k] [file...]\n");
                            exit(0);
                        }
                        _ => {}
                    }
                }
                continue;
            }
            eprint("xz: unknown option: ");
            eprint(arg);
            eprint("\nusage: xz [-c] [-d] [-k] [file...]\n");
            exit(2);
        }
        if count < files.len() {
            files[count] = arg;
            count += 1;
        }
    }
    let mut status = 0;
    if count == 0 {
        if process_one(None, &opts) != 0 {
            status = 1;
        }
    } else {
        for name in &files[..count] {
            if process_one(Some(name), &opts) != 0 {
                status = 1;
            }
        }
    }
    exit(status)
}
