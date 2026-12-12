//! Minimal freestanding runtime for native ZoldOS programs.
//!
//! No allocator and no libc: every operation is a direct Linux x86_64
//! `syscall` (the compatibility ABI) against the Zold kernel, using fixed
//! buffers.  Each program supplies `_start_rust`; the assembly shim below
//! aligns RSP to the System V convention and calls it.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::ffi::c_void;
use core::panic::PanicInfo;

pub const SYS_READ: u64 = 0;
pub const SYS_WRITE: u64 = 1;
pub const SYS_CLOSE: u64 = 3;
pub const SYS_STAT: u64 = 4;
pub const SYS_FSTAT: u64 = 5;
pub const SYS_POLL: u64 = 7;
pub const SYS_MMAP: u64 = 9;
pub const SYS_MUNMAP: u64 = 11;
pub const SYS_BRK: u64 = 12;
pub const SYS_DUP: u64 = 32;
pub const SYS_DUP2: u64 = 33;
pub const SYS_FORK: u64 = 57;
pub const SYS_EXECVE: u64 = 59;
pub const SYS_WAIT4: u64 = 61;
pub const SYS_GETPID: u64 = 39;
pub const SYS_EXIT: u64 = 60;
pub const SYS_UNAME: u64 = 63;
pub const SYS_GETCWD: u64 = 79;
pub const SYS_CHDIR: u64 = 80;
pub const SYS_CHROOT: u64 = 161;
pub const SYS_EXIT_GROUP: u64 = 231;
pub const SYS_ARCH_PRCTL: u64 = 158;
pub const SYS_CLOCK_GETTIME: u64 = 228;
pub const SYS_PIPE2: u64 = 293;
pub const SYS_OPENAT: u64 = 257;
pub const SYS_MKDIRAT: u64 = 258;
pub const SYS_UNLINKAT: u64 = 263;
pub const SYS_GETDENTS64: u64 = 217;

pub const AT_FDCWD: u64 = (-100i64) as u64;
pub const AT_REMOVEDIR: u64 = 0x200;
pub const O_RDONLY: u64 = 0;
pub const O_WRONLY: u64 = 1;
pub const O_CREAT: u64 = 0o100;
pub const O_TRUNC: u64 = 0o1000;
pub const O_APPEND: u64 = 0o2000;
pub const O_CLOEXEC: u64 = 0o2000000;
pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const MAP_PRIVATE: u64 = 0x02;
pub const MAP_ANONYMOUS: u64 = 0x20;
pub const ARCH_SET_FS: u64 = 0x1002;
pub const ARCH_GET_FS: u64 = 0x1003;
pub const CLOCK_MONOTONIC: u64 = 1;

#[inline]
pub unsafe fn syscall(
    number: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
    a6: u64,
) -> i64 {
    let result: i64;
    // SAFETY: the register convention is the Linux x86_64 ABI; the kernel
    // validates every user pointer before touching it.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") number as i64 => result,
            in("rdi") a1,
            in("rsi") a2,
            in("rdx") a3,
            in("r10") a4,
            in("r8") a5,
            in("r9") a6,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    result
}

pub fn write_all(fd: i32, bytes: &[u8]) {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let chunk = &bytes[offset..];
        // SAFETY: `chunk` is a valid user range for the duration of the call.
        let written = unsafe {
            syscall(
                SYS_WRITE,
                fd as u64,
                chunk.as_ptr() as u64,
                chunk.len() as u64,
                0,
                0,
                0,
            )
        };
        if written <= 0 {
            break;
        }
        offset += written as usize;
    }
}

pub fn print(text: &str) {
    write_all(1, text.as_bytes());
}

pub fn eprint(text: &str) {
    write_all(2, text.as_bytes());
}

pub fn print_byte(byte: u8) {
    write_all(1, &[byte]);
}

pub fn exit(code: i32) -> ! {
    // SAFETY: exit never returns to user code.
    unsafe { syscall(SYS_EXIT, code as u64, 0, 0, 0, 0, 0) };
    loop {
        core::hint::spin_loop();
    }
}

pub fn getpid() -> i64 {
    // SAFETY: no pointers are involved.
    unsafe { syscall(SYS_GETPID, 0, 0, 0, 0, 0, 0) }
}

pub fn fork() -> i64 {
    // SAFETY: no pointers are involved; the kernel resumes the child at the
    // instruction after this syscall with rax = 0.
    unsafe { syscall(SYS_FORK, 0, 0, 0, 0, 0, 0) }
}

/// Wait for any child.  Returns the child pid, or a negative errno.
/// On success `status_word` receives the raw wait status (exit code << 8).
pub fn wait_any(status_word: &mut i32) -> i64 {
    let mut local: i32 = 0;
    let result = unsafe {
        syscall(
            SYS_WAIT4,
            (-1i64) as u64,
            &mut local as *mut i32 as u64,
            0,
            0,
            0,
            0,
        )
    };
    *status_word = local;
    result
}

pub fn exit_code_of(status_word: i32) -> i32 {
    (status_word >> 8) & 0xFF
}

pub fn pipe2() -> Result<(i64, i64), i64> {
    let mut fds = [0i32; 2];
    let result = unsafe {
        syscall(
            SYS_PIPE2,
            fds.as_mut_ptr() as u64,
            O_CLOEXEC,
            0,
            0,
            0,
            0,
        )
    };
    if result < 0 {
        Err(result)
    } else {
        Ok((fds[0] as i64, fds[1] as i64))
    }
}

pub fn dup2(oldfd: i64, newfd: i64) -> i64 {
    unsafe { syscall(SYS_DUP2, oldfd as u64, newfd as u64, 0, 0, 0, 0) }
}

pub fn dup(oldfd: i64) -> i64 {
    unsafe { syscall(SYS_DUP, oldfd as u64, 0, 0, 0, 0, 0) }
}

pub fn chroot(path: &[u8]) -> i64 {
    // `path` must be NUL-terminated.
    unsafe { syscall(SYS_CHROOT, path.as_ptr() as u64, 0, 0, 0, 0, 0) }
}

pub fn close(fd: i64) -> i64 {
    unsafe { syscall(SYS_CLOSE, fd as u64, 0, 0, 0, 0, 0) }
}

pub fn read_fd(fd: i64, buffer: &mut [u8]) -> i64 {
    unsafe {
        syscall(
            SYS_READ,
            fd as u64,
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
            0,
            0,
            0,
        )
    }
}

pub fn open_read(path: &[u8]) -> i64 {
    // `path` must be NUL-terminated.
    unsafe {
        syscall(
            SYS_OPENAT,
            AT_FDCWD,
            path.as_ptr() as u64,
            O_RDONLY,
            0,
            0,
            0,
        )
    }
}

pub fn open_write(path: &[u8], append: bool) -> i64 {
    // `path` must be NUL-terminated.  The kernel routes writes to the writable
    // UFS2 root once it has been mounted at boot.
    let flags = O_WRONLY | O_CREAT | if append { O_APPEND } else { O_TRUNC };
    unsafe {
        syscall(
            SYS_OPENAT,
            AT_FDCWD,
            path.as_ptr() as u64,
            flags,
            0,
            0,
            0,
        )
    }
}

/// Create `path` if needed without truncating it.  Returns a writable fd.
pub fn open_create(path: &[u8]) -> i64 {
    // `path` must be NUL-terminated.
    unsafe {
        syscall(
            SYS_OPENAT,
            AT_FDCWD,
            path.as_ptr() as u64,
            O_WRONLY | O_CREAT,
            0,
            0,
            0,
        )
    }
}

pub fn mkdir(path: &[u8], mode: u32) -> i64 {
    // `path` must be NUL-terminated.
    unsafe {
        syscall(
            SYS_MKDIRAT,
            AT_FDCWD,
            path.as_ptr() as u64,
            mode as u64,
            0,
            0,
            0,
        )
    }
}

pub fn unlink(path: &[u8]) -> i64 {
    // `path` must be NUL-terminated.
    unsafe {
        syscall(
            SYS_UNLINKAT,
            AT_FDCWD,
            path.as_ptr() as u64,
            0,
            0,
            0,
            0,
        )
    }
}

pub fn rmdir(path: &[u8]) -> i64 {
    // `path` must be NUL-terminated.
    unsafe {
        syscall(
            SYS_UNLINKAT,
            AT_FDCWD,
            path.as_ptr() as u64,
            AT_REMOVEDIR,
            0,
            0,
            0,
        )
    }
}

/// Return the `st_mode` of `path`, or a negative errno.
pub fn stat_mode(path: &[u8]) -> i64 {
    // `path` must be NUL-terminated.  x86_64 `struct stat` is 144 bytes with
    // `st_mode` (u32) at offset 24.
    let mut buffer = [0u8; 144];
    let result = unsafe {
        syscall(
            SYS_STAT,
            path.as_ptr() as u64,
            buffer.as_mut_ptr() as u64,
            0,
            0,
            0,
            0,
        )
    };
    if result < 0 {
        return result;
    }
    u32::from_le_bytes([buffer[24], buffer[25], buffer[26], buffer[27]]) as i64
}

pub fn file_size(path: &[u8]) -> i64 {
    // `path` must be NUL-terminated.  x86_64 `struct stat` is 144 bytes with
    // `st_size` (i64) at offset 48.
    let mut buffer = [0u8; 144];
    let result = unsafe {
        syscall(
            SYS_STAT,
            path.as_ptr() as u64,
            buffer.as_mut_ptr() as u64,
            0,
            0,
            0,
            0,
        )
    };
    if result < 0 {
        return result;
    }
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&buffer[48..56]);
    i64::from_le_bytes(bytes)
}

pub fn chdir(path: &[u8]) -> i64 {
    unsafe { syscall(SYS_CHDIR, path.as_ptr() as u64, 0, 0, 0, 0, 0) }
}

pub fn getcwd(buffer: &mut [u8]) -> Result<usize, i64> {
    let result = unsafe {
        syscall(
            SYS_GETCWD,
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
            0,
            0,
            0,
            0,
        )
    };
    if result < 0 {
        Err(result)
    } else {
        let mut len = 0usize;
        while len < buffer.len() && buffer[len] != 0 {
            len += 1;
        }
        Ok(len)
    }
}

/// Read one line (without the newline) from `fd` into `buffer`.
/// Returns the number of bytes stored, or 0 at EOF with nothing read.
pub fn read_line(fd: i64, buffer: &mut [u8]) -> usize {
    let mut one = [0u8; 1];
    let mut count = 0usize;
    loop {
        let read = read_fd(fd, &mut one);
        if read <= 0 {
            break;
        }
        let byte = one[0];
        if byte == b'\n' || byte == b'\r' {
            break;
        }
        if count < buffer.len() {
            buffer[count] = byte;
            count += 1;
        }
    }
    count
}

fn copy_cstr(dst: &mut [u8], text: &str) -> usize {
    let count = text.len().min(dst.len().saturating_sub(1));
    dst[..count].copy_from_slice(&text.as_bytes()[..count]);
    dst[count] = 0;
    count
}

/// Execute `path` with `argv`/`envp`.  Never returns on success; returns a
/// negative errno on failure.  Strings are copied to fixed scratch buffers.
pub fn execve(path: &str, argv: &[&str], envp: &[&str]) -> i64 {
    const MAX_ARGS: usize = 16;
    const MAX_ENV: usize = 16;
    let mut path_buf = [0u8; 256];
    copy_cstr(&mut path_buf, path);

    let argc = argv.len().min(MAX_ARGS);
    let mut arg_bufs = [[0u8; 128]; MAX_ARGS];
    let mut arg_ptrs = [0u64; MAX_ARGS + 1];
    for (index, arg) in argv.iter().take(argc).enumerate() {
        copy_cstr(&mut arg_bufs[index], arg);
        arg_ptrs[index] = arg_bufs[index].as_ptr() as u64;
    }

    let envc = envp.len().min(MAX_ENV);
    let mut env_bufs = [[0u8; 128]; MAX_ENV];
    let mut env_ptrs = [0u64; MAX_ENV + 1];
    for (index, entry) in envp.iter().take(envc).enumerate() {
        copy_cstr(&mut env_bufs[index], entry);
        env_ptrs[index] = env_bufs[index].as_ptr() as u64;
    }

    // SAFETY: all buffers outlive the call and are NUL-terminated.
    unsafe {
        syscall(
            SYS_EXECVE,
            path_buf.as_ptr() as u64,
            arg_ptrs.as_ptr() as u64,
            env_ptrs.as_ptr() as u64,
            0,
            0,
            0,
        )
    }
}

// Linux enters _start with RSP pointing at argc and 16-byte aligned.  A Rust
// function instead expects the System V call convention (RSP % 16 == 8, as if
// a return address had been pushed), so pass argc/argv/envp explicitly, align
// the stack and call through to `_start_rust(argc, argv, envp)`.  Two-argument
// programs simply ignore the extra register.
core::arch::global_asm!(
    ".global _start",
    ".type _start, @function",
    "_start:",
    "    mov rdi, [rsp]",
    "    lea rsi, [rsp + 8]",
    "    mov rax, rdi",
    "    lea rdx, [rsp + 16]",
    "    lea rdx, [rdx + rax*8]",
    "    and rsp, -16",
    "    call _start_rust",
    "    ud2",
    ".size _start, . - _start",
);

/// Fetch argv[index] as a string slice from the initial stack.
pub fn get_arg(argv: *const *const u8, index: usize) -> Option<&'static str> {
    // SAFETY: the kernel built argc/argv on the initial stack; entries are
    // NUL-terminated strings valid for the process lifetime.
    unsafe {
        let ptr = *argv.add(index);
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        Some(core::str::from_utf8(core::slice::from_raw_parts(ptr, len)).ok()?)
    }
}

pub fn arg_count(argc: u64) -> usize {
    argc as usize
}

/// Fetch envp[index] ("KEY=value") as a string slice from the initial stack.
pub fn get_env(envp: *const *const u8, index: usize) -> Option<&'static str> {
    get_arg(envp, index)
}

#[panic_handler]
fn panic(_info: &PanicInfo<'_>) -> ! {
    write_all(2, b"[panic]\n");
    exit(101)
}

// The compiler may lower slice operations to these primitives.  A freestanding
// user program has to provide them itself.
#[no_mangle]
pub unsafe extern "C" fn memcpy(dest: *mut c_void, src: *const c_void, count: usize) -> *mut c_void {
    let dest = dest as *mut u8;
    let src = src as *const u8;
    let mut index = 0usize;
    while index < count {
        // SAFETY: the caller guarantees both ranges are valid for `count`
        // bytes and do not overlap.
        unsafe { core::ptr::write_volatile(dest.add(index), core::ptr::read_volatile(src.add(index))) };
        index += 1;
    }
    dest as *mut c_void
}

#[no_mangle]
pub unsafe extern "C" fn memmove(dest: *mut c_void, src: *const c_void, count: usize) -> *mut c_void {
    let dest_address = dest as usize;
    let src_address = src as usize;
    if dest_address <= src_address || dest_address >= src_address.saturating_add(count) {
        // SAFETY: the ranges do not overlap in the forward direction.
        return unsafe { memcpy(dest, src, count) };
    }
    let dest = dest as *mut u8;
    let src = src as *const u8;
    let mut index = count;
    while index > 0 {
        index -= 1;
        // SAFETY: backwards copy is valid because dest > src.
        unsafe { core::ptr::write_volatile(dest.add(index), core::ptr::read_volatile(src.add(index))) };
    }
    dest as *mut c_void
}

#[no_mangle]
pub unsafe extern "C" fn memset(dest: *mut c_void, value: i32, count: usize) -> *mut c_void {
    let dest = dest as *mut u8;
    let mut index = 0usize;
    while index < count {
        // SAFETY: the caller guarantees `dest` is valid for `count` bytes.
        unsafe { core::ptr::write_volatile(dest.add(index), value as u8) };
        index += 1;
    }
    dest as *mut c_void
}

#[no_mangle]
pub unsafe extern "C" fn strlen(text: *const i8) -> usize {
    let text = text as *const u8;
    let mut len = 0usize;
    loop {
        // SAFETY: the caller guarantees a NUL-terminated string.
        if unsafe { core::ptr::read_volatile(text.add(len)) } == 0 {
            break;
        }
        len += 1;
    }
    len
}

#[no_mangle]
pub unsafe extern "C" fn bcmp(a: *const c_void, b: *const c_void, count: usize) -> i32 {
    // SAFETY: same contract as memcmp; core lowers slice equality to bcmp.
    unsafe { memcmp(a, b, count) }
}

#[no_mangle]
pub unsafe extern "C" fn bcopy(src: *const c_void, dest: *mut c_void, count: usize) {
    // SAFETY: the caller guarantees both ranges are valid for `count` bytes.
    unsafe { memmove(dest, src, count) };
}

#[no_mangle]
pub unsafe extern "C" fn bzero(dest: *mut c_void, count: usize) {
    // SAFETY: the caller guarantees `dest` is valid for `count` bytes.
    unsafe { memset(dest, 0, count) };
}

#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, count: usize) -> i32 {
    let a = a as *const u8;
    let b = b as *const u8;
    let mut index = 0usize;
    while index < count {
        // SAFETY: the caller guarantees both ranges are valid for `count`.
        let (x, y) = unsafe {
            (
                core::ptr::read_volatile(a.add(index)),
                core::ptr::read_volatile(b.add(index)),
            )
        };
        if x != y {
            return x as i32 - y as i32;
        }
        index += 1;
    }
    0
}
