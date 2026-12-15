//! Native ELF inspection tools (binutils subset): `nm`, `readelf`,
//! `objdump`.
//!
//! One binary, personality selected by `argv[0]` basename (the same
//! trick as the `kash`/`kzsh` launchers use through `exec -a`).  It is a
//! deliberate subset of GNU binutils:
//!
//! * `nm [-a] [file]` — list symbols from `.symtab`/`.dynsym` as
//!   `value type name`.  A file argument is required (no default).
//! * `readelf [-h] [-S] [-l] [-s] [file]` — ELF header, section headers,
//!   program headers, symbol tables.  Flags combine; with none, header
//!   + sections are shown.
//! * `objdump [-h] [-t] [-d] [file]` — section headers (`-h`), symbol
//!   table (`-t`), and a raw hex dump of allocatable executable
//!   sections (`-d` is a hex dump, *not* a disassembler — this program
//!   has no instruction decoder and says so).
//!
//! ELF64 little-endian only (the only format this tree produces), no
//! allocator: the input file is mapped with `mmap` bounded at 16 MiB,
//! mirroring `xz`.  Malformed input is rejected with a diagnostic
//! instead of being walked off the end of the buffer.
#![no_std]
#![no_main]

use zoldrt::*;

const MAX_ELF: u64 = 16 * 1024 * 1024;
const MAX_PATH: usize = 512;
const EHDR_SIZE: usize = 64;
const PHDR_SIZE: usize = 56;
const SHDR_SIZE: usize = 64;
const SYM_SIZE: usize = 24;

const SHT_SYMTAB: u32 = 2;
const SHT_DYNSYM: u32 = 11;

const SHF_WRITE: u64 = 0x1;
const SHF_ALLOC: u64 = 0x2;
const SHF_EXECINSTR: u64 = 0x4;

fn u16le(d: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([d[at], d[at + 1]])
}
fn u32le(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
}
fn u64le(d: &[u8], at: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&d[at..at + 8]);
    u64::from_le_bytes(b)
}

fn cpath<'a>(text: &str, buffer: &'a mut [u8; MAX_PATH]) -> &'a [u8] {
    let count = text.len().min(buffer.len().saturating_sub(1));
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

fn hex64(mut value: u64) {
    if value == 0 {
        print_byte(b'0');
        return;
    }
    let mut buf = [0u8; 16];
    let mut i = 16usize;
    while value > 0 && i > 0 {
        i -= 1;
        let digit = (value & 0xF) as u8;
        buf[i] = if digit < 10 { b'0' + digit } else { b'a' + digit - 10 };
        value >>= 4;
    }
    for &b in &buf[i..] {
        print_byte(b);
    }
}

fn hexn(value: u64, width: usize) {
    let mut shift = ((width - 1) * 4) as u32;
    loop {
        let digit = ((value >> shift) & 0xF) as u8;
        print_byte(if digit < 10 { b'0' + digit } else { b'a' + digit - 10 });
        if shift == 0 {
            break;
        }
        shift -= 4;
    }
}

fn hex_byte(b: u8) {
    let hi = b >> 4;
    let lo = b & 0xF;
    print_byte(if hi < 10 { b'0' + hi } else { b'a' + hi - 10 });
    print_byte(if lo < 10 { b'0' + lo } else { b'a' + lo - 10 });
}

fn dec(mut value: u64) {
    if value == 0 {
        print_byte(b'0');
        return;
    }
    let mut buf = [0u8; 20];
    let mut i = 20usize;
    while value > 0 {
        i -= 1;
        buf[i] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    for &b in &buf[i..] {
        print_byte(b);
    }
}

struct Elf<'a> {
    data: &'a [u8],
    phoff: u64,
    shoff: u64,
    phnum: u16,
    shnum: u16,
    shstrndx: u16,
    entry: u64,
}

fn section_name<'a>(elf: &Elf<'a>, index: usize) -> &'a str {
    let data = elf.data;
    if (elf.shstrndx as usize) >= (elf.shnum as usize) || elf.shoff == 0 {
        return "";
    }
    let str_hdr = elf.shoff as usize + (elf.shstrndx as usize) * SHDR_SIZE;
    if str_hdr + SHDR_SIZE > data.len() {
        return "";
    }
    let str_off = u64le(data, str_hdr + 24) as usize;
    let str_bound = (u64le(data, str_hdr + 24) + u64le(data, str_hdr + 32)).min(data.len() as u64) as usize;
    let hdr = elf.shoff as usize + index * SHDR_SIZE;
    if hdr + SHDR_SIZE > data.len() {
        return "";
    }
    let start = str_off.saturating_add(u32le(data, hdr) as usize);
    if start >= str_bound {
        return "";
    }
    let mut end = start;
    while end < str_bound && data[end] != 0 {
        end += 1;
    }
    core::str::from_utf8(&data[start..end]).unwrap_or("")
}

fn parse_elf(data: &[u8]) -> Result<Elf<'_>, &'static str> {
    if data.len() < EHDR_SIZE {
        return Err("file too small for an ELF header");
    }
    if &data[0..4] != b"\x7fELF" {
        return Err("not an ELF file (bad magic)");
    }
    if data[4] != 2 {
        return Err("not an ELF64 file (EI_CLASS != 2)");
    }
    if data[5] != 1 {
        return Err("not a little-endian ELF (EI_DATA != 1)");
    }
    Ok(Elf {
        data,
        entry: u64le(data, 24),
        phoff: u64le(data, 32),
        shoff: u64le(data, 40),
        phnum: u16le(data, 56),
        shnum: u16le(data, 60),
        shstrndx: u16le(data, 62),
    })
}

fn phdr_at(elf: &Elf, i: usize) -> Option<(u32, u64, u64, u64, u64)> {
    let at = elf.phoff as usize + i * PHDR_SIZE;
    if at + PHDR_SIZE > elf.data.len() {
        return None;
    }
    let d = elf.data;
    Some((
        u32le(d, at),
        u64le(d, at + 8),
        u64le(d, at + 16),
        u64le(d, at + 32),
        u64le(d, at + 40),
    ))
}

fn shdr_at(elf: &Elf, i: usize) -> Option<(u32, u32, u64, u64, u64, u64, u64, u64)> {
    let at = elf.shoff as usize + i * SHDR_SIZE;
    if at + SHDR_SIZE > elf.data.len() {
        return None;
    }
    let d = elf.data;
    Some((
        u32le(d, at),
        u32le(d, at + 4),
        u64le(d, at + 8),
        u64le(d, at + 16),
        u64le(d, at + 24),
        u64le(d, at + 32),
        u32le(d, at + 40) as u64,
        u64le(d, at + 56),
    ))
}

fn type_letter(info: u8, shndx: u16, flags: u64) -> u8 {
    // GNU nm convention: uppercase for global/weak, lowercase for local.
    let bind = info >> 4;
    let local = bind == 0;
    let lower = |c: u8| if local { c + 32 } else { c };
    if shndx == 0 {
        return if bind == 2 { b'w' } else { b'U' };
    }
    if shndx == 0xFFF1 {
        // SHN_ABS: file/section markers land here; show as 'A'/'a'.
        return lower(b'A');
    }
    if flags & SHF_EXECINSTR != 0 {
        return lower(b'T');
    }
    if flags & SHF_WRITE != 0 {
        return lower(b'D');
    }
    if flags & SHF_ALLOC != 0 {
        return lower(b'R');
    }
    lower(b'B')
}

fn sym_name<'a>(data: &'a [u8], str_off: u64, str_size: u64, name_off: u32) -> &'a str {
    let start = (str_off as usize).saturating_add(name_off as usize);
    let limit = (str_off as usize).saturating_add(str_size as usize).min(data.len());
    if start >= limit {
        return "";
    }
    let mut end = start;
    while end < limit && data[end] != 0 {
        end += 1;
    }
    core::str::from_utf8(&data[start..end]).unwrap_or("")
}

struct SymTable {
    count: usize,
    off: u64,
    link: u64,
    is_dyn: bool,
}

fn symtab_sections(elf: &Elf) -> [Option<SymTable>; 2] {
    let mut out: [Option<SymTable>; 2] = [None, None];
    let mut slot = 0usize;
    for i in 0..elf.shnum as usize {
        if let Some((_, typ, _, _, off, size, link, entsize)) = shdr_at(elf, i) {
            if (typ == SHT_SYMTAB || typ == SHT_DYNSYM) && slot < 2 {
                let step = if entsize == 0 { SYM_SIZE as u64 } else { entsize };
                out[slot] = Some(SymTable {
                    count: (size / step) as usize,
                    off,
                    link,
                    is_dyn: typ == SHT_DYNSYM,
                });
                slot += 1;
            }
        }
    }
    out
}

fn strtab_for(elf: &Elf, link: u64) -> (u64, u64) {
    if let Some((_, _, _, _, off, size, _, _)) = shdr_at(elf, link as usize) {
        (off, size)
    } else {
        (0, 0)
    }
}

fn sym_at(elf: &Elf, t: &SymTable, k: usize) -> (u32, u8, u16, u64, u32) {
    // (name_off, info, shndx, value, size)
    let at = t.off as usize + k * SYM_SIZE;
    if at + SYM_SIZE > elf.data.len() {
        return (0, 0, 0, 0, 0);
    }
    (
        u32le(elf.data, at),
        elf.data[at + 4],
        u16le(elf.data, at + 6),
        u64le(elf.data, at + 8),
        u32le(elf.data, at + 16),
    )
}

fn show_header(elf: &Elf, path: &str) {
    print(path);
    print(":\n");
    print("  Class:                         ELF64 (little-endian)\n");
    print("  Type:                          ");
    dec(u16le(elf.data, 16) as u64);
    print("\n  Machine:                       ");
    dec(u16le(elf.data, 18) as u64);
    print("\n  Entry point address:           0x");
    hex64(elf.entry);
    print("\n  Start of program headers:      ");
    dec(elf.phoff);
    print(" (bytes into file)\n");
    print("  Start of section headers:      ");
    dec(elf.shoff);
    print(" (bytes into file)\n");
    print("  Size of program headers:       56 (bytes)\n");
    print("  Number of program headers:     ");
    dec(elf.phnum as u64);
    print("\n");
    print("  Size of section headers:       64 (bytes)\n");
    print("  Number of section headers:     ");
    dec(elf.shnum as u64);
    print("\n");
    print("  Section header string table index: ");
    dec(elf.shstrndx as u64);
    print("\n");
}

fn show_sections(elf: &Elf) {
    print("\nSection Headers:\n");
    print("  [Nr] Name              Type            Address          Off    Size   ES Flg Lk Inf Al\n");
    for i in 0..elf.shnum as usize {
        let Some((_, typ, flags, addr, off, size, link, entsize)) = shdr_at(elf, i) else {
            continue;
        };
        print("  [");
        dec(i as u64);
        print("] ");
        print(section_name(elf, i));
        print("  type=");
        dec(typ as u64);
        print(" addr=0x");
        hexn(addr, 16);
        print(" off=0x");
        hex64(off);
        print(" size=0x");
        hex64(size);
        print(" es=");
        dec(entsize);
        print(" flg=");
        dec(flags);
        print(" lk=");
        dec(link);
        print("\n");
    }
}

fn show_program_headers(elf: &Elf) {
    print("\nProgram Headers:\n");
    print("  Type            Offset   VirtAddr   FileSz   MemSz\n");
    for i in 0..elf.phnum as usize {
        let Some((typ, off, vaddr, filesz, memsz)) = phdr_at(elf, i) else {
            continue;
        };
        print("  ");
        dec(typ as u64);
        print("  off=0x");
        hex64(off);
        print(" vaddr=0x");
        hex64(vaddr);
        print(" filesz=0x");
        hex64(filesz);
        print(" memsz=0x");
        hex64(memsz);
        print("\n");
    }
}

fn print_sym_row(elf: &Elf, t: &SymTable, str_off: u64, str_size: u64, k: usize) {
    let (name_off, info, shndx, val, size) = sym_at(elf, t, k);
    dec(k as u64);
    print(": ");
    hexn(val, 16);
    print(" size=");
    dec(size as u64);
    print(" info=");
    dec(info as u64);
    print(" shndx=");
    dec(shndx as u64);
    print(" ");
    print(sym_name(elf.data, str_off, str_size, name_off));
    print("\n");
}

fn show_symbols(elf: &Elf, by_address: bool) {
    let tables = symtab_sections(elf);
    let mut any = false;
    for table in tables.iter() {
        let Some(t) = table else { continue };
        any = true;
        let (str_off, str_size) = strtab_for(elf, t.link);
        print("\nSymbol table '");
        print(if t.is_dyn { ".dynsym'" } else { ".symtab'" });
        print(":\n  Num: Value Size Type Bind Ndx Name\n");
        if by_address && t.count > 0 {
            // Repeated minimum selection with a seen-set; tables in
            // this tree are far below the bound.
            let limit = t.count.min(8192);
            let mut seen = [false; 8192];
            let mut emitted = 0usize;
            while emitted < limit {
                let mut best: Option<usize> = None;
                let mut best_val: u64 = 0;
                for k in 0..limit {
                    if seen[k] {
                        continue;
                    }
                    let (_, _, _, val, _) = sym_at(elf, t, k);
                    if best.is_none() || val < best_val {
                        best = Some(k);
                        best_val = val;
                    }
                }
                let Some(k) = best else { break };
                seen[k] = true;
                print_sym_row(elf, t, str_off, str_size, k);
                emitted += 1;
            }
            // Symbols past the bound (none expected) in table order.
            for k in limit..t.count {
                print_sym_row(elf, t, str_off, str_size, k);
            }
        } else {
            for k in 0..t.count {
                print_sym_row(elf, t, str_off, str_size, k);
            }
        }
    }
    if !any {
        print("\n(no symbol tables)\n");
    }
}

fn show_nm(elf: &Elf) {
    let tables = symtab_sections(elf);
    let mut any = false;
    for table in tables.iter() {
        let Some(t) = table else { continue };
        any = true;
        let (str_off, str_size) = strtab_for(elf, t.link);
        for k in 0..t.count {
            let (name_off, info, shndx, value, _) = sym_at(elf, t, k);
            // GNU nm omits the null symbol (index 0) by default.
            if k == 0 {
                continue;
            }
            // GNU nm omits STT_FILE/STT_SECTION symbols by default.
            let sym_type = info & 0xF;
            if sym_type == 3 || sym_type == 4 {
                continue;
            }
            let flags = if (shndx as usize) < (elf.shnum as usize) {
                shdr_at(elf, shndx as usize).map(|s| s.2).unwrap_or(0)
            } else {
                0
            };
            if shndx == 0 {
                print("                 ");
            } else {
                hexn(value, 16);
                print(" ");
            }
            print_byte(type_letter(info, shndx, flags));
            print(" ");
            print(sym_name(elf.data, str_off, str_size, name_off));
            print("\n");
        }
    }
    if !any {
        print("(no symbols)\n");
    }
}

fn show_hexdump(elf: &Elf) {
    print("\nHex dump of allocatable executable sections (not a disassembly):\n");
    for i in 0..elf.shnum as usize {
        let Some((_, _, flags, addr, off, size, _, _)) = shdr_at(elf, i) else {
            continue;
        };
        if flags & SHF_ALLOC == 0 || flags & SHF_EXECINSTR == 0 || size == 0 {
            continue;
        }
        print(section_name(elf, i));
        print(":\n");
        let start = off as usize;
        if start >= elf.data.len() {
            continue;
        }
        let end = (off + size).min(elf.data.len() as u64) as usize;
        let mut at = start;
        while at < end {
            print(" ");
            hex64(addr + (at - start) as u64);
            print("  ");
            let row_end = (at + 16).min(end);
            for j in at..row_end {
                hex_byte(elf.data[j]);
                print(" ");
            }
            print("\n");
            at = row_end;
        }
    }
}

fn usage(tool: &str) -> ! {
    eprint("usage: ");
    eprint(tool);
    eprint(" [options] <elf-file>\n");
    if tool == "nm" {
        eprint("  nm [-a] <file>   list symbols\n");
    } else if tool == "readelf" {
        eprint("  readelf [-h] [-S] [-l] [-s] <file>   header/sections/programs/symbols\n");
    } else if tool == "objdump" {
        eprint("  objdump [-h] [-t] [-d] <file>   sections/symbols/hexdump (no disassembler)\n");
    } else {
        eprint("  invoke as nm, readelf, or objdump (argv[0])\n");
    }
    exit(2);
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8, _envp: *const *const u8) -> ! {
    let argv0 = get_arg(argv, 0).unwrap_or("elftools");
    let base = argv0.rsplit('/').next().unwrap_or(argv0);
    let tool: &str = match base {
        "nm" | "readelf" | "objdump" => base,
        _ => "elftools",
    };
    let mut opt_h = false;
    let mut opt_s = false;
    let mut opt_l = false;
    let mut opt_t = false;
    let mut opt_d = false;
    let mut opt_a = false;
    let mut file: Option<&str> = None;
    for index in 1..argc as usize {
        let Some(arg) = get_arg(argv, index) else { continue };
        if arg == "--help" {
            usage(tool);
        }
        if arg.starts_with('-') && arg.len() > 1 && arg != "-" {
            let mut ok = true;
            for c in arg[1..].chars() {
                if !matches!(c, 'h' | 'S' | 'l' | 's' | 't' | 'd' | 'a') {
                    ok = false;
                    break;
                }
            }
            if !ok {
                eprint(tool);
                eprint(": unknown option: ");
                eprint(arg);
                eprint("\n");
                usage(tool);
            }
            for c in arg[1..].chars() {
                match c {
                    'h' => opt_h = true,
                    'S' => opt_s = true,
                    'l' => opt_l = true,
                    's' => {
                        opt_t = true;
                    }
                    't' => opt_t = true,
                    'd' => opt_d = true,
                    'a' => opt_a = true,
                    _ => {}
                }
            }
            continue;
        }
        if file.is_none() {
            file = Some(arg);
        } else {
            eprint(tool);
            eprint(": extra operand: ");
            eprint(arg);
            eprint("\n");
            usage(tool);
        }
    }
    let Some(path) = file else {
        usage(tool);
    };
    let mut buf = [0u8; MAX_PATH];
    let p = cpath(path, &mut buf);
    let size = file_size(p);
    if size < 0 {
        eprint(tool);
        eprint(": ");
        eprint(path);
        eprint(": cannot stat\n");
        exit(1);
    }
    let size = size as u64;
    if size == 0 || size > MAX_ELF {
        eprint(tool);
        eprint(": ");
        eprint(path);
        eprint(": file too large for this tool (16 MiB limit)\n");
        exit(1);
    }
    let fd = open_read(p);
    if fd < 0 {
        eprint(tool);
        eprint(": ");
        eprint(path);
        eprint(": cannot open\n");
        exit(1);
    }
    let mapping = mmap(size);
    if mapping < 0 {
        eprint(tool);
        eprint(": out of memory (mmap failed)\n");
        close(fd);
        exit(1);
    }
    // SAFETY: mapping is `size` writable bytes for this call.
    let data: &mut [u8] =
        unsafe { core::slice::from_raw_parts_mut(mapping as *mut u8, size as usize) };
    let mut got = 0usize;
    let mut ok = true;
    loop {
        let count = read_fd(fd, &mut data[got..]);
        if count < 0 {
            ok = false;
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
    close(fd);
    if !ok {
        eprint(tool);
        eprint(": ");
        eprint(path);
        eprint(": read error\n");
        munmap(mapping as u64, size);
        exit(1);
    }
    let elf = match parse_elf(&data[..got]) {
        Ok(e) => e,
        Err(msg) => {
            eprint(tool);
            eprint(": ");
            eprint(path);
            eprint(": ");
            eprint(msg);
            eprint("\n");
            munmap(mapping as u64, size);
            exit(1);
        }
    };
    let mut status = 0;
    if tool == "nm" {
        show_nm(&elf);
    } else if tool == "readelf" {
        if !opt_h && !opt_s && !opt_l && !opt_t {
            show_header(&elf, path);
            show_sections(&elf);
        } else {
            if opt_h {
                show_header(&elf, path);
            }
            if opt_s {
                show_sections(&elf);
            }
            if opt_l {
                show_program_headers(&elf);
            }
            if opt_t {
                show_symbols(&elf, opt_a);
            }
        }
    } else if tool == "objdump" {
        if !opt_h && !opt_t && !opt_d {
            show_sections(&elf);
        } else {
            if opt_h {
                show_sections(&elf);
            }
            if opt_t {
                show_symbols(&elf, opt_a);
            }
            if opt_d {
                show_hexdump(&elf);
            }
        }
    } else {
        eprint("elftools: invoke as nm, readelf, or objdump (argv[0])\n");
        status = 2;
    }
    munmap(mapping as u64, size);
    exit(status)
}
