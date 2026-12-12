//! zold-loader-efi — independent UEFI bootloader for Zold-Kernel.
//!
//! Plain freestanding Rust (no_std), compiled for the host ELF target and
//! converted to a PE32+ EFI application with objcopy (see
//! scripts/efi-build.sh).  It:
//!   1. finds the boot volume (LoadedImage device or any SimpleFileSystem),
//!   2. reads `zold-kernel` (ELF64) and `initramfs.tar` from it,
//!   3. loads the ELF PT_LOAD segments at their physical addresses,
//!   4. queries the Graphics Output Protocol for a linear framebuffer,
//!   5. exits boot services, builds a Multiboot2 info block (cmdline,
//!      bootloader name, initramfs module, basic meminfo, memory map
//!      converted from the EFI map, framebuffer tag), and
//!   6. far-jumps in 32-bit protected mode to the kernel entry with
//!      EAX = Multiboot2 magic and EBX = info pointer — the exact same
//!      hand-off GRUB and zold-loader perform, so the kernel is unchanged.
//!
//! Every EFI call goes through the raw BootServices/SystemTable pointers;
//! those are the only `unsafe` operations besides the final mode switch.

#![no_std]
#![no_main]

use core::arch::global_asm;
use core::ffi::c_void;
use core::panic::PanicInfo;

// Freestanding memory primitives (the compiler emits calls to these; there
// is no libc).  Volatile byte accesses keep LLVM from recognising the loops
// and turning them back into recursive memcpy/memset calls.
#[no_mangle]
pub extern "C" fn memcpy(dst: *mut core::ffi::c_void, src: *const core::ffi::c_void, n: usize) -> *mut core::ffi::c_void {
    let dst = dst as *mut u8;
    let src = src as *const u8;
    let mut i = 0;
    while i < n {
        unsafe {
            dst.add(i).write_volatile(src.add(i).read_volatile());
        }
        i += 1;
    }
    dst as *mut core::ffi::c_void
}

#[no_mangle]
pub extern "C" fn memmove(dst: *mut core::ffi::c_void, src: *const core::ffi::c_void, n: usize) -> *mut core::ffi::c_void {
    let dst = dst as *mut u8;
    let src = src as *const u8;
    let mut i = 0;
    while i < n {
        unsafe {
            let b = if (dst as usize) < (src as usize) {
                src.add(i).read_volatile()
            } else {
                src.add(n - 1 - i).read_volatile()
            };
            if (dst as usize) < (src as usize) {
                dst.add(i).write_volatile(b);
            } else {
                dst.add(n - 1 - i).write_volatile(b);
            }
        }
        i += 1;
    }
    dst as *mut core::ffi::c_void
}

#[no_mangle]
pub extern "C" fn memset(dst: *mut core::ffi::c_void, v: i32, n: usize) -> *mut core::ffi::c_void {
    let dst = dst as *mut u8;
    let mut i = 0;
    while i < n {
        unsafe {
            dst.add(i).write_volatile(v as u8);
        }
        i += 1;
    }
    dst as *mut core::ffi::c_void
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {
        unsafe {
            core::arch::asm!("cli; hlt", options(nomem, nostack));
        }
    }
}

// ---------------------------------------------------------------------------
// COM1 serial logging (also mirrors to the EFI console when available)
// ---------------------------------------------------------------------------

const COM1: u16 = 0x3F8;

fn serial_init() {
    unsafe {
        // 9600 8n1, DLAB divisor latch.
        let outb = |port: u16, v: u8| {
            core::arch::asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack, preserves_flags));
        };
        outb(COM1 + 1, 0x00); // disable interrupts
        outb(COM1 + 3, 0x80); // DLAB
        outb(COM1, 12); // divisor lo (9600 baud)
        outb(COM1 + 1, 0x00); // divisor hi
        outb(COM1 + 3, 0x03); // 8n1
        outb(COM1 + 2, 0xC7); // FIFO on, clear
        outb(COM1 + 4, 0x0B); // DTR RTS OUT2
    }
}

fn serial_putc(b: u8) {
    unsafe {
        loop {
            let lsr: u8;
            core::arch::asm!("in al, dx", in("dx") (COM1 + 5), out("al") lsr, options(nomem, nostack, preserves_flags));
            if lsr & 0x20 != 0 {
                break;
            }
        }
        core::arch::asm!("out dx, al", in("dx") COM1, in("al") b, options(nomem, nostack, preserves_flags));
    }
}

fn log(s: &str) {
    // Serial only: ConOut cannot be used after ExitBootServices, and OVMF's
    // console splitter would mirror it straight back into the serial log.
    for b in s.bytes() {
        serial_putc(b);
    }
}

fn log_hex(mut v: u64, width: usize) {
    let mut buf = [b'0'; 16];
    let mut i = 16;
    loop {
        i -= 1;
        buf[i] = b"0123456789abcdef"[(v & 0xF) as usize];
        v >>= 4;
        if v == 0 || i == 0 {
            break;
        }
    }
    // Pad to requested width with leading zeros (values are left-padded from
    // the first non-zero position found above).
    let start = if width > 0 && 16 - i < width { 16 - width } else { i };
    for &b in &buf[start..16] {
        serial_putc(b);
    }
}

fn log_dec(mut v: u64) {
    if v == 0 {
        serial_putc(b'0');
        return;
    }
    let mut buf = [b'0'; 20];
    let mut i = 20;
    while v > 0 {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    for &b in &buf[i..] {
        serial_putc(b);
    }
}

// ---------------------------------------------------------------------------
// UEFI types (x86_64, MS ABI via "efiapi")
// ---------------------------------------------------------------------------

type Status = usize;
type Handle = usize;

const EFI_SUCCESS: Status = 0;
const EFI_BUFFER_TOO_SMALL: Status = 0x8000_0000_0000_0005;

const ALLOC_ANY: u32 = 0;
const ALLOC_MAX_ADDRESS: u32 = 1;
const ALLOC_ADDRESS: u32 = 2;

const MEM_LOADER_CODE: u32 = 1;
const MEM_LOADER_DATA: u32 = 2;

// GUIDs in UEFI memory layout (little-endian fields).
const GUID_SIMPLE_FS: [u8; 16] = [
    0x22, 0x5b, 0x4e, 0x96, 0x59, 0x64, 0xd2, 0x11, 0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b,
];
const GUID_LOADED_IMAGE: [u8; 16] = [
    0xa1, 0x31, 0x1b, 0x5b, 0x62, 0x95, 0xd2, 0x11, 0x8e, 0x3f, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b,
];
const GUID_GRAPHICS_OUTPUT: [u8; 16] = [
    0xde, 0xa9, 0x42, 0x90, 0xdc, 0x23, 0x38, 0x4a, 0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a,
];
const GUID_FILE_INFO: [u8; 16] = [
    0x92, 0x6e, 0x57, 0x09, 0x3f, 0x6d, 0xd2, 0x11, 0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b,
];

type AllocPagesFn = extern "efiapi" fn(u32, u32, usize, *mut u64) -> Status;
type GetMemoryMapFn =
    extern "efiapi" fn(*mut usize, *mut u8, *mut usize, *mut usize, *mut u32) -> Status;
type AllocPoolFn = extern "efiapi" fn(u32, usize, *mut *mut u8) -> Status;
type FreePoolFn = extern "efiapi" fn(*mut u8) -> Status;
type ExitBootServicesFn = extern "efiapi" fn(Handle, usize) -> Status;
type LocateHandleBufferFn =
    extern "efiapi" fn(u32, *const u8, *const c_void, *mut usize, *mut *mut usize) -> Status;
type LocateProtocolFn = extern "efiapi" fn(*const u8, *const c_void, *mut *mut u8) -> Status;
type OpenProtocolFn =
    extern "efiapi" fn(Handle, *const u8, *mut *mut u8, Handle, Handle, u32) -> Status;

#[repr(C)]
struct BootServices {
    _hdr: [u64; 3],
    _raise_tpl: usize,
    _restore_tpl: usize,
    allocate_pages: AllocPagesFn,
    _free_pages: usize,
    get_memory_map: GetMemoryMapFn,
    allocate_pool: AllocPoolFn,
    free_pool: FreePoolFn,
    _create_event: usize,
    _set_timer: usize,
    _wait_for_event: usize,
    _signal_event: usize,
    _close_event: usize,
    _check_event: usize,
    _install_protocol: usize,
    _reinstall_protocol: usize,
    _uninstall_protocol: usize,
    _handle_protocol: usize,
    _reserved: usize,
    _register_notify: usize,
    _locate_handle: usize,
    _locate_device_path: usize,
    _install_config_table: usize,
    _load_image: usize,
    _start_image: usize,
    _exit: usize,
    _unload_image: usize,
    exit_boot_services: ExitBootServicesFn,
    _get_next_monotonic: usize,
    _stall: usize,
    _set_watchdog: usize,
    _connect_controller: usize,
    _disconnect_controller: usize,
    open_protocol: OpenProtocolFn,
    _close_protocol: usize,
    _open_protocol_info: usize,
    _protocols_per_handle: usize,
    locate_handle_buffer: LocateHandleBufferFn,
    locate_protocol: LocateProtocolFn,
}

#[repr(C)]
struct SystemTable {
    _hdr: [u64; 3],
    _firmware_vendor: *const u16,
    _firmware_revision: u32,
    _pad0: u32,
    _console_in_handle: Handle,
    _con_in: *mut u8,
    _console_out_handle: Handle,
    con_out: *mut u8,
    _standard_error_handle: Handle,
    _std_err: *mut u8,
    _runtime_services: *mut u8,
    boot_services: *const BootServices,
    _num_tables: usize,
    _config_table: *const u8,
}

#[repr(C)]
struct LoadedImage {
    _revision: u32,
    _pad0: u32,
    _parent_handle: Handle,
    system_table: *const SystemTable,
    device_handle: Handle,
    _file_path: *const u8,
    _reserved: *const u8,
    _load_options_size: u32,
    _pad1: u32,
    _load_options: *const u8,
    image_base: *const u8,
    image_size: u64,
    _code_type: u32,
    _data_type: u32,
    _unload: usize,
}

type FileOpenFn = extern "efiapi" fn(*mut u8, *mut *mut u8, *const u16, u64, u64) -> Status;
type FileCloseFn = extern "efiapi" fn(*mut u8) -> Status;
type FileReadFn = extern "efiapi" fn(*mut u8, *mut usize, *mut u8) -> Status;
type FileGetInfoFn = extern "efiapi" fn(*mut u8, *const u8, *mut usize, *mut u8) -> Status;
type FileSetPositionFn = extern "efiapi" fn(*mut u8, u64) -> Status;

#[repr(C)]
struct FileProtocol {
    _revision: u64,
    open: FileOpenFn,
    close: FileCloseFn,
    _delete: usize,
    read: FileReadFn,
    _write: usize,
    _get_position: usize,
    set_position: FileSetPositionFn,
    get_info: FileGetInfoFn,
}

type OpenVolumeFn = extern "efiapi" fn(*mut u8, *mut *mut u8) -> Status;

#[repr(C)]
struct SimpleFileSystem {
    _revision: u64,
    open_volume: OpenVolumeFn,
}

type GopQueryModeFn =
    extern "efiapi" fn(*mut u8, u32, *mut *mut GopModeInfo, *mut usize) -> Status;
type GopSetModeFn = extern "efiapi" fn(*mut u8, u32) -> Status;

#[repr(C)]
struct GraphicsOutput {
    query_mode: GopQueryModeFn,
    set_mode: GopSetModeFn,
    _blt: usize,
    mode: *const GopMode,
}

#[repr(C)]
struct GopMode {
    max_mode: u32,
    mode: u32,
    info: *const GopModeInfo,
    _size_of_info: usize,
    frame_buffer_base: u64,
    _frame_buffer_size: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GopBitmask {
    red: u32,
    green: u32,
    blue: u32,
    _reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GopModeInfo {
    _version: u32,
    horizontal: u32,
    vertical: u32,
    pixel_format: u32, // 0 Rgb, 1 Bgr, 2 BitMask, 3 BltOnly
    pixel_info: GopBitmask,
    pixels_per_scanline: u32,
}

#[derive(Clone, Copy)]
struct FbDesc {
    addr: u64,
    pitch: u32,
    width: u32,
    height: u32,
    red_pos: u8,
    red_size: u8,
    green_pos: u8,
    green_size: u8,
    blue_pos: u8,
    blue_size: u8,
}

struct Ctx {
    bs: *const BootServices,
    image_handle: Handle,
}

impl Ctx {
    fn alloc_pages(&self, ty: u32, mem: u32, pages: usize, addr: &mut u64) -> Status {
        let bs = unsafe { &*self.bs };
        (bs.allocate_pages)(ty, mem, pages, addr as *mut u64)
    }
    fn alloc_pool(&self, mem: u32, size: usize) -> Result<*mut u8, &'static str> {
        let bs = unsafe { &*self.bs };
        let mut p: *mut u8 = core::ptr::null_mut();
        let st = (bs.allocate_pool)(mem, size, &mut p);
        if st != EFI_SUCCESS || p.is_null() {
            return Err("AllocatePool failed");
        }
        Ok(p)
    }
    fn free_pool(&self, p: *mut u8) {
        let bs = unsafe { &*self.bs };
        let _ = (bs.free_pool)(p);
    }
    fn open_protocol(&self, handle: Handle, guid: *const u8) -> Option<*mut u8> {
        let bs = unsafe { &*self.bs };
        let mut iface: *mut u8 = core::ptr::null_mut();
        // EFI_OPEN_PROTOCOL_GET_PROTOCOL = 0x02, agent = our image handle.
        let st = (bs.open_protocol)(handle, guid, &mut iface, self.image_handle, 0, 0x02);
        if st == EFI_SUCCESS && !iface.is_null() {
            Some(iface)
        } else {
            None
        }
    }
    fn volume_root(&self, fs: *mut u8) -> Option<*mut u8> {
        let proto = unsafe { &*(fs as *const SimpleFileSystem) };
        let mut root: *mut u8 = core::ptr::null_mut();
        if (proto.open_volume)(fs, &mut root) == EFI_SUCCESS && !root.is_null() {
            Some(root)
        } else {
            None
        }
    }
}

fn wide_path(s: &str, buf: &mut [u16; 128]) -> usize {
    let mut n = 0;
    for ch in s.chars() {
        if n < buf.len() - 1 {
            buf[n] = ch as u16;
            n += 1;
        }
    }
    buf[n] = 0;
    n + 1
}

/// Open the first existing candidate on `root`; returns the file handle
/// (caller closes) and its size.  Logs the chosen path like read_file did.
fn open_named(
    ctx: &Ctx,
    root: *mut u8,
    candidates: &[&str],
) -> Result<Option<(*mut u8, usize)>, &'static str> {
    let proto = unsafe { &*(root as *const FileProtocol) };
    let mut wide = [0u16; 128];
    for cand in candidates {
        let wlen = wide_path(cand, &mut wide);
        let mut file: *mut u8 = core::ptr::null_mut();
        let st = (proto.open)(root, &mut file, wide.as_ptr(), 1 /* READ */, 0);
        if st != EFI_SUCCESS || file.is_null() {
            continue;
        }
        let fproto = unsafe { &*(file as *const FileProtocol) };
        // EFI_FILE_INFO: FileSize @8.
        let info = ctx.alloc_pool(MEM_LOADER_DATA, 512)?;
        let mut info_size: usize = 512;
        let st = (fproto.get_info)(file, GUID_FILE_INFO.as_ptr(), &mut info_size, info);
        if st != EFI_SUCCESS {
            ctx.free_pool(info);
            let _ = (fproto.close)(file);
            continue;
        }
        let size = unsafe { (info.add(8) as *const u64).read_unaligned() } as usize;
        ctx.free_pool(info);
        if size == 0 || wlen == 0 {
            let _ = (fproto.close)(file);
            continue;
        }
        log("[zold-loader-efi] read ");
        log(cand);
        log(" (");
        log_dec(size as u64);
        log(" bytes)\n");
        return Ok(Some((file, size)));
    }
    Ok(None)
}

/// Read a whole file from `root`, trying each candidate path in order.
/// Returns a pool allocation owned by the caller (free with FreePool).
fn read_file(
    ctx: &Ctx,
    root: *mut u8,
    candidates: &[&str],
) -> Result<Option<(*mut u8, usize)>, &'static str> {
    let Some((file, size)) = open_named(ctx, root, candidates)? else {
        return Ok(None);
    };
    let fproto = unsafe { &*(file as *const FileProtocol) };
    let buf = ctx.alloc_pool(MEM_LOADER_DATA, size)?;
    let mut got = 0usize;
    let mut ok = true;
    while got < size {
        let mut chunk = size - got;
        let st = (fproto.read)(file, &mut chunk, unsafe { buf.add(got) });
        if st != EFI_SUCCESS || chunk == 0 {
            ok = false;
            break;
        }
        got += chunk;
    }
    let _ = (fproto.close)(file);
    if ok {
        Ok(Some((buf, size)))
    } else {
        ctx.free_pool(buf);
        Ok(None)
    }
}

fn rd32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}
fn rd64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}
fn rd16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

/// Scratch for the ELF header + program headers (the kernel image itself
/// is streamed segment by segment, never buffered whole: a multi-megabyte
/// pool buffer could be placed by the firmware right where a PT_LOAD
/// segment must go, making AllocatePages(ALLOC_ADDRESS) fail).
static mut PHDR_BUF: [u8; 8192] = [0; 8192];

fn read_exact(fproto: &FileProtocol, file: *mut u8, dest: *mut u8, count: usize) -> bool {
    let mut done = 0usize;
    while done < count {
        let mut chunk = count - done;
        let st = (fproto.read)(file, &mut chunk, unsafe { dest.add(done) });
        if st != EFI_SUCCESS || chunk == 0 {
            return false;
        }
        done += chunk;
    }
    true
}

/// Load the ELF64 `PT_LOAD` segments from the open kernel file at their
/// physical addresses; returns the physical entry point.
fn load_kernel(ctx: &Ctx, file: *mut u8, len: usize) -> Result<u32, &'static str> {
    let fproto = unsafe { &*(file as *const FileProtocol) };
    if len < 64 {
        return Err("kernel file too small for ELF header");
    }
    let mut hdr = [0u8; 64];
    if (fproto.set_position)(file, 0) != EFI_SUCCESS
        || !read_exact(fproto, file, hdr.as_mut_ptr(), 64)
    {
        return Err("cannot read ELF header");
    }
    if &hdr[0..4] != b"\x7fELF" || hdr[4] != 2 || hdr[5] != 1 {
        return Err("kernel is not ELF64 little-endian");
    }
    if rd16(&hdr, 16) != 2 || rd16(&hdr, 18) != 0x3E {
        return Err("kernel is not an x86_64 executable");
    }
    let entry = rd64(&hdr, 24);
    let phoff = rd64(&hdr, 32) as usize;
    let phentsize = rd16(&hdr, 54) as usize;
    let phnum = rd16(&hdr, 56) as usize;
    let phdr_bytes = phentsize.checked_mul(phnum).ok_or("program header size overflow")?;
    if phentsize < 56 || phoff.checked_add(phdr_bytes).is_none() || phoff + phdr_bytes > len {
        return Err("kernel program headers out of range");
    }
    let phbuf = unsafe { &mut *core::ptr::addr_of_mut!(PHDR_BUF) };
    if phdr_bytes > phbuf.len() {
        return Err("too many program headers for loader scratch buffer");
    }
    if (fproto.set_position)(file, phoff as u64) != EFI_SUCCESS
        || !read_exact(fproto, file, phbuf.as_mut_ptr(), phdr_bytes)
    {
        return Err("cannot read program headers");
    }
    let mut entry_phys: Option<u64> = None;
    for i in 0..phnum {
        let off = i * phentsize;
        let p_type = rd32(&phbuf[off..], 0);
        if p_type != 1 {
            continue; // PT_LOAD only
        }
        let p_offset = rd64(&phbuf[off..], 8) as usize;
        let p_vaddr = rd64(&phbuf[off..], 16);
        let p_paddr = rd64(&phbuf[off..], 24);
        let p_filesz = rd64(&phbuf[off..], 32) as usize;
        let p_memsz = rd64(&phbuf[off..], 40) as usize;
        if p_filesz > p_memsz {
            return Err("PT_LOAD filesz > memsz");
        }
        if p_offset.checked_add(p_filesz).is_none() || p_offset + p_filesz > len {
            return Err("PT_LOAD segment outside kernel file");
        }
        if p_paddr < 0x10_0000 || p_paddr + p_memsz as u64 > 0x8000_0000 {
            return Err("PT_LOAD physical range outside supported RAM window");
        }
        let page_start = p_paddr & !0xFFF;
        let page_end = (p_paddr + p_memsz as u64 + 0xFFF) & !0xFFF;
        let pages = ((page_end - page_start) / 4096) as usize;
        let mut addr = page_start;
        if pages > 0 {
            let st = ctx.alloc_pages(ALLOC_ADDRESS, MEM_LOADER_CODE, pages, &mut addr);
            if st != EFI_SUCCESS {
                log("[zold-loader-efi] segment allocation failed at ");
                log_hex(p_paddr, 0);
                log("\n");
                return Err("AllocatePages(ALLOC_ADDRESS) failed for kernel segment");
            }
        }
        // Stream this segment's bytes straight from the file into place.
        if (fproto.set_position)(file, p_offset as u64) != EFI_SUCCESS
            || !read_exact(fproto, file, p_paddr as *mut u8, p_filesz)
        {
            return Err("cannot read PT_LOAD segment data");
        }
        if p_memsz > p_filesz {
            // SAFETY: the pages above were just allocated for exactly this range.
            unsafe {
                core::ptr::write_bytes(
                    (p_paddr as *mut u8).add(p_filesz),
                    0,
                    p_memsz - p_filesz,
                );
            }
        }
        if entry >= p_vaddr && entry < p_vaddr + p_memsz as u64 {
            entry_phys = Some(p_paddr + (entry - p_vaddr));
        }
    }
    match entry_phys {
        Some(e) => Ok(e as u32),
        None => Err("kernel entry point is not inside any PT_LOAD segment"),
    }
}

fn mask_pos_size(mask: u32) -> (u8, u8) {
    if mask == 0 {
        return (0, 0);
    }
    (mask.trailing_zeros() as u8, mask.count_ones() as u8)
}

fn select_framebuffer(ctx: &Ctx) -> Option<FbDesc> {
    let bs = unsafe { &*ctx.bs };
    let mut gop: *mut u8 = core::ptr::null_mut();
    if (bs.locate_protocol)(GUID_GRAPHICS_OUTPUT.as_ptr(), core::ptr::null(), &mut gop) != EFI_SUCCESS
        || gop.is_null()
    {
        log("[zold-loader-efi] no Graphics Output Protocol\n");
        return None;
    }
    let proto = unsafe { &*(gop as *const GraphicsOutput) };
    let mode = unsafe { &*proto.mode };
    let info = unsafe { &*mode.info };
    let usable = |inf: &GopModeInfo| inf.pixel_format <= 2 && inf.horizontal > 0 && inf.vertical > 0;
    let mut chosen_mode = mode.mode;
    let mut chosen_info = *info;
    if !usable(info) {
        // Find any direct-colour mode; prefer something reasonable.
        let mut found: Option<(u32, GopModeInfo)> = None;
        for m in 0..=mode.max_mode {
            let mut minfo: *mut GopModeInfo = core::ptr::null_mut();
            let mut isize: usize = 0;
            if (proto.query_mode)(gop, m, &mut minfo, &mut isize) != EFI_SUCCESS || minfo.is_null() {
                continue;
            }
            let inf = unsafe { &*minfo };
            if usable(inf) {
                let better = match &found {
                    None => true,
                    Some((_, cur)) => {
                        inf.horizontal as u64 * inf.vertical as u64
                            > cur.horizontal as u64 * cur.vertical as u64
                    }
                };
                if better && inf.horizontal <= 3840 {
                    found = Some((m, *inf));
                }
            }
            let _ = (bs.free_pool)(minfo as *mut u8);
        }
        match found {
            Some((m, inf)) => {
                chosen_mode = m;
                chosen_info = inf;
                if (proto.set_mode)(gop, m) != EFI_SUCCESS {
                    log("[zold-loader-efi] GOP SetMode failed, keeping firmware mode\n");
                    chosen_mode = mode.mode;
                    chosen_info = *info;
                }
            }
            None => {
                log("[zold-loader-efi] GOP has no direct-colour mode\n");
                return None;
            }
        }
    }
    let mode = unsafe { &*proto.mode };
    if chosen_mode != mode.mode {
        // SetMode failed or mode struct describes firmware mode; re-read below.
    }
    let fb_base = if chosen_mode == mode.mode {
        mode.frame_buffer_base
    } else {
        mode.frame_buffer_base
    };
    let (r, g, b) = match chosen_info.pixel_format {
        0 => ((0u8, 8u8), (8u8, 8u8), (16u8, 8u8)), // RGB
        1 => ((16u8, 8u8), (8u8, 8u8), (0u8, 8u8)), // BGR
        _ => {
            let m = chosen_info.pixel_info;
            (
                mask_pos_size(m.red),
                mask_pos_size(m.green),
                mask_pos_size(m.blue),
            )
        }
    };
    let fb = FbDesc {
        addr: fb_base,
        pitch: chosen_info.pixels_per_scanline.saturating_mul(4),
        width: chosen_info.horizontal,
        height: chosen_info.vertical,
        red_pos: r.0,
        red_size: r.1,
        green_pos: g.0,
        green_size: g.1,
        blue_pos: b.0,
        blue_size: b.1,
    };
    log("[zold-loader-efi] GOP framebuffer ");
    log_dec(fb.width as u64);
    log("x");
    log_dec(fb.height as u64);
    log(" at ");
    log_hex(fb.addr, 0);
    log("\n");
    Some(fb)
}

// --- Multiboot2 info block -------------------------------------------------

const MB2_CMDLINE: u32 = 1;
const MB2_BOOT_LOADER: u32 = 2;
const MB2_MODULE: u32 = 3;
const MB2_BASIC_MEMINFO: u32 = 4;
const MB2_MMAP: u32 = 6;
const MB2_FRAMEBUFFER: u32 = 8;

#[derive(Clone, Copy)]
struct Region {
    start: u64,
    len: u64,
    kind: u32,
}

const MAX_MERGED: usize = 256;
static mut MERGED: [Region; MAX_MERGED] = [Region { start: 0, len: 0, kind: 0 }; MAX_MERGED];

fn efi_kind_to_mb2(ty: u32) -> u32 {
    match ty {
        7 => 1,  // ConventionalMemory -> available
        9 => 3,  // ACPI reclaim
        10 => 4, // ACPI NVS
        _ => 2,  // everything else reserved (incl. loader/boot/runtime/MMIO)
    }
}

fn collect_regions(map: *const u8, map_size: usize, desc_size: usize) -> (usize, u64) {
    let merged = unsafe { &mut *core::ptr::addr_of_mut!(MERGED) };
    let mut count = 0usize;
    let mut available_total: u64 = 0;
    if desc_size < 40 {
        return (0, 0);
    }
    let mut off = 0usize;
    while off + 40 <= map_size && off + desc_size <= map_size + desc_size {
        if off >= map_size {
            break;
        }
        let base = unsafe { map.add(off) };
        let ty = unsafe { (base as *const u32).read_unaligned() };
        let phys = unsafe { (base.add(8) as *const u64).read_unaligned() };
        let pages = unsafe { (base.add(24) as *const u64).read_unaligned() };
        let len = pages.saturating_mul(4096);
        let kind = efi_kind_to_mb2(ty);
        if kind == 1 {
            available_total = available_total.saturating_add(len);
        }
        if len > 0 {
            if count > 0 {
                let prev = &mut merged[count - 1];
                if prev.kind == kind && prev.start + prev.len == phys {
                    prev.len += len;
                    off += desc_size;
                    continue;
                }
            }
            if count < MAX_MERGED {
                merged[count] = Region { start: phys, len, kind };
                count += 1;
            }
        }
        off += desc_size;
    }
    (count, available_total)
}

fn put32(buf: *mut u8, off: usize, v: u32) {
    unsafe { (buf.add(off) as *mut u32).write_unaligned(v) };
}
fn put64(buf: *mut u8, off: usize, v: u64) {
    unsafe { (buf.add(off) as *mut u64).write_unaligned(v) };
}
fn put_bytes(buf: *mut u8, off: usize, data: &[u8]) {
    unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), buf.add(off), data.len()) };
}
fn align8(v: usize) -> usize {
    (v + 7) & !7
}

/// Build the Multiboot2 info block into `info` (pre-allocated pages).
/// Returns total size.  The kernel accepts at most 60 memory regions.
fn build_mb2(
    info: *mut u8,
    map: *const u8,
    map_size: usize,
    desc_size: usize,
    fb: Option<FbDesc>,
    module: Option<(u32, u32)>,
) -> usize {
    let (mut count, available_total) = collect_regions(map, map_size, desc_size);
    if count > 60 {
        count = 60;
    }
    let merged = unsafe { &*core::ptr::addr_of!(MERGED) };
    let mut off = 8usize;

    // cmdline
    let cmd = b"zold-loader-efi\0";
    put32(info, off, MB2_CMDLINE);
    put32(info, off + 4, (8 + cmd.len()) as u32);
    put_bytes(info, off + 8, cmd);
    off += align8(8 + cmd.len());

    // bootloader name
    let name = b"zold-loader-efi 0.1.0\0";
    put32(info, off, MB2_BOOT_LOADER);
    put32(info, off + 4, (8 + name.len()) as u32);
    put_bytes(info, off + 8, name);
    off += align8(8 + name.len());

    // initramfs module
    if let Some((start, end)) = module {
        let mcmd = b"initramfs=zoldos\0";
        let size = 8 + 8 + mcmd.len();
        put32(info, off, MB2_MODULE);
        put32(info, off + 4, size as u32);
        put32(info, off + 8, start);
        put32(info, off + 12, end);
        put_bytes(info, off + 16, mcmd);
        off += align8(size);
    }

    // basic meminfo
    let upper_kib = (available_total / 1024).saturating_sub(1024).min(u32::MAX as u64) as u32;
    put32(info, off, MB2_BASIC_MEMINFO);
    put32(info, off + 4, 16);
    put32(info, off + 8, 639);
    put32(info, off + 12, upper_kib);
    off += 16;

    // framebuffer
    if let Some(f) = fb {
        put32(info, off, MB2_FRAMEBUFFER);
        put32(info, off + 4, 40);
        put64(info, off + 8, f.addr);
        put32(info, off + 16, f.pitch);
        put32(info, off + 20, f.width);
        put32(info, off + 24, f.height);
        unsafe {
            *info.add(off + 28) = 32; // bpp
            *info.add(off + 29) = 1; // type: direct colour
            *info.add(off + 30) = 0;
            *info.add(off + 31) = 0;
            *info.add(off + 32) = f.red_pos;
            *info.add(off + 33) = f.red_size;
            *info.add(off + 34) = f.green_pos;
            *info.add(off + 35) = f.green_size;
            *info.add(off + 36) = f.blue_pos;
            *info.add(off + 37) = f.blue_size;
            *info.add(off + 38) = 0; // reserved mask size
            *info.add(off + 39) = 0; // reserved field position
        }
        off += 40;
    }

    // memory map
    let mmap_size = 8 + 8 + count * 24;
    put32(info, off, MB2_MMAP);
    put32(info, off + 4, mmap_size as u32);
    put32(info, off + 8, 24); // entry size
    put32(info, off + 12, 0); // version
    for i in 0..count {
        let e = off + 16 + i * 24;
        put64(info, e, merged[i].start);
        put64(info, e + 8, merged[i].len);
        put32(info, e + 16, merged[i].kind);
        put32(info, e + 20, 0);
    }
    off += align8(mmap_size);

    // end tag
    put32(info, off, 0);
    put32(info, off + 4, 8);
    off += 8;

    put32(info, 0, off as u32);
    put32(info, 4, 0);
    off
}

// --- 32-bit transition trampoline -------------------------------------------

#[repr(C, packed)]
struct Gdtr {
    limit: u16,
    base: u64,
}

#[repr(C)]
struct Gdt {
    entries: [u64; 3],
    ptr: Gdtr,
}

static mut GDT: Gdt = Gdt {
    entries: [0, 0x00CF_9A00_0000_FFFF, 0x00CF_9200_0000_FFFF],
    ptr: Gdtr { limit: 23, base: 0 },
};

#[repr(C, align(16))]
struct BootStack([u8; 64 * 1024]);
static mut BOOT_STACK: BootStack = BootStack([0; 64 * 1024]);

extern "C" {
    fn zold_efi_enter32(entry: u32, info: u32, gdt: *const Gdtr, stack_top: *const u8) -> !;
}

global_asm!(
    r#"
    .global zold_efi_enter32
zold_efi_enter32:
    cli
    lgdt [rdx]
    push 0x08
    lea rax, [rip + 1f]
    push rax
    retfq
    .code32
1:
    mov ebx, esi
    mov eax, 0x36d76289
    mov esp, ecx
    mov dx, 0x10
    mov ds, dx
    mov es, dx
    mov ss, dx
    xor dx, dx
    mov fs, dx
    mov gs, dx
    xor ebp, ebp
    jmp edi
"#
);

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

const KERNEL_CANDIDATES: &[&str] = &[
    "\\zold-kernel",
    "\\ZOLDKERN.ELF",
    "\\EFI\\BOOT\\zold-kernel",
    "\\boot\\zold-kernel",
    "\\EFI\\BOOT\\ZOLDKERN.ELF",
];
const INITRD_CANDIDATES: &[&str] = &["\\initramfs.tar", "\\INITRD.TAR", "\\boot\\initramfs.tar", "\\EFI\\BOOT\\initramfs.tar"];

fn run(image_handle: Handle, system_table: *const SystemTable) -> Result<(), &'static str> {
    let st = unsafe { &*system_table };
    let bs = st.boot_services;
    let ctx = Ctx { bs, image_handle };

    // LoadedImage -> device handle -> SimpleFileSystem on the boot volume.
    let loaded = ctx
        .open_protocol(image_handle, GUID_LOADED_IMAGE.as_ptr())
        .ok_or("LoadedImage protocol not found")?;
    let loaded = unsafe { &*(loaded as *const LoadedImage) };
    log("[zold-loader-efi] image base ");
    log_hex(loaded.image_base as u64, 0);
    log("\n");
    if loaded.image_base as u64 != 0x40_0000 {
        log("[zold-loader-efi] WARNING image relocated from preferred base 0x400000\n");
    }

    let mut root: Option<*mut u8> = None;
    if loaded.device_handle != 0 {
        if let Some(fs) = ctx.open_protocol(loaded.device_handle, GUID_SIMPLE_FS.as_ptr()) {
            root = ctx.volume_root(fs);
        }
    }
    if root.is_none() {
        // Scan every SimpleFileSystem handle for one holding the kernel.
        let bsref = unsafe { &*bs };
        let mut count: usize = 0;
        let mut handles: *mut usize = core::ptr::null_mut();
        // SearchType ByProtocol = 2.
        if (bsref.locate_handle_buffer)(2, GUID_SIMPLE_FS.as_ptr(), core::ptr::null(), &mut count, &mut handles) == EFI_SUCCESS {
            for i in 0..count {
                let h = unsafe { *handles.add(i) };
                if let Some(fs) = ctx.open_protocol(h, GUID_SIMPLE_FS.as_ptr()) {
                    if let Some(r) = ctx.volume_root(fs) {
                        root = Some(r);
                        break;
                    }
                }
            }
        }
    }
    let root = root.ok_or("no FAT boot volume found (SimpleFileSystem)")?;

    let (kernel_file, kernel_len) = open_named(&ctx, root, KERNEL_CANDIDATES)?
        .ok_or("zold-kernel not found on boot volume")?;
    let (overlap, kernel_end) = segments_overlap_image(
        kernel_file,
        kernel_len,
        loaded.image_base as u64,
        loaded.image_size,
    );
    if overlap {
        return Err("kernel PT_LOAD segments overlap the loader image;                     relink the loader above the kernel segments");
    }
    let _ = kernel_end;
    finish_boot(ctx.bs, ctx.image_handle, root, kernel_file, kernel_len)?;
    Ok(())
}

fn finish_boot(
    bs: *const BootServices,
    image_handle: Handle,
    root: *mut u8,
    kernel_file: *mut u8,
    kernel_len: usize,
) -> Result<u32, &'static str> {
    let ctx = Ctx { bs, image_handle };
    let loaded = load_kernel(&ctx, kernel_file, kernel_len);
    {
        let fproto = unsafe { &*(kernel_file as *const FileProtocol) };
        let _ = (fproto.close)(kernel_file);
    }
    let entry_phys = loaded?;
    log("[zold-loader-efi] kernel loaded, entry ");
    log_hex(entry_phys as u64, 0);
    log("\n");

    // Initramfs module (the kernel currently embeds its archive too, but the
    // module hand-off keeps the loader honest and future-proof).
    let mut module: Option<(u32, u32)> = None;
    if let Some((tar, tar_len)) = read_file(&ctx, root, INITRD_CANDIDATES)? {
        let pages = (tar_len + 4095) / 4096;
        let mut addr: u64 = 0x7FFF_FFFF;
        if ctx.alloc_pages(ALLOC_MAX_ADDRESS, MEM_LOADER_DATA, pages, &mut addr) == EFI_SUCCESS {
            unsafe { core::ptr::copy_nonoverlapping(tar, addr as *mut u8, tar_len) };
            module = Some((addr as u32, (addr + tar_len as u64) as u32));
            log("[zold-loader-efi] initramfs module at ");
            log_hex(addr, 0);
            log("\n");
        } else {
            log("[zold-loader-efi] WARNING initramfs module allocation failed; continuing without module\n");
        }
        ctx.free_pool(tar);
    }

    let fb = select_framebuffer(&ctx);

    // Pre-allocate the info block and the memory-map buffer so that nothing
    // allocates between the final GetMemoryMap and ExitBootServices.
    let info_pages = 64usize; // 256 KiB
    let mut info_addr: u64 = 0x7FFF_FFFF;
    if ctx.alloc_pages(ALLOC_MAX_ADDRESS, MEM_LOADER_DATA, info_pages, &mut info_addr) != EFI_SUCCESS {
        return Err("Multiboot2 info allocation failed");
    }
    let info_ptr = info_addr as *mut u8;
    let mut map_buf: *mut u8 = ctx.alloc_pool(MEM_LOADER_DATA, 256 * 1024)?;

    let bsref = unsafe { &*bs };
    let info_size_total = loop {
        let mut map_size: usize = 256 * 1024;
        let mut map_key: usize = 0;
        let mut desc_size: usize = 0;
        let mut desc_version: u32 = 0;
        let gst = (bsref.get_memory_map)(&mut map_size, map_buf, &mut map_key, &mut desc_size, &mut desc_version);
        if gst == EFI_BUFFER_TOO_SMALL {
            ctx.free_pool(map_buf);
            map_buf = ctx.alloc_pool(MEM_LOADER_DATA, map_size + 64 * 1024)?;
            continue;
        }
        if gst != EFI_SUCCESS {
            return Err("GetMemoryMap failed");
        }
        let est = (bsref.exit_boot_services)(image_handle, map_key);
        if est == EFI_SUCCESS {
            // Boot services are gone; turn the final memory map into the
            // Multiboot2 block.  build_mb2 only writes pre-allocated memory.
            break build_mb2(info_ptr, map_buf, map_size, desc_size, fb, module);
        }
        // Map changed under us (firmware may allocate on some calls); retry
        // with a fresh map.  Boot services are still active on failure.
        log("[zold-loader-efi] ExitBootServices retry (status ");
        log_hex(est as u64, 0);
        log(")\n");
    };

    // --- Boot services are gone from here on.  Serial port I/O still works.
    log("[zold-loader-efi] exiting firmware, jumping to kernel entry ");
    log_hex(entry_phys as u64, 0);
    log(" info ");
    log_hex(info_addr, 0);
    log(" size ");
    log_dec(info_size_total as u64);
    log("\n");

    // Build the 32-bit GDT pointer (4 GiB flat code+data segments).
    let gdt = unsafe { &mut *core::ptr::addr_of_mut!(GDT) };
    gdt.ptr.limit = (core::mem::size_of::<[u64; 3]>() - 1) as u16;
    gdt.ptr.base = gdt.entries.as_ptr() as u64;
    let stack = unsafe { &mut *core::ptr::addr_of_mut!(BOOT_STACK) };
    let stack_top = unsafe { stack.0.as_mut_ptr().add(stack.0.len()) };

    unsafe { zold_efi_enter32(entry_phys, info_addr as u32, &gdt.ptr, stack_top) }
}

/// Does any kernel PT_LOAD page range overlap
/// [img_base, img_base+img_size)?  Returns (overlap, highest kernel page
/// end).  Parse failures yield (false, 0): load_kernel reports the real
/// error later.
fn segments_overlap_image(
    file: *mut u8,
    len: usize,
    img_base: u64,
    img_size: u64,
) -> (bool, u64) {
    let fproto = unsafe { &*(file as *const FileProtocol) };
    if len < 64 {
        return (false, 0);
    }
    let mut hdr = [0u8; 64];
    if (fproto.set_position)(file, 0) != EFI_SUCCESS
        || !read_exact(fproto, file, hdr.as_mut_ptr(), 64)
    {
        return (false, 0);
    }
    if &hdr[0..4] != b"\x7fELF" || hdr[4] != 2 || hdr[5] != 1
        || rd16(&hdr, 16) != 2 || rd16(&hdr, 18) != 0x3E
    {
        return (false, 0);
    }
    let phoff = rd64(&hdr, 32) as usize;
    let phentsize = rd16(&hdr, 54) as usize;
    let phnum = rd16(&hdr, 56) as usize;
    let phdr_bytes = match phentsize.checked_mul(phnum) {
        Some(n) => n,
        None => return (false, 0),
    };
    let phbuf = unsafe { &mut *core::ptr::addr_of_mut!(PHDR_BUF) };
    if phentsize < 56 || phdr_bytes > phbuf.len() || phoff + phdr_bytes > len {
        return (false, 0);
    }
    if (fproto.set_position)(file, phoff as u64) != EFI_SUCCESS
        || !read_exact(fproto, file, phbuf.as_mut_ptr(), phdr_bytes)
    {
        return (false, 0);
    }
    let img_end = img_base + img_size;
    let mut overlap = false;
    let mut kernel_end: u64 = 0;
    for i in 0..phnum {
        let off = i * phentsize;
        if rd32(&phbuf[off..], 0) != 1 {
            continue;
        }
        let p_paddr = rd64(&phbuf[off..], 24);
        let p_memsz = rd64(&phbuf[off..], 40);
        let page_start = p_paddr & !0xFFF;
        let page_end = (p_paddr + p_memsz + 0xFFF) & !0xFFF;
        if page_end > kernel_end {
            kernel_end = page_end;
        }
        if page_start < img_end && img_base < page_end {
            overlap = true;
        }
    }
    (overlap, kernel_end)
}

#[no_mangle]
pub extern "efiapi" fn efi_main(image_handle: Handle, system_table: *const SystemTable) -> Status {
    serial_init();
    if system_table.is_null() {
        return 0x8000_0000_0000_0001;
    }
    log("\n[zold-loader-efi] starting (UEFI)\n");
    match run(image_handle, system_table) {
        Ok(()) => 0,
        Err(msg) => {
            log("[zold-loader-efi] fatal: ");
            log(msg);
            log("\n");
            0x8000_0000_0000_0001 // EFI_LOAD_ERROR
        }
    }
}
