//! Public x86_64 Linux ABI definitions.
//!
//! These are facts about the ABI (numbers, struct layouts and flag values), not
//! code copied from the Linux kernel.  Keeping them in one module makes it
//! obvious where compatibility ends and the Zold implementation begins.

#![allow(dead_code)]

pub const VECTOR_LEGACY_INT80: u64 = 0x80;
pub const VECTOR_LINUX_SYSCALL: u64 = 0x81;

/// Upper bound of the canonical lower half used for user mappings.
pub const USER_TOP: u64 = 0x0000_8000_0000_0000;

pub const PAGE_SIZE: u64 = 4096;

// ---------------------------------------------------------------------------
// System call numbers (x86_64)
// ---------------------------------------------------------------------------

pub const SYS_READ: u64 = 0;
pub const SYS_WRITE: u64 = 1;
pub const SYS_OPEN: u64 = 2;
pub const SYS_CLOSE: u64 = 3;
pub const SYS_STAT: u64 = 4;
pub const SYS_FSTAT: u64 = 5;
pub const SYS_LSTAT: u64 = 6;
pub const SYS_LSEEK: u64 = 8;
pub const POLL: u64 = 7;
pub const SYS_POLL: u64 = POLL;
pub const SYS_DUP: u64 = 32;
pub const SYS_DUP2: u64 = 33;
pub const SYS_FORK: u64 = 57;
pub const SYS_VFORK: u64 = 58;
pub const SYS_EXECVE: u64 = 59;
pub const SYS_WAIT4: u64 = 61;
pub const SYS_CHDIR: u64 = 80;
pub const SYS_FCHDIR: u64 = 81;
pub const SYS_UMASK: u64 = 95;
pub const SYS_CHROOT: u64 = 161;
pub const SYS_DUP3: u64 = 292;
pub const SYS_PIPE2: u64 = 293;
pub const SYS_MMAP: u64 = 9;
pub const SYS_MPROTECT: u64 = 10;
pub const SYS_MUNMAP: u64 = 11;
pub const SYS_BRK: u64 = 12;
pub const SYS_RT_SIGACTION: u64 = 13;
pub const SYS_RT_SIGPROCMASK: u64 = 14;
pub const SYS_IOCTL: u64 = 16;
pub const SYS_READV: u64 = 19;
pub const SYS_WRITEV: u64 = 20;
pub const SYS_ACCESS: u64 = 21;
pub const SYS_SCHED_YIELD: u64 = 24;
pub const SYS_MADVISE: u64 = 28;
pub const SYS_NANOSLEEP: u64 = 35;
pub const SYS_GETPID: u64 = 39;
pub const SYS_EXIT: u64 = 60;
pub const SYS_UNAME: u64 = 63;
pub const SYS_FCNTL: u64 = 72;
pub const SYS_GETCWD: u64 = 79;
pub const SYS_READLINK: u64 = 89;
pub const SYS_CHOWN: u64 = 92;
pub const SYS_FCHOWN: u64 = 93;
pub const SYS_LCHOWN: u64 = 94;
pub const SYS_GETTIMEOFDAY: u64 = 96;
pub const SYS_GETUID: u64 = 102;
pub const SYS_GETGID: u64 = 104;
pub const SYS_SETUID: u64 = 105;
pub const SYS_SETGID: u64 = 106;
pub const SYS_GETEUID: u64 = 107;
pub const SYS_GETEGID: u64 = 108;
pub const SYS_GETPPID: u64 = 110;
pub const SYS_SETREUID: u64 = 113;
pub const SYS_SETREGID: u64 = 114;
pub const SYS_GETGROUPS: u64 = 115;
pub const SYS_SETGROUPS: u64 = 116;
pub const SYS_SETRESUID: u64 = 117;
pub const SYS_SETRESGID: u64 = 119;
pub const SYS_ARCH_PRCTL: u64 = 158;
pub const SYS_GETTID: u64 = 186;
pub const SYS_FUTEX: u64 = 202;
pub const SYS_GETDENTS64: u64 = 217;
pub const SYS_SET_TID_ADDRESS: u64 = 218;
pub const SYS_CLOCK_GETTIME: u64 = 228;
pub const SYS_CLOCK_NANOSLEEP: u64 = 230;
pub const SYS_EXIT_GROUP: u64 = 231;
pub const SYS_CLONE: u64 = 56;
pub const SYS_SIGALTSTACK: u64 = 131;
pub const SYS_RT_SIGSUSPEND: u64 = 132;
pub const SYS_SIGPENDING: u64 = 133;
pub const SYS_KILL: u64 = 62;
pub const SYS_RT_SIGRETURN: u64 = 300;
pub const SYS_OPENAT: u64 = 257;
pub const SYS_MKDIRAT: u64 = 258;
pub const SYS_NEWFSTATAT: u64 = 262;
pub const SYS_UNLINKAT: u64 = 263;
pub const SYS_READLINKAT: u64 = 267;
pub const SYS_SET_ROBUST_LIST: u64 = 273;
pub const SYS_PRLIMIT64: u64 = 302;
pub const SYS_GETRANDOM: u64 = 318;
pub const SYS_STATX: u64 = 332;
pub const SYS_RSEQ: u64 = 334;
pub const SYS_CHMOD: u64 = 90;
pub const SYS_FCHMOD: u64 = 91;
pub const SYS_STATFS: u64 = 137;
pub const SYS_FSTATFS: u64 = 138;
pub const SYS_UFS2_FORMAT: u64 = 400;
pub const SYS_REBOOT: u64 = 169;

// Linux reboot(2) command codes.
pub const LINUX_REBOOT_MAGIC1: u64 = 0xFEE1_DEAD;
pub const LINUX_REBOOT_MAGIC2: u64 = 0x2812_1969;
pub const LINUX_REBOOT_CMD_RESTART: u64 = 0x1234_5678;
pub const LINUX_REBOOT_CMD_HALT: u64 = 0x2263_AD19;
pub const LINUX_REBOOT_CMD_POWER_OFF: u64 = 0x4321_FEDC;

// ---------------------------------------------------------------------------
// errno values (returned as negative i64)
// ---------------------------------------------------------------------------

pub const EPERM: i64 = -1;
pub const ENOENT: i64 = -2;
pub const E2BIG: i64 = -7;
pub const EINTR: i64 = -4;
pub const EIO: i64 = -5;
pub const ENOEXEC: i64 = -8;
pub const EBADF: i64 = -9;
pub const ECHILD: i64 = -10;
pub const EAGAIN: i64 = -11;
pub const ENOMEM: i64 = -12;
pub const EACCES: i64 = -13;
pub const EFAULT: i64 = -14;
pub const EEXIST: i64 = -17;
pub const ENODEV: i64 = -19;
pub const ENOTDIR: i64 = -20;
pub const EISDIR: i64 = -21;
pub const EINVAL: i64 = -22;
pub const ENFILE: i64 = -23;
pub const EMFILE: i64 = -24;
pub const ENOTTY: i64 = -25;
pub const ENOSPC: i64 = -28;
pub const EFBIG: i64 = -27;
pub const EROFS: i64 = -30;
pub const ENAMETOOLONG: i64 = -36;
pub const ENOSYS: i64 = -38;
pub const ESRCH: i64 = -3;
pub const ENOTEMPTY: i64 = -39;
pub const ELOOP: i64 = -40;
pub const ERANGE: i64 = -34;
pub const EOVERFLOW: i64 = -75;
pub const EOPNOTSUPP: i64 = -95;
pub const ENOTSUP: i64 = -95;
pub const ESPIPE: i64 = -29;
pub const EPIPE: i64 = -32;

// ---------------------------------------------------------------------------
// Signal numbers (Linux x86_64)
// ---------------------------------------------------------------------------

pub const SIGHUP: u64 = 1;
pub const SIGINT: u64 = 2;
pub const SIGQUIT: u64 = 3;
pub const SIGILL: u64 = 4;
pub const SIGTRAP: u64 = 5;
pub const SIGABRT: u64 = 6;
pub const SIGBUS: u64 = 7;
pub const SIGFPE: u64 = 8;
pub const SIGKILL: u64 = 9;
pub const SIGUSR1: u64 = 10;
pub const SIGSEGV: u64 = 11;
pub const SIGUSR2: u64 = 12;
pub const SIGPIPE: u64 = 13;
pub const SIGALRM: u64 = 14;
pub const SIGTERM: u64 = 15;
pub const SIGSTKFLT: u64 = 16;
pub const SIGCHLD: u64 = 17;
pub const SIGCONT: u64 = 18;
pub const SIGSTOP: u64 = 19;
pub const SIGTSTP: u64 = 20;
pub const SIGTTIN: u64 = 21;
pub const SIGTTOU: u64 = 22;
pub const SIGURG: u64 = 23;
pub const SIGXCPU: u64 = 24;
pub const SIGXFSZ: u64 = 25;
pub const SIGVTALRM: u64 = 26;
pub const SIGPROF: u64 = 27;
pub const SIGWINCH: u64 = 28;
pub const SIGIO: u64 = 29;
pub const SIGPWR: u64 = 30;
pub const SIGSYS: u64 = 31;

/// Signal handler special values (as pointer-sized integers).
pub const SIG_DFL: u64 = 0; // default action
pub const SIG_IGN: u64 = 1; // ignore signal

/// Highest signal number supported by the kernel's u64 signal sets.
pub const SIG_MAX: u64 = 64;

/// Signal mask bit for a signal number.
#[inline]
pub const fn sig_mask(sig: u64) -> u64 {
    1u64 << (sig - 1)
}

// ---------------------------------------------------------------------------
// clone flags (Linux x86_64)
// ---------------------------------------------------------------------------

pub const CLONE_VM: u64 = 0x00000100;
pub const CLONE_FS: u64 = 0x00000200;
pub const CLONE_FILES: u64 = 0x00000400;
pub const CLONE_SIGHAND: u64 = 0x00000800;
pub const CLONE_THREAD: u64 = 0x00010000;

/// `struct sigaction` (x86_64 layout, 32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SigAction {
    pub handler: u64, // 0=SIG_DFL, 1=SIG_IGN, else handler address
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64, // signal mask applied while running the handler
}

/// `sigaltstack` flags.
pub const SS_ONSTACK: u64 = 0x00000001;
pub const SS_DISABLE: u64 = 0x00000002;

/// `struct sigaltstack` (x86_64 layout, 24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SigAltStack {
    pub ss_sp: u64,
    pub ss_flags: i32,
    pub ss_size: u64,
}

// ---------------------------------------------------------------------------
// open / mmap / arch_prctl / clock flags
// ---------------------------------------------------------------------------

pub const O_RDONLY: u64 = 0o0;
pub const O_WRONLY: u64 = 0o1;
pub const O_RDWR: u64 = 0o2;
pub const O_CREAT: u64 = 0o100;
pub const O_EXCL: u64 = 0o200;
pub const O_TRUNC: u64 = 0o1000;
pub const O_APPEND: u64 = 0o2000;
pub const O_DIRECTORY: u64 = 0o200000;
pub const O_CLOEXEC: u64 = 0o2000000;

pub const AT_FDCWD: u64 = (-100i64) as u64;
pub const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
pub const AT_REMOVEDIR: u64 = 0x200;

pub const MAP_PRIVATE: u64 = 0x02;
pub const MAP_FIXED: u64 = 0x10;
pub const MAP_ANONYMOUS: u64 = 0x20;

pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const PROT_EXEC: u64 = 4;

pub const ARCH_SET_GS: u64 = 0x1001;
pub const ARCH_SET_FS: u64 = 0x1002;
pub const ARCH_GET_FS: u64 = 0x1003;
pub const ARCH_GET_GS: u64 = 0x1004;

pub const CLOCK_REALTIME: u64 = 0;
pub const CLOCK_MONOTONIC: u64 = 1;

pub const SEEK_SET: u64 = 0;
pub const SEEK_CUR: u64 = 1;
pub const SEEK_END: u64 = 2;

pub const DT_UNKNOWN: u8 = 0;
pub const DT_FIFO: u8 = 1;
pub const DT_CHR: u8 = 2;
pub const DT_DIR: u8 = 4;
pub const DT_BLK: u8 = 6;
pub const DT_REG: u8 = 8;

pub const S_IFDIR: u32 = 0o040000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFBLK: u32 = 0o060000;
pub const S_IFIFO: u32 = 0o010000;

pub const POLLIN: i16 = 0x0001;
pub const POLLPRI: i16 = 0x0002;
pub const POLLOUT: i16 = 0x0004;
pub const POLLERR: i16 = 0x0008;
pub const POLLHUP: i16 = 0x0010;

pub const TCGETS: u64 = 0x5401;
pub const TCSETS: u64 = 0x5402;
pub const TCSETSW: u64 = 0x5403;
pub const TCSETSF: u64 = 0x5404;
pub const TIOCGWINSZ: u64 = 0x5413;

/// `struct statfs` field selectors and termios flag bits (x86_64 UAPI).
pub const STATFS_SIZE: usize = 112;
/// c_lflag bits.
pub const TERM_ISIG: u32 = 0x0001;
pub const TERM_ICANON: u32 = 0x0002;
pub const TERM_ECHO: u32 = 0x0008;
pub const TERM_ECHOE: u32 = 0x0010;
pub const TERM_IEXTEN: u32 = 0x8000;
/// c_iflag bits.
pub const TERM_IXON: u32 = 0x0400;
pub const TERM_ICRNL: u32 = 0x0100;

pub const RLIM_INFINITY: u64 = u64::MAX;

// ---------------------------------------------------------------------------
// UAPI structures (x86_64 layouts)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Timespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Timeval {
    pub tv_sec: i64,
    pub tv_usec: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Iovec {
    pub iov_base: u64,
    pub iov_len: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Rlimit {
    pub rlim_cur: u64,
    pub rlim_max: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

pub const UTSNAME_LENGTH: usize = 65;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Utsname {
    pub sysname: [u8; UTSNAME_LENGTH],
    pub nodename: [u8; UTSNAME_LENGTH],
    pub release: [u8; UTSNAME_LENGTH],
    pub version: [u8; UTSNAME_LENGTH],
    pub machine: [u8; UTSNAME_LENGTH],
    pub domainname: [u8; UTSNAME_LENGTH],
}

impl Utsname {
    pub fn new() -> Self {
        let mut name = Self {
            sysname: [0; UTSNAME_LENGTH],
            nodename: [0; UTSNAME_LENGTH],
            release: [0; UTSNAME_LENGTH],
            version: [0; UTSNAME_LENGTH],
            machine: [0; UTSNAME_LENGTH],
            domainname: [0; UTSNAME_LENGTH],
        };
        copy_cstr(&mut name.sysname, b"ZoldOS");
        copy_cstr(&mut name.nodename, b"zold");
        copy_cstr(&mut name.release, b"0.2.0");
        copy_cstr(&mut name.version, b"Zold-Kernel native Linux ABI");
        copy_cstr(&mut name.machine, b"x86_64");
        copy_cstr(&mut name.domainname, b"(none)");
        name
    }
}

impl Default for Utsname {
    fn default() -> Self {
        Self::new()
    }
}

fn copy_cstr(dst: &mut [u8], src: &[u8]) {
    let len = src.len().min(dst.len().saturating_sub(1));
    dst[..len].copy_from_slice(&src[..len]);
    dst[len] = 0;
}

/// x86_64 `struct stat` as expected by glibc/musl.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Stat {
    pub st_dev: u64,
    pub st_ino: u64,
    pub st_nlink: u64,
    pub st_mode: u32,
    pub st_uid: u32,
    pub st_gid: u32,
    pub __pad0: i32,
    pub st_rdev: u64,
    pub st_size: i64,
    pub st_blksize: i64,
    pub st_blocks: i64,
    pub st_atim: Timespec,
    pub st_mtim: Timespec,
    pub st_ctim: Timespec,
    pub __unused: [i64; 3],
}

impl Stat {
    pub fn empty() -> Self {
        Self {
            st_dev: 0,
            st_ino: 0,
            st_nlink: 0,
            st_mode: 0,
            st_uid: 0,
            st_gid: 0,
            __pad0: 0,
            st_rdev: 0,
            st_size: 0,
            st_blksize: 0,
            st_blocks: 0,
            st_atim: Timespec::default(),
            st_mtim: Timespec::default(),
            st_ctim: Timespec::default(),
            __unused: [0; 3],
        }
    }
}

/// Variable-size `struct linux_dirent64`; the name starts at offset 19.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct Dirent64Header {
    pub d_ino: u64,
    pub d_off: i64,
    pub d_reclen: u16,
    pub d_type: u8,
}

// ---------------------------------------------------------------------------
// ELF auxv
// ---------------------------------------------------------------------------

pub const AT_NULL: u64 = 0;
pub const AT_IGNORE: u64 = 1;
pub const AT_EXECFD: u64 = 2;
pub const AT_PHDR: u64 = 3;
pub const AT_PHENT: u64 = 4;
pub const AT_PHNUM: u64 = 5;
pub const AT_PAGESZ: u64 = 6;
pub const AT_BASE: u64 = 7;
pub const AT_FLAGS: u64 = 8;
pub const AT_ENTRY: u64 = 9;
pub const AT_NOTELF: u64 = 10;
pub const AT_UID: u64 = 11;
pub const AT_EUID: u64 = 12;
pub const AT_GID: u64 = 13;
pub const AT_EGID: u64 = 14;
pub const AT_PLATFORM: u64 = 15;
pub const AT_HWCAP: u64 = 16;
pub const AT_CLKTCK: u64 = 17;
pub const AT_SECURE: u64 = 23;
pub const AT_RANDOM: u64 = 25;
pub const AT_EXECFN: u64 = 31;

// ---------------------------------------------------------------------------
// Zold native ABI (int 0x80)
// ---------------------------------------------------------------------------
//
// The Zold core defines its own small syscall table for native programs.
// Numbers are deliberately distinct from Linux so the two ABIs can never be
// confused: `int 0x80` carries Zold numbers, the `syscall` instruction
// carries Linux numbers.  Arguments use the same register convention as the
// Linux ABI (rdi, rsi, rdx, r10, r8, r9) and errors are negative errno.

pub const ZOLD_WRITE: u64 = 1;
pub const ZOLD_READ: u64 = 2;
pub const ZOLD_EXIT: u64 = 3;
pub const ZOLD_OPEN: u64 = 4;
pub const ZOLD_CLOSE: u64 = 5;
pub const ZOLD_LSEEK: u64 = 6;
pub const ZOLD_FSTAT: u64 = 7;
pub const ZOLD_BRK: u64 = 8;
pub const ZOLD_MMAP: u64 = 9;
pub const ZOLD_MUNMAP: u64 = 10;
pub const ZOLD_EXECVE: u64 = 11;
pub const ZOLD_FORK: u64 = 12;
pub const ZOLD_WAIT: u64 = 13;
pub const ZOLD_GETPID: u64 = 14;
pub const ZOLD_UNAME: u64 = 15;
pub const ZOLD_CLOCK: u64 = 16;
pub const ZOLD_DUP: u64 = 17;
pub const ZOLD_DUP2: u64 = 18;
pub const ZOLD_PIPE: u64 = 19;
pub const ZOLD_CHDIR: u64 = 20;
pub const ZOLD_GETCWD: u64 = 21;
pub const ZOLD_POLL: u64 = 22;
pub const ZOLD_JAIL: u64 = 23;
pub const ZOLD_ARCH_PRCTL: u64 = 24;
