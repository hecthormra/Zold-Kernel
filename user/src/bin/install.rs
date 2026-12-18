//! Native `install`: manual whole-disk installation from inside ZoldOS.
//!
//! Writes one hybrid GPT disk that boots both ways:
//!   * UEFI: GPT (protective MBR) + FAT16 ESP at LBA 2048 holding
//!     EFI\BOOT\BOOTX64.EFI, ZOLDKERN.ELF and INITRD.TAR (the kernel that
//!     is running right now and the initramfs it was booted with);
//!   * legacy BIOS: the protective-MBR sector carries the zold-loader
//!     stage 1, which loads stage 2 from LBA 34 (right after the GPT
//!     header/entries); stage 2 reads its config at LBA 97 and loads the
//!     same kernel/initramfs pair from raw sectors after the ESP.
//!
//! The target is addressed as /dev/hda|hdb (legacy IDE) or /dev/sda..f
//! (SATA/AHCI ports) through the kernel block drivers.  The kernel grants
//! raw write access only to root, and this program additionally demands
//! an explicit confirmation on stdin: the whole disk is overwritten.
//!
//! Payloads in /boot (stage1.bin, stage2.bin, BOOTX64.EFI, zold-kernel)
//! are built on the host (scripts/efi-build.sh +
//! scripts/make-install-payloads.py).  The initramfs payload is rebuilt
//! from the live root at install time (a small USTAR walker below), so
//! the installed system is exactly what is running now — no stale
//! archive is ever shipped.  Missing pieces abort before the disk is
//! touched.
#![no_std]
#![no_main]

use zoldrt::*;

const SECTOR: usize = 512;
const ESP_LBA: u64 = 2048;
const ESP_SECTORS: u64 = 32768; // 16 MiB, FAT16 @ 2 KiB clusters
const STAGE2_LBA: u64 = 34;
const CONFIG_LBA: u64 = 97;
const RAW_KERNEL_LBA: u64 = ESP_LBA + ESP_SECTORS;
const MAX_DISK_MIB: u64 = 64;

fn cstr<'a>(text: &str, buffer: &'a mut [u8; 512]) -> &'a [u8] {
    let count = text.len().min(buffer.len() - 1);
    buffer[..count].copy_from_slice(text.as_bytes());
    buffer[count] = 0;
    &buffer[..=count]
}

fn err(msg: &str) -> ! {
    eprint("install: ");
    eprint(msg);
    eprint("\n");
    exit(1)
}

fn read_file(path: &str, out: &mut [u8]) -> Result<usize, &'static str> {
    let mut pbuf = [0u8; 512];
    let cpath = cstr(path, &mut pbuf);
    let fd = open_read(cpath);
    if fd < 0 {
        return Err("payload");
    }
    let mut done = 0usize;
    loop {
        if done == out.len() {
            break;
        }
        let n = read_fd(fd, &mut out[done..]);
        if n < 0 {
            close(fd);
            return Err("read");
        }
        if n == 0 {
            break;
        }
        done += n as usize;
    }
    close(fd);
    Ok(done)
}

// ---------------------------------------------------------------------------
// Live-root USTAR builder: rebuilds the boot initramfs from the mounted
// root so the installed system is exactly what is running now.
// ---------------------------------------------------------------------------

const TAR_CAP: usize = 15 * 1024 * 1024; // stage 2 MAX_IMAGE_BYTES

fn put_octal(field: &mut [u8], mut value: u64) {
    let digits = field.len().saturating_sub(1);
    for byte in field.iter_mut().take(digits) {
        *byte = b'0';
    }
    if field.len() > digits {
        field[digits] = 0;
    }
    let mut tmp = [b'0'; 24];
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
    field[digits - take..digits].copy_from_slice(&src[src.len() - take..]);
}

fn tar_header(name: &[u8], mode: u64, size: u64, typeflag: u8) -> Result<[u8; SECTOR], &'static str> {
    let mut block = [0u8; SECTOR];
    // Split name/prefix at a '/' when it exceeds the 100-byte name field.
    if name.len() <= 100 {
        block[..name.len()].copy_from_slice(name);
    } else {
        let mut split = None;
        for (i, &b) in name.iter().enumerate() {
            if b == b'/' && name.len() - i - 1 <= 100 && i <= 155 {
                split = Some(i);
            }
        }
        let i = split.ok_or("path too long for ustar")?;
        block[345..345 + i].copy_from_slice(&name[..i]);
        block[..name.len() - i - 1].copy_from_slice(&name[i + 1..]);
    }
    put_octal(&mut block[100..108], mode);
    put_octal(&mut block[108..116], 0);
    put_octal(&mut block[116..124], 0);
    put_octal(&mut block[124..136], size);
    put_octal(&mut block[136..148], 0);
    for byte in &mut block[148..156] {
        *byte = b' ';
    }
    block[156] = typeflag;
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    let sum: u64 = block.iter().map(|&b| u64::from(b)).sum();
    let mut digits = [0u8; 6];
    let mut value = sum;
    for slot in digits.iter_mut().rev() {
        *slot = b'0' + (value % 8) as u8;
        value /= 8;
    }
    block[148..154].copy_from_slice(&digits);
    block[154] = 0;
    block[155] = b' ';
    Ok(block)
}

fn join_path(base: &[u8], name: &[u8], out: &mut [u8; 512]) -> Result<usize, &'static str> {
    let mut len = 0usize;
    if !base.is_empty() {
        if base.len() >= out.len() {
            return Err("path too long");
        }
        out[..base.len()].copy_from_slice(base);
        len = base.len();
        if out[len - 1] != b'/' {
            if len + 1 >= out.len() {
                return Err("path too long");
            }
            out[len] = b'/';
            len += 1;
        }
    }
    if len + name.len() >= out.len() {
        return Err("path too long");
    }
    out[len..len + name.len()].copy_from_slice(name);
    Ok(len + name.len())
}

fn tar_emit_dir(
    buf: &mut [u8],
    written: &mut usize,
    dir_path: &[u8],
    dir_len: usize,
    is_root: bool,
    depth: usize,
) -> Result<(), &'static str> {
    if depth > 16 {
        return Err("tree too deep");
    }
    let dir_text = core::str::from_utf8(&dir_path[..dir_len]).map_err(|_| "path utf8")?;
    // The directory's own header (the root itself has no entry).
    if !is_root {
        let mut stored = [0u8; 512];
        let name_len = if dir_path[..dir_len].starts_with(b"/") {
            dir_len - 1
        } else {
            dir_len
        };
        let src = if dir_path[..dir_len].starts_with(b"/") {
            &dir_path[1..dir_len]
        } else {
            &dir_path[..dir_len]
        };
        stored[..name_len].copy_from_slice(src);
        stored[name_len] = b'/';
        let header = tar_header(&stored[..=name_len], 0o755, 0, b'5')?;
        if *written + SECTOR > buf.len() {
            return Err("tar too large");
        }
        buf[*written..*written + SECTOR].copy_from_slice(&header);
        *written += SECTOR;
    }

    let mut pbuf = [0u8; 512];
    pbuf[..dir_len].copy_from_slice(&dir_path[..dir_len]);
    pbuf[dir_len] = 0;
    let fd = open_read(&pbuf[..=dir_len]);
    if fd < 0 {
        return Err("open dir");
    }
    let mut dents = [0u8; 2048];
    loop {
        // SAFETY: buffer is a valid user range for the call.
        let n = unsafe {
            syscall(
                SYS_GETDENTS64,
                fd as u64,
                dents.as_mut_ptr() as u64,
                dents.len() as u64,
                0,
                0,
                0,
            )
        };
        if n < 0 {
            close(fd);
            return Err("getdents");
        }
        if n == 0 {
            break;
        }
        let data = &dents[..n as usize];
        let mut off = 0usize;
        while off + 19 <= data.len() {
            let reclen = u16::from_le_bytes([data[off + 16], data[off + 17]]) as usize;
            if reclen == 0 || off + reclen > data.len() {
                break;
            }
            let dtype = data[off + 18];
            let name_start = off + 19;
            let name_end = data[name_start..off + reclen]
                .iter()
                .position(|&b| b == 0)
                .map(|p| name_start + p)
                .unwrap_or(off + reclen);
            let name = &data[name_start..name_end];
            if name != b"." && name != b".." {
                let mut child = [0u8; 512];
                let child_len = join_path(&dir_path[..dir_len], name, &mut child)?;
                if dtype == 4 {
                    tar_emit_dir(buf, written, &child, child_len, false, depth + 1)?;
                } else if dtype == 8 {
                    // Never embed a previous install payload archive.
                    if &child[..child_len] != b"/boot/initramfs.tar" {
                        tar_emit_file(buf, written, &child, child_len)?;
                    }
                }
                // Other types (symlinks, devices) are skipped: the boot
                // root is made of regular files and directories only.
            }
            off += reclen;
        }
    }
    let _ = dir_text;
    close(fd);
    Ok(())
}

fn tar_emit_file(
    buf: &mut [u8],
    written: &mut usize,
    path: &[u8],
    path_len: usize,
) -> Result<(), &'static str> {
    let mut pbuf = [0u8; 512];
    pbuf[..path_len].copy_from_slice(&path[..path_len]);
    pbuf[path_len] = 0;
    let size = file_size(&pbuf[..=path_len]);
    if size < 0 {
        return Err("stat file");
    }
    let mode = stat_mode(&pbuf[..=path_len]);
    let mode = if mode >= 0 { (mode as u64) & 0o7777 } else { 0o644 };
    let stored: &[u8] = if path[..path_len].starts_with(b"/") {
        &path[1..path_len]
    } else {
        &path[..path_len]
    };
    let header = tar_header(stored, mode, size as u64, b'0')?;
    if *written + SECTOR > buf.len() {
        return Err("tar too large");
    }
    buf[*written..*written + SECTOR].copy_from_slice(&header);
    *written += SECTOR;

    let fd = open_read(&pbuf[..=path_len]);
    if fd < 0 {
        return Err("open file");
    }
    let mut scratch = [0u8; SECTOR];
    let mut remaining = size as usize;
    while remaining > 0 {
        let want = remaining.min(SECTOR);
        let n = read_fd(fd, &mut scratch[..want]);
        if n <= 0 {
            close(fd);
            return Err("read file");
        }
        if *written + want as usize > buf.len() {
            close(fd);
            return Err("tar too large");
        }
        buf[*written..*written + n as usize].copy_from_slice(&scratch[..n as usize]);
        *written += n as usize;
        remaining -= n as usize;
        if (n as usize) < want {
            break;
        }
    }
    close(fd);
    while *written % SECTOR != 0 {
        if *written >= buf.len() {
            return Err("tar too large");
        }
        buf[*written] = 0;
        *written += 1;
    }
    Ok(())
}

/// Build the USTAR image of the live root into a fresh mmap buffer.
/// Returns the buffer slice at its final length (short of the two
/// terminating zero blocks, which we still append when space allows).
fn tar_root() -> Result<&'static [u8], &'static str> {
    let buf = alloc_bytes(TAR_CAP).ok_or("oom")?;
    let mut written = 0usize;
    tar_emit_dir(buf, &mut written, b"/", 1, true, 0)?;
    // Two zero blocks terminate the archive.
    for _ in 0..2 {
        if written + SECTOR <= buf.len() {
            buf[written..written + SECTOR].fill(0);
            written += SECTOR;
        }
    }
    Ok(&buf[..written])
}

fn write_at(fd: i64, byte_pos: u64, data: &[u8]) -> Result<(), &'static str> {
    if byte_pos % SECTOR as u64 != 0 || data.len() % SECTOR != 0 {
        return Err("alignment");
    }
    if lseek(fd, byte_pos as i64, SEEK_SET) < 0 {
        return Err("seek");
    }
    let mut done = 0usize;
    while done < data.len() {
        // SAFETY: the slice is a valid user range for the duration of the call.
        let n = unsafe {
            syscall(
                SYS_WRITE,
                fd as u64,
                data[done..].as_ptr() as u64,
                (data.len() - done) as u64,
                0,
                0,
                0,
            )
        };
        if n <= 0 {
            return Err("write");
        }
        done += n as usize;
    }
    Ok(())
}

fn readback(fd: i64, byte_pos: u64, expected: &[u8]) -> bool {
    // Compare in sectors so the check never needs the whole image in RAM.
    let mut sector = [0u8; SECTOR];
    let mut done = 0usize;
    if lseek(fd, byte_pos as i64, SEEK_SET) < 0 {
        return false;
    }
    while done < expected.len() {
        let want = (expected.len() - done).min(SECTOR);
        let n = read_fd(fd, &mut sector[..want]);
        if n != want as i64 || sector[..want] != expected[done..done + want] {
            return false;
        }
        done += want;
    }
    true
}

fn put_u16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_le_bytes());
}
fn put_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
fn put_u64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn crc32(data: &[u8]) -> u32 {
    // Reflected CRC-32 (IEEE), table-less: GPT structures are small.
    // The polynomial is XORed in only when the shifted-out bit was set,
    // expressed as an all-ones mask: 0 - (crc & 1).
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Minimal FAT16 writer for the fixed ESP layout.  The on-disk layout is
/// fully deterministic (same cluster assignment every install):
///   cluster 2: EFI dir, 3: EFI\BOOT dir, 4..: BOOTX64.EFI,
///   then ZOLDKERN.ELF, then INITRD.TAR (allocation order below).
/// Allocate a zeroed scratch buffer through anonymous `mmap` (the userland
/// runtime has no heap allocator).  The mapping lives for the process.
fn alloc_bytes(len: usize) -> Option<&'static mut [u8]> {
    let rounded = (len + 4095) & !4095u64 as usize;
    let addr = mmap(rounded as u64);
    if addr < 0 {
        return None;
    }
    // SAFETY: the kernel just mapped `rounded` writable private bytes.
    Some(unsafe { core::slice::from_raw_parts_mut(addr as *mut u8, len) })
}

const SPC: u32 = 4; // 512 * 4 = 2 KiB clusters
const RESERVED: u32 = 1;
const FATS: u32 = 2;
const ROOT_ENTRIES: u32 = 512;

fn fat_geometry(total_sectors: u32) -> (u32, u32) {
    let root_secs = ROOT_ENTRIES * 32 / SECTOR as u32;
    let mut fat_secs = 1u32;
    loop {
        let data_secs = total_sectors - RESERVED - root_secs - FATS * fat_secs;
        let clusters = data_secs / SPC;
        let need = (clusters + 2) * 2 / SECTOR as u32 + 1;
        if need == fat_secs {
            return (fat_secs, clusters);
        }
        fat_secs = need;
    }
}

fn dos_date() -> u16 {
    ((2020 - 1980) << 9) | (1 << 5) | 1
}

fn short_name(base: &[u8], ext: &[u8]) -> [u8; 11] {
    let mut out = [b' '; 11];
    out[..base.len()].copy_from_slice(base);
    out[8..8 + ext.len()].copy_from_slice(ext);
    out
}

fn dir_entry(name: [u8; 11], attr: u8, cluster: u16, size: u32) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[..11].copy_from_slice(&name);
    e[11] = attr;
    put_u16(&mut e, 16, dos_date());
    put_u16(&mut e, 18, dos_date());
    put_u16(&mut e, 24, dos_date());
    put_u16(&mut e, 20, 0);
    put_u16(&mut e, 22, cluster);
    put_u16(&mut e, 26, cluster & 0xFFFF);
    put_u32(&mut e, 28, size);
    e
}

struct FatLayout {
    fat_secs: u32,
    root_off: usize,
    data_off: usize,
}

fn cluster_off(layout: &FatLayout, cluster: u32) -> usize {
    layout.data_off + ((cluster - 2) * SPC * SECTOR as u32) as usize
}

fn build_esp(
    bootx64: &[u8],
    kernel: &[u8],
    initramfs: &[u8],
    total_sectors: u32,
) -> Result<&'static mut [u8], &'static str> {
    let (fat_secs, clusters) = fat_geometry(total_sectors);
    if clusters < 4085 || clusters >= 65525 {
        return Err("esp geometry");
    }
    let root_secs = ROOT_ENTRIES * 32 / SECTOR as u32;
    let root_off = (RESERVED + FATS * fat_secs) as usize * SECTOR;
    let data_secs = RESERVED + FATS * fat_secs + root_secs;
    let layout = FatLayout {
        fat_secs,
        root_off,
        data_off: data_secs as usize * SECTOR,
    };
    let img = alloc_bytes(total_sectors as usize * SECTOR).ok_or("esp oom")?;

    // Boot sector / BPB.
    img[0..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
    img[3..11].copy_from_slice(b"ZOLDOS  ");
    put_u16(img, 11, SECTOR as u16);
    img[13] = SPC as u8;
    put_u16(img, 14, RESERVED as u16);
    img[16] = FATS as u8;
    put_u16(img, 17, ROOT_ENTRIES as u16);
    img[21] = 0xF8;
    put_u16(img, 22, fat_secs as u16);
    put_u16(img, 24, 63);
    put_u16(img, 26, 255);
    put_u32(img, 32, total_sectors);
    img[36] = 0x80;
    img[38] = 0x29;
    put_u32(img, 39, 0x5A01D05);
    img[43..54].copy_from_slice(b"ZOLDOS ESP ");
    img[54..62].copy_from_slice(b"FAT16   ");
    img[510] = 0x55;
    img[511] = 0xAA;

    let cluster_bytes = (SPC * SECTOR as u32) as usize;
    let file_clusters = |size: usize| -> u32 {
        if size == 0 {
            0
        } else {
            ((size + cluster_bytes - 1) / cluster_bytes) as u32
        }
    };
    // Deterministic allocation: EFI dir (2), BOOT dir (3), then files.
    let efi_dir = 2u32;
    let boot_dir = 3u32;
    let efi_file = 4u32;
    let kern_file = efi_file + file_clusters(bootx64.len());
    let init_file = kern_file + file_clusters(kernel.len());
    let end = init_file + file_clusters(initramfs.len());
    if end - 2 > clusters {
        return Err("esp overflow");
    }

    let fat = alloc_bytes(fat_secs as usize * SECTOR).ok_or("fat oom")?;
    put_u16(fat, 0, 0xFFF8);
    put_u16(fat, 2, 0xFFFF);
    let chain = |fat: &mut [u8], start: u32, count: u32| {
        for i in 0..count {
            let value = if i + 1 < count {
                (start + i + 1) as u16
            } else {
                0xFFFF
            };
            put_u16(fat, (start + i) as usize * 2, value);
        }
    };
    chain(fat, efi_dir, 1);
    chain(fat, boot_dir, 1);
    chain(fat, efi_file, file_clusters(bootx64.len()));
    chain(fat, kern_file, file_clusters(kernel.len()));
    chain(fat, init_file, file_clusters(initramfs.len()));

    let write_file = |img: &mut [u8], start: u32, data: &[u8]| {
        let off = cluster_off(&layout, start);
        img[off..off + data.len()].copy_from_slice(data);
    };
    write_file(img, efi_file, bootx64);
    write_file(img, kern_file, kernel);
    write_file(img, init_file, initramfs);

    // Directory contents.
    let mut efi = [0u8; 3 * SECTOR];
    efi[..32].copy_from_slice(&dir_entry(short_name(b".", b""), 0x10, efi_dir as u16, 0));
    efi[32..64].copy_from_slice(&dir_entry(short_name(b"..", b""), 0x10, 0, 0));
    efi[64..96].copy_from_slice(&dir_entry(
        short_name(b"BOOT", b""),
        0x10,
        boot_dir as u16,
        0,
    ));
    let off = cluster_off(&layout, efi_dir);
    img[off..off + efi.len()].copy_from_slice(&efi);

    let mut boot = [0u8; 3 * SECTOR];
    boot[..32].copy_from_slice(&dir_entry(short_name(b".", b""), 0x10, boot_dir as u16, 0));
    boot[32..64].copy_from_slice(&dir_entry(short_name(b"..", b""), 0x10, efi_dir as u16, 0));
    boot[64..96].copy_from_slice(&dir_entry(
        short_name(b"BOOTX64", b"EFI"),
        0x20,
        efi_file as u16,
        bootx64.len() as u32,
    ));
    let off = cluster_off(&layout, boot_dir);
    img[off..off + boot.len()].copy_from_slice(&boot);

    let mut root = [0u8; SECTOR];
    root[..32].copy_from_slice(&dir_entry(short_name(b"ZOLDOS ESP", b""), 0x08, 0, 0));
    root[32..64].copy_from_slice(&dir_entry(short_name(b"EFI", b""), 0x10, efi_dir as u16, 0));
    root[64..96].copy_from_slice(&dir_entry(
        short_name(b"INITRD", b"TAR"),
        0x20,
        init_file as u16,
        initramfs.len() as u32,
    ));
    root[96..128].copy_from_slice(&dir_entry(
        short_name(b"ZOLDKERN", b"ELF"),
        0x20,
        kern_file as u16,
        kernel.len() as u32,
    ));
    img[root_off..root_off + root.len()].copy_from_slice(&root);

    // Both FAT copies (fat is already the serialized byte image).
    for copy in 0..FATS {
        let off = (RESERVED + copy * fat_secs) as usize * SECTOR;
        img[off..off + fat.len()].copy_from_slice(fat);
    }
    Ok(img)
}

fn guid_bytes(text: &str) -> [u8; 16] {
    // Parse "XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX" text form into the
    // mixed-endian GPT byte order (first three fields little-endian).
    let mut nibbles = [0u8; 32];
    let mut n = 0usize;
    for &b in text.as_bytes() {
        if b == b'-' {
            continue;
        }
        if n >= 32 {
            break;
        }
        nibbles[n] = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => 0,
        };
        n += 1;
    }
    let mut fields = [[0u8; 16]; 1];
    let val = |a: usize, b: usize| -> u8 { (nibbles[a] << 4) | nibbles[b] };
    // field 1: 4 bytes LE
    fields[0][0] = val(6, 7);
    fields[0][1] = val(4, 5);
    fields[0][2] = val(2, 3);
    fields[0][3] = val(0, 1);
    // field 2: 2 bytes LE
    fields[0][4] = val(10, 11);
    fields[0][5] = val(8, 9);
    // field 3: 2 bytes LE
    fields[0][6] = val(14, 15);
    fields[0][7] = val(12, 13);
    // fields 4/5: as-is
    for i in 0..8 {
        fields[0][8 + i] = val(16 + i * 2, 17 + i * 2);
    }
    fields[0]
}

fn write_gpt_headers(fd: i64, total_sectors: u64, esp_sectors: u64,
                     root_lba: u64, root_sectors: u64) -> Result<(), &'static str> {
    // Protective MBR is written by the caller (it must carry the BIOS
    // stage 1 boot code); here we write headers + entries only.
    let esp_type = guid_bytes("C12A7328-F81F-11D2-BA4B-00A0C93EC93B");
    let root_type = guid_bytes("D4B3A1C2-F6E5-7890-ABCD-EF1234567890");
    let esp_guid = guid_bytes("5A4C4431-4553-5031-8000-000000000001");
    let root_guid = guid_bytes("5A4C4431-4553-5031-8000-000000000002");
    let disk_guid = guid_bytes("11111111-2222-3333-4444-555555555555");

    let mut entries = [0u8; 128 * 128];
    // Entry 0: EFI System Partition.
    entries[..16].copy_from_slice(&esp_type);
    entries[16..32].copy_from_slice(&esp_guid);
    put_u64(&mut entries, 32, ESP_LBA);
    put_u64(&mut entries, 40, ESP_LBA + esp_sectors - 1);
    put_u64(&mut entries, 48, 0);
    for (i, ch) in "ZoldOS ESP".encode_utf16().enumerate() {
        put_u16(&mut entries, 56 + i * 2, ch);
    }
    // Entry 1: Zold root UFS2 partition.
    let off = 128;
    entries[off..off + 16].copy_from_slice(&root_type);
    entries[off + 16..off + 32].copy_from_slice(&root_guid);
    put_u64(&mut entries, off + 32, root_lba);
    put_u64(&mut entries, off + 40, root_lba + root_sectors - 1);
    put_u64(&mut entries, off + 48, 0);
    for (i, ch) in "ZoldOS root".encode_utf16().enumerate() {
        put_u16(&mut entries, off + 56 + i * 2, ch);
    }
    let entries_crc = crc32(&entries);

    let make_header = |current: u64, backup: u64, entries_lba: u64| -> [u8; SECTOR] {
        let mut h = [0u8; SECTOR];
        h[..8].copy_from_slice(b"EFI PART");
        put_u32(&mut h, 8, 0x0001_0000);
        put_u32(&mut h, 12, 92);
        put_u64(&mut h, 24, current);
        put_u64(&mut h, 32, backup);
        put_u64(&mut h, 40, 34);
        put_u64(&mut h, 48, total_sectors - 34);
        h[56..72].copy_from_slice(&disk_guid);
        put_u64(&mut h, 72, entries_lba);
        put_u32(&mut h, 80, 128);
        put_u32(&mut h, 84, 128);
        put_u32(&mut h, 88, entries_crc);
        let crc = crc32(&h[..92]);
        put_u32(&mut h, 16, crc);
        h
    };

    let primary = make_header(1, total_sectors - 1, 2);
    write_at(fd, SECTOR as u64, &primary)?;
    write_at(fd, 2 * SECTOR as u64, &entries)?;

    let backup_header = make_header(total_sectors - 1, 1, total_sectors - 33);
    write_at(fd, (total_sectors - 33) * SECTOR as u64, &entries)?;
    write_at(fd, (total_sectors - 1) * SECTOR as u64, &backup_header)?;
    Ok(())
}

fn confirm(target: &str) -> bool {
    print("install: erase ");
    print(target);
    print(" and write a bootable ZoldOS disk? [y/N] ");
    let mut answer = [0u8; 32];
    let n = read_line(0, &mut answer);
    let text = core::str::from_utf8(&answer[..n]).unwrap_or("");
    matches!(text, "y" | "Y" | "yes" | "YES")
}

fn open_rw(path: &str) -> i64 {
    const O_RDWR: u64 = 2;
    let mut pbuf = [0u8; 512];
    let cpath = cstr(path, &mut pbuf);
    // SAFETY: path is NUL-terminated in pbuf for the call.
    unsafe {
        syscall(
            SYS_OPENAT,
            AT_FDCWD,
            cpath.as_ptr() as u64,
            O_RDWR,
            0,
            0,
            0,
        )
    }
}

fn usage() -> ! {
    eprint("usage: install <target> [--yes]\n");
    eprint("  <target>  /dev/hda|hdb (IDE) or /dev/sda../dev/sdf (SATA)\n");
    eprint("  --yes     skip the interactive confirmation\n");
    exit(2)
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    if argc < 2 {
        usage();
    }
    let Some(target) = get_arg(argv, 1) else {
        usage()
    };
    let mut assume_yes = false;
    for index in 2..argc as usize {
        match get_arg(argv, index) {
            Some("--yes") | Some("-y") => assume_yes = true,
            _ => usage(),
        }
    }
    let is_sata = target.starts_with("/dev/sd");
    if target != "/dev/hda" && target != "/dev/hdb" && !is_sata {
        err("target must be /dev/hda|hdb (IDE) or /dev/sd.. (SATA)");
    }

    // Payloads first: refuse to touch the disk without every piece.
    let mut stage1 = [0u8; SECTOR];
    if read_file("/boot/stage1.bin", &mut stage1).map_err(|_| "stage1") == Err("stage1")
        || stage1[510] != 0x55
        || stage1[511] != 0xAA
    {
        err("missing/invalid /boot/stage1.bin payload");
    }
    let mut stage2 = [0u8; 63 * SECTOR];
    let stage2_len = match read_file("/boot/stage2.bin", &mut stage2) {
        Ok(n) if n > 0 && n <= stage2.len() => n,
        _ => err("missing /boot/stage2.bin payload"),
    };
    let bootx64_buf = alloc_bytes(1024 * 1024).unwrap_or_else(|| err("oom"));
    let bootx64_len = match read_file("/boot/BOOTX64.EFI", bootx64_buf) {
        Ok(n) => n,
        Err(_) => err("missing /boot/BOOTX64.EFI payload"),
    };
    let bootx64 = &bootx64_buf[..bootx64_len];
    let kernel_buf = alloc_bytes(8 * 1024 * 1024).unwrap_or_else(|| err("oom"));
    let kernel_len = match read_file("/boot/zold-kernel", kernel_buf) {
        Ok(n) => n,
        Err(_) => err("missing /boot/zold-kernel payload (host build step)"),
    };
    let kernel = &kernel_buf[..kernel_len];
    if kernel_len < 4 || &kernel[..4] != b"\x7fELF" {
        err("/boot/zold-kernel is not an ELF file");
    }

    // Rebuilt from the live root: the installed system is exactly what
    // is running now (see tar_root).
    let initramfs = match tar_root() {
        Ok(slice) => slice,
        Err(stage) => {
            eprint("install: cannot build initramfs payload (");
            eprint(stage);
            eprint(")\n");
            exit(1);
        }
    };
    let initramfs_len = initramfs.len();
    if initramfs_len == 0 {
        err("live root produced an empty initramfs");
    }
    let fd = open_rw(target);
    if fd < 0 {
        err("cannot open target (root required, drive present?)");
    }

    // Size probe through SEEK_END (block fds report the ATA capacity).
    let capacity = lseek(fd, 0, SEEK_END);
    if capacity <= 0 {
        close(fd);
        err("target size probe failed");
    }
    let total_sectors = (capacity as u64) / SECTOR as u64;
    let cap_sectors = MAX_DISK_MIB * 1024 * 1024 / SECTOR as u64;
    // AHCI reports 0xFFFF_FFFF sectors (~2 TiB) when IDENTIFY fails; fall back
    // to the installer's 64 MiB cap so GPT backup is written within the image.
    let total_sectors = if total_sectors == 0xFFFF_FFFF {
        cap_sectors
    } else {
        total_sectors
    };
    let needed = RAW_KERNEL_LBA
        + (kernel_len as u64).div_ceil(SECTOR as u64)
        + (initramfs_len as u64).div_ceil(SECTOR as u64)
        + 33;
    if total_sectors < needed || total_sectors > cap_sectors {
        close(fd);
        err("target disk too small (or beyond the 64 MiB installer cap)");
    }

    print("install: ");
    print(target);
    print(" (");
    print_u64(total_sectors * SECTOR as u64 / (1024 * 1024));
    print(" MiB) kernel=");
    print_u64(kernel_len as u64);
    print(" initramfs=");
    print_u64(initramfs_len as u64);
    print("\n");
    if !assume_yes && !confirm(target) {
        close(fd);
        print("install: aborted, disk untouched\n");
        exit(1);
    }
    // 1. ESP image.
    let esp = match build_esp(bootx64, kernel, initramfs, ESP_SECTORS as u32) {
        Ok(v) => v,
        Err(stage) => {
            close(fd);
            eprint("install: ESP build failed (");
            eprint(stage);
            eprint(")\n");
            exit(1);
        }
    };
    if let Err(stage) = write_at(fd, ESP_LBA * SECTOR as u64, &esp) {
        close(fd);
        err(stage);
    }
    let kernel_sectors = (kernel_len as u64).div_ceil(SECTOR as u64);
    let init_sectors = (initramfs_len as u64).div_ceil(SECTOR as u64);
    let init_lba = RAW_KERNEL_LBA + kernel_sectors;
    write_padded(fd, RAW_KERNEL_LBA, kernel);
    write_padded(fd, init_lba, initramfs);

    // Root UFS2 partition starts right after the raw kernel + initramfs.
    let root_lba = init_lba + init_sectors;
    let root_sectors = total_sectors - root_lba;
    if root_sectors < 64 {
        close(fd);
        err("target disk too small for a root partition");
    }

    // 3. BIOS stage 2 (LBA 34) + config (LBA 97).
    let mut s2padded = [0u8; 63 * SECTOR];
    s2padded[..stage2_len].copy_from_slice(&stage2[..stage2_len]);
    if let Err(stage) = write_at(fd, STAGE2_LBA * SECTOR as u64, &s2padded) {
        close(fd);
        err(stage);
    }
    let mut config = [0u8; SECTOR];
    config[..4].copy_from_slice(b"ZLD1");
    put_u32(&mut config, 4, RAW_KERNEL_LBA as u32);
    put_u32(&mut config, 8, kernel_sectors as u32);
    put_u32(&mut config, 12, init_lba as u32);
    put_u32(&mut config, 16, init_sectors as u32);
    put_u32(&mut config, 20, initramfs_len as u32);
    put_u32(&mut config, 24, kernel_len as u32);
    if let Err(stage) = write_at(fd, CONFIG_LBA * SECTOR as u64, &config) {
        close(fd);
        err(stage);
    }

    // 4. Protective MBR carrying stage 1 (partition type 0xEE, covers
    //    the whole disk up to the 32-bit field limit).
    let mut mbr = [0u8; SECTOR];
    mbr[..SECTOR].copy_from_slice(&stage1);
    let entry = 446usize;
    mbr[entry] = 0x00;
    mbr[entry + 1..entry + 4].copy_from_slice(&[0x00, 0x02, 0x00]);
    mbr[entry + 4] = 0xEE;
    mbr[entry + 5..entry + 8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    put_u32(&mut mbr, entry + 8, 1);
    let pmbr_sectors = (total_sectors - 1).min(0xFFFF_FFFF);
    put_u32(&mut mbr, entry + 12, pmbr_sectors as u32);
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    if let Err(stage) = write_at(fd, 0, &mbr) {
        close(fd);
        err(stage);
    }

    // 5. GPT headers + entries (primary and backup).
    if let Err(stage) = write_gpt_headers(fd, total_sectors, ESP_SECTORS, root_lba, root_sectors) {
        close(fd);
        err(stage);
    }

    // 6. Format the root partition as UFS2 and seed it from the initramfs.
    if ufs2_format(fd, root_lba, root_sectors) < 0 {
        close(fd);
        err("ufs2 format/seed of root partition failed");
    }
    // 6. Read-back verification of the pieces that boot the machine.
    let ok = readback(fd, 0, &mbr)
        && readback(fd, CONFIG_LBA * SECTOR as u64, &config)
        && readback(fd, RAW_KERNEL_LBA * SECTOR as u64, &kernel_buf[..SECTOR]);
    close(fd);
    if !ok {
        err("read-back verification failed");
    }
    print("install: done. Reboot and select the disk; BIOS and UEFI both boot it.\n");
    exit(0)
}

fn write_padded(fd: i64, lba: u64, data: &[u8]) {
    let padded_len = (data.len() + SECTOR - 1) / SECTOR * SECTOR;
    let mut scratch = [0u8; SECTOR];
    let mut done = 0usize;
    while done < data.len() {
        let want = (data.len() - done).min(SECTOR);
        scratch[..want].copy_from_slice(&data[done..done + want]);
        if want < SECTOR {
            scratch[want..].fill(0);
        }
        if let Err(stage) = write_at(fd, lba * SECTOR as u64 + done as u64, &scratch) {
            eprint("install: raw write failed at offset ");
            print_u64(done as u64);
            eprint(" (");
            eprint(stage);
            eprint(")\n");
            exit(1);
        }
        done += want;
    }
    if padded_len > data.len() {
        // The final sector was already zero-padded above.
    }
}

fn print_u64(mut value: u64) {
    if value == 0 {
        print("0");
        return;
    }
    let mut digits = [0u8; 20];
    let mut pos = digits.len();
    while value > 0 {
        pos -= 1;
        digits[pos] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    let _ = write_all(1, &digits[pos..]);
}
