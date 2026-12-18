//! Minimal freestanding runtime for native ZoldOS programs.
//!
//! No allocator and no libc: every operation is a direct Linux x86_64
//! `syscall` (the compatibility ABI) against the Zold kernel, using fixed
//! buffers.  Each program supplies `_start_rust`; the assembly shim below
//! aligns RSP to the System V convention and calls it.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

pub mod sha512crypt;

use core::ffi::c_void;
use core::panic::PanicInfo;

pub const SYS_READ: u64 = 0;
pub const SYS_WRITE: u64 = 1;
pub const SYS_CLOSE: u64 = 3;
pub const SYS_STAT: u64 = 4;
pub const SYS_FSTAT: u64 = 5;
pub const SYS_LSEEK: u64 = 8;
pub const SYS_IOCTL: u64 = 16;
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
pub const SYS_GETPPID: u64 = 110;
pub const SYS_EXIT: u64 = 60;
pub const SYS_UNAME: u64 = 63;
pub const SYS_CHMOD: u64 = 90;
pub const SYS_FCHMOD: u64 = 91;
pub const SYS_STATFS: u64 = 137;
pub const SYS_FSTATFS: u64 = 138;
pub const SYS_GETUID: u64 = 102;
pub const SYS_GETGID: u64 = 104;
pub const SYS_SETUID: u64 = 105;
pub const SYS_SETGID: u64 = 106;
pub const SYS_GETEUID: u64 = 107;
pub const SYS_GETEGID: u64 = 108;
pub const SYS_SETREUID: u64 = 113;
pub const SYS_SETREGID: u64 = 114;
pub const SYS_GETGROUPS: u64 = 115;
pub const SYS_SETGROUPS: u64 = 116;
pub const SYS_SETRESUID: u64 = 117;
pub const SYS_SETRESGID: u64 = 119;
pub const SYS_CHOWN: u64 = 92;
pub const SYS_FCHOWN: u64 = 93;
pub const SYS_LCHOWN: u64 = 94;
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
pub const SYS_UFS2_FORMAT: u64 = 400;
pub const SYS_REBOOT: u64 = 169;
pub const LINUX_REBOOT_MAGIC1: u64 = 0xFEE1_DEAD;
pub const LINUX_REBOOT_MAGIC2: u64 = 0x2812_1969;
pub const LINUX_REBOOT_CMD_RESTART: u64 = 0x1234_5678;
pub const LINUX_REBOOT_CMD_HALT: u64 = 0x2263_AD19;
pub const LINUX_REBOOT_CMD_POWER_OFF: u64 = 0x4321_FEDC;

pub const AT_FDCWD: u64 = (-100i64) as u64;
pub const AT_REMOVEDIR: u64 = 0x200;
pub const SEEK_SET: u64 = 0;
pub const SEEK_CUR: u64 = 1;
pub const SEEK_END: u64 = 2;
// termios request codes and c_lflag/c_iflag bits (public x86_64 UAPI)
pub const TCGETS: u64 = 0x5401;
pub const TCSETS: u64 = 0x5402;
pub const TCSETSW: u64 = 0x5403;
pub const TCSETSF: u64 = 0x5404;
pub const TIOCGWINSZ: u64 = 0x5413;
pub const TERM_ISIG: u32 = 0x0001;
pub const TERM_ICANON: u32 = 0x0002;
pub const TERM_ECHO: u32 = 0x0008;
pub const TERM_ECHOE: u32 = 0x0010;
pub const TERM_IEXTEN: u32 = 0x8000;
pub const TERM_IXON: u32 = 0x0400;
pub const TERM_ICRNL: u32 = 0x0100;
/// Size of an x86_64 `struct termios` (c_iflag/c_oflag/c_cflag/c_lflag,
/// c_line and the 32 control chars).
pub const TERMIOS_SIZE: usize = 36;
pub const TERMIOS_LFLAG: usize = 12;
pub const TERMIOS_IFLAG: usize = 0;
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

/// Map `length` bytes of anonymous, private, read/write memory.
pub fn mmap(length: u64) -> i64 {
    unsafe {
        syscall(
            SYS_MMAP,
            0,
            length,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            (-1i64) as u64,
            0,
        )
    }
}

pub fn munmap(address: u64, length: u64) -> i64 {
    unsafe { syscall(SYS_MUNMAP, address, length, 0, 0, 0, 0) }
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
    // Delegate line editing (backspace/DEL, echo) to the kernel's canonical
    // sys_read.  Reading one byte at a time here would give the kernel a
    // fresh edit buffer per byte and discard backspaces; echoing here too
    // would double-print every character.
    let read = read_fd(fd, buffer);
    if read <= 0 {
        return 0;
    }
    let mut count = read as usize;
    while count > 0 && (buffer[count - 1] == b'\n' || buffer[count - 1] == b'\r') {
        count -= 1;
    }
    count
}

fn linux_reboot(command: u64) -> i64 {
    unsafe {
        syscall(
            SYS_REBOOT,
            LINUX_REBOOT_MAGIC1,
            LINUX_REBOOT_MAGIC2,
            command,
            0,
            0,
            0,
        )
    }
}

/// Reboot the machine.
pub fn reboot() -> i64 {
    linux_reboot(LINUX_REBOOT_CMD_RESTART)
}

/// Power off the machine via the Linux reboot(2) power-off command.
pub fn poweroff() -> i64 {
    linux_reboot(LINUX_REBOOT_CMD_POWER_OFF)
}

/// Halt the machine via the Linux reboot(2) halt command.
pub fn halt() -> i64 {
    linux_reboot(LINUX_REBOOT_CMD_HALT)
}

/// Format a block-device partition as UFS2 and seed it from the initramfs.
/// Returns 0 on success or a negative errno.
pub fn ufs2_format(fd: i64, offset_lba: u64, num_sectors: u64) -> i64 {
    unsafe {
        syscall(
            SYS_UFS2_FORMAT,
            fd as u64,
            offset_lba,
            num_sectors,
            0,
            0,
            0,
        )
    }
}

// ---------------------------------------------------------------------------
// Additional syscall wrappers (public x86_64 ABI, implemented by Zold-Kernel)
// ---------------------------------------------------------------------------

pub fn getppid() -> i64 {
    // SAFETY: no pointers are involved.
    unsafe { syscall(SYS_GETPPID, 0, 0, 0, 0, 0, 0) }
}

pub fn getuid() -> u32 {
    // SAFETY: no pointers are involved.
    unsafe { syscall(SYS_GETUID, 0, 0, 0, 0, 0, 0) as u32 }
}

pub fn getgid() -> u32 {
    // SAFETY: no pointers are involved.
    unsafe { syscall(SYS_GETGID, 0, 0, 0, 0, 0, 0) as u32 }
}

pub fn geteuid() -> u32 {
    // SAFETY: no pointers are involved.
    unsafe { syscall(SYS_GETEUID, 0, 0, 0, 0, 0, 0) as u32 }
}

pub fn getegid() -> u32 {
    // SAFETY: no pointers are involved.
    unsafe { syscall(SYS_GETEGID, 0, 0, 0, 0, 0, 0) as u32 }
}

/// Set the (real/effective/saved) user id.  Returns 0 or a negative errno.
pub fn setuid(uid: u32) -> i64 {
    unsafe { syscall(SYS_SETUID, uid as u64, 0, 0, 0, 0, 0) }
}

pub fn setgid(gid: u32) -> i64 {
    unsafe { syscall(SYS_SETGID, gid as u64, 0, 0, 0, 0, 0) }
}

/// `-1` leaves that id unchanged.
pub fn setreuid(ruid: i64, euid: i64) -> i64 {
    unsafe { syscall(SYS_SETREUID, ruid as u64, euid as u64, 0, 0, 0, 0) }
}

pub fn setregid(rgid: i64, egid: i64) -> i64 {
    unsafe { syscall(SYS_SETREGID, rgid as u64, egid as u64, 0, 0, 0, 0) }
}

pub fn setresuid(ruid: i64, euid: i64, suid: i64) -> i64 {
    unsafe { syscall(SYS_SETRESUID, ruid as u64, euid as u64, suid as u64, 0, 0, 0) }
}

pub fn setresgid(rgid: i64, egid: i64, sgid: i64) -> i64 {
    unsafe { syscall(SYS_SETRESGID, rgid as u64, egid as u64, sgid as u64, 0, 0, 0) }
}

/// Fill `groups` with the supplementary group list; returns the count or a
/// negative errno.  An empty slice performs the `getgroups(0, NULL)` size
/// query: the kernel then only reports how many groups there are.
pub fn getgroups(groups: &mut [u32]) -> i64 {
    let ptr = if groups.is_empty() {
        0
    } else {
        groups.as_mut_ptr() as u64
    };
    unsafe { syscall(SYS_GETGROUPS, groups.len() as u64, ptr, 0, 0, 0, 0) }
}

pub fn setgroups(groups: &[u32]) -> i64 {
    unsafe {
        syscall(
            SYS_SETGROUPS,
            groups.len() as u64,
            groups.as_ptr() as u64,
            0,
            0,
            0,
            0,
        )
    }
}

/// Change ownership; `-1` leaves that field unchanged.  `path` must be
/// NUL-terminated.
pub fn chown(path: &[u8], uid: i64, gid: i64) -> i64 {
    unsafe { syscall(SYS_CHOWN, path.as_ptr() as u64, uid as u64, gid as u64, 0, 0, 0) }
}

pub fn lchown(path: &[u8], uid: i64, gid: i64) -> i64 {
    unsafe { syscall(SYS_LCHOWN, path.as_ptr() as u64, uid as u64, gid as u64, 0, 0, 0) }
}

pub fn fchown(fd: i64, uid: i64, gid: i64) -> i64 {
    unsafe { syscall(SYS_FCHOWN, fd as u64, uid as u64, gid as u64, 0, 0, 0) }
}

pub fn lseek(fd: i64, offset: i64, whence: u64) -> i64 {
    // SAFETY: no pointers are involved.
    unsafe { syscall(SYS_LSEEK, fd as u64, offset as u64, whence, 0, 0, 0) }
}

pub fn ioctl(fd: i64, request: u64, argument: u64) -> i64 {
    // SAFETY: validity of `argument` depends on `request`; the kernel checks
    // every user pointer before reading or writing it.
    unsafe { syscall(SYS_IOCTL, fd as u64, request, argument, 0, 0, 0) }
}

pub fn tcgetattr(fd: i64, termios: &mut [u8; TERMIOS_SIZE]) -> i64 {
    ioctl(fd, TCGETS, termios.as_mut_ptr() as u64)
}

pub fn tcsetattr(fd: i64, termios: &[u8; TERMIOS_SIZE]) -> i64 {
    ioctl(fd, TCSETS, termios.as_ptr() as u64)
}

pub fn chmod(path: &[u8], mode: u32) -> i64 {
    // `path` must be NUL-terminated.
    // SAFETY: the kernel validates the user path pointer.
    unsafe { syscall(SYS_CHMOD, path.as_ptr() as u64, mode as u64, 0, 0, 0, 0) }
}

pub fn fchmod(fd: i64, mode: u32) -> i64 {
    // SAFETY: no pointers are involved.
    unsafe { syscall(SYS_FCHMOD, fd as u64, mode as u64, 0, 0, 0, 0) }
}

/// The subset of x86_64 `struct statfs` (112 bytes) native programs need:
/// block size at 8, total/free/available blocks at 16/24/32, file counts
/// at 40/48, maximum name length at 64, fragment size at 72.
pub struct StatFs {
    pub block_size: u64,
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
    pub files: u64,
    pub ffree: u64,
    pub namelen: u64,
    pub fragment_size: u64,
}

fn decode_statfs(buffer: &[u8; 112]) -> StatFs {
    let get = |offset: usize| {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&buffer[offset..offset + 8]);
        u64::from_le_bytes(bytes)
    };
    StatFs {
        block_size: get(8),
        blocks: get(16),
        bfree: get(24),
        bavail: get(32),
        files: get(40),
        ffree: get(48),
        namelen: get(64),
        fragment_size: get(72),
    }
}

pub fn statfs(path: &[u8]) -> Result<StatFs, i64> {
    // `path` must be NUL-terminated.
    let mut buffer = [0u8; 112];
    // SAFETY: both pointers are valid for the duration of the call.
    let result = unsafe {
        syscall(
            SYS_STATFS,
            path.as_ptr() as u64,
            buffer.as_mut_ptr() as u64,
            0,
            0,
            0,
            0,
        )
    };
    if result < 0 {
        Err(result)
    } else {
        Ok(decode_statfs(&buffer))
    }
}

pub fn fstatfs(fd: i64) -> Result<StatFs, i64> {
    let mut buffer = [0u8; 112];
    // SAFETY: `buffer` is a valid writable user range for the call.
    let result = unsafe {
        syscall(
            SYS_FSTATFS,
            fd as u64,
            buffer.as_mut_ptr() as u64,
            0,
            0,
            0,
            0,
        )
    };
    if result < 0 {
        Err(result)
    } else {
        Ok(decode_statfs(&buffer))
    }
}

/// Build a NUL-terminated `/proc/<pid>/status` path in `dst`.
pub fn proc_status_path(pid: u64, dst: &mut [u8; 128]) -> &[u8] {
    const PREFIX: &[u8] = b"/proc/";
    const SUFFIX: &[u8] = b"/status";
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    let mut value = pid;
    if value == 0 {
        digits[0] = b'0';
        count = 1;
    }
    while value != 0 {
        digits[count] = b'0' + (value % 10) as u8;
        value /= 10;
        count += 1;
    }
    let mut offset = 0usize;
    for &byte in PREFIX {
        dst[offset] = byte;
        offset += 1;
    }
    for index in 0..count {
        dst[offset] = digits[count - 1 - index];
        offset += 1;
    }
    for &byte in SUFFIX {
        dst[offset] = byte;
        offset += 1;
    }
    dst[offset] = 0;
    &dst[..=offset]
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
