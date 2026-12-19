//! Linux x86_64 system-call ABI compatibility layer.
//!
//! This module is deliberately isolated from the Zold core.  It owns the
//! public ABI surface (numbers, structures, register conventions), the
//! `syscall` entry setup and the dispatcher that implements each call in terms
//! of Zold primitives.  No Linux kernel source is used: the UAPI is treated as
//! a specification and every implementation below is original Rust.
//!
//! The layer is optional.  Removing `mod compat;` removes user-mode Linux
//! compatibility without touching the bootstrap kernel.

pub mod abi;
pub mod elf;
pub mod process;
pub mod uaccess;

use crate::arch::x86_64::{rdmsr, wrmsr};
use crate::console;
use crate::drivers::pit;
use crate::interrupts::InterruptFrame;
use abi::*;
use alloc::vec::Vec;

const IA32_EFER: u32 = 0xC000_0080;
const IA32_STAR: u32 = 0xC000_0081;
const IA32_LSTAR: u32 = 0xC000_0082;
const IA32_FMASK: u32 = 0xC000_0084;
const IA32_FS_BASE: u32 = 0xC000_0100;
const IA32_GS_BASE: u32 = 0xC000_0101;

const EFER_SCE: u64 = 1 << 0;
const RFLAGS_IF: u64 = 1 << 9;
const RFLAGS_DF: u64 = 1 << 10;
const RFLAGS_TF: u64 = 1 << 8;

extern "C" {
    fn syscall_entry();
}

/// Install the `syscall`/`iretq` entry path.
///
/// `STAR` supplies the kernel CS/SS pair used immediately after `syscall`.
/// Returns are made with `iretq` (see `interrupts/stubs.S`), so no `SYSRET`
/// selector ordering constraints are imposed on the GDT.
pub fn init() {
    if !crate::cpu::syscall_enabled() {
        crate::println!("[compat] syscall instruction unavailable; only int 0x80 works");
        return;
    }

    // SAFETY: this runs once during boot, after the GDT has been loaded, and
    // the values are the architectural selector/MSR constants defined above.
    unsafe {
        wrmsr(IA32_EFER, rdmsr(IA32_EFER) | EFER_SCE);
        // SYSCALL: CS = STAR[47:32] & !3 = 0x08, SS = 0x10.
        wrmsr(IA32_STAR, (crate::arch::x86_64::gdt::KERNEL_CODE_SELECTOR as u64) << 32);
        wrmsr(IA32_LSTAR, syscall_entry as *const () as u64);
        // Clear IF, DF and TF on entry.  IF is restored from the saved RFLAGS
        // by iretq when the syscall returns.
        wrmsr(IA32_FMASK, RFLAGS_IF | RFLAGS_DF | RFLAGS_TF);
        wrmsr(IA32_FS_BASE, 0);
        wrmsr(IA32_GS_BASE, 0);
    }
    crate::println!(
        "[compat] linux x86_64 syscall ABI ready: LSTAR={:#018x}, FMASK={:#x}",
        syscall_entry as *const () as u64,
        RFLAGS_IF | RFLAGS_DF | RFLAGS_TF
    );
}

/// Set the FS base used by user TLS (`arch_prctl(ARCH_SET_FS)`).
pub fn set_fs_base(base: u64) {
    // SAFETY: writing IA32_FS_BASE is a privileged operation and the caller is
    // either boot or the syscall dispatcher.
    unsafe { wrmsr(IA32_FS_BASE, base) };
}

pub fn set_gs_base(base: u64) {
    // SAFETY: same as `set_fs_base`.
    unsafe { wrmsr(IA32_GS_BASE, base) };
}

fn clobber_interrupts<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: the syscall entry masks interrupts; blocking calls need the PIT
    // and keyboard IRQs to make progress.  The state is restored afterwards.
    unsafe { crate::arch::x86_64::enable_interrupts() };
    let value = f();
    unsafe { crate::arch::x86_64::disable_interrupts() };
    value
}

/// Dispatch one Linux system call from the common interrupt frame.
pub fn handle(frame: &mut InterruptFrame) {
    let number = frame.rax;
    let a1 = frame.rdi;
    let a2 = frame.rsi;
    let a3 = frame.rdx;
    let a4 = frame.r10;
    let a5 = frame.r8;
    let a6 = frame.r9;

    let result = match number {
        SYS_READ => sys_read(a1, a2, a3),
        SYS_WRITE => sys_write(a1, a2, a3),
        SYS_OPEN => sys_open(a1, a2, a3),
        SYS_CLOSE => sys_close(a1),
        SYS_STAT => sys_stat(a1, a2),
        SYS_FSTAT => sys_fstat(a1, a2),
        SYS_LSTAT => sys_stat(a1, a2),
        SYS_LSEEK => sys_lseek(a1, a2 as i64, a3),
        SYS_MMAP => sys_mmap(a1, a2, a3, a4, a5, a6),
        SYS_MPROTECT => sys_mprotect(a1, a2, a3),
        SYS_MUNMAP => sys_munmap(a1, a2),
        SYS_BRK => sys_brk(a1),
        SYS_READV => sys_readv(a1, a2, a3),
        SYS_WRITEV => sys_writev(a1, a2, a3),
        SYS_ACCESS => sys_access(a1, a2),
        SYS_SCHED_YIELD => {
            // `sys_yield` performs a cooperative context switch by rewriting
            // `frame` in place.  When it returns true, the frame now belongs
            // to the next process and we must not clobber its registers.
            if process::sys_yield(frame) {
                return;
            }
            Ok(0)
        }
        SYS_KILL => process::sys_kill(a1, a2),
        SYS_CLONE => process::sys_clone(frame, a1, a2, a3, a4, a5),
        SYS_RT_SIGACTION => process::sys_rt_sigaction(a1, a2, a3, a4),
        SYS_RT_SIGPROCMASK => process::sys_rt_sigprocmask(a1, a2, a3, a4),
        SYS_RT_SIGRETURN => {
            process::sys_rt_sigreturn(frame);
        }
        SYS_SIGALTSTACK => process::sys_sigaltstack(a2, a3),
        SYS_RT_SIGSUSPEND => process::sys_rt_sigsuspend(a2, a3),
        SYS_SIGPENDING => process::sys_sigpending(a2),
        SYS_EXIT_GROUP => process::sys_exit_group(a1 as i32),
        SYS_MADVISE => Ok(0),
        SYS_NANOSLEEP => sys_nanosleep(a1, a2),
        SYS_GETPID | SYS_GETTID => sys_getpid(),
        SYS_GETPPID => sys_getppid(),
        SYS_GETUID => sys_getuid(),
        SYS_GETEUID => sys_geteuid(),
        SYS_GETGID => sys_getgid(),
        SYS_GETEGID => sys_getegid(),
        SYS_SETUID => sys_setuid(a1),
        SYS_SETGID => sys_setgid(a1),
        SYS_SETREUID => sys_setreuid(a1, a2),
        SYS_SETREGID => sys_setregid(a1, a2),
        SYS_SETRESUID => sys_setresuid(a1, a2, a3),
        SYS_SETRESGID => sys_setresgid(a1, a2, a3),
        SYS_GETGROUPS => sys_getgroups(a1, a2),
        SYS_SETGROUPS => sys_setgroups(a1, a2),
        SYS_CHOWN => sys_chown(a1, a2, a3),
        SYS_LCHOWN => sys_chown(a1, a2, a3),
        SYS_FCHOWN => sys_fchown(a1, a2, a3),
        SYS_UNAME => sys_uname(a1),
        SYS_FCNTL => sys_fcntl(a1, a2, a3),
        SYS_GETCWD => sys_getcwd(a1, a2),
        SYS_READLINK | SYS_READLINKAT => Err(ENOENT),
        SYS_GETTIMEOFDAY => sys_gettimeofday(a1, a2),
        SYS_ARCH_PRCTL => sys_arch_prctl(a1, a2),
        SYS_FUTEX => sys_futex(a1, a2, a3, a4, a5, a6),
        SYS_GETDENTS64 => sys_getdents64(a1, a2, a3),
        SYS_SET_TID_ADDRESS => sys_getpid(),
        SYS_CLOCK_GETTIME => sys_clock_gettime(a1, a2),
        SYS_CLOCK_NANOSLEEP => sys_clock_nanosleep(a1, a2, a3, a4),
        SYS_OPENAT => sys_openat(a1, a2, a3, a4),
        SYS_MKDIRAT => sys_mkdirat(a1, a2, a3),
        SYS_UNLINKAT => sys_unlinkat(a1, a2, a3),
        SYS_NEWFSTATAT => sys_newfstatat(a1, a2, a3, a4),
        SYS_SET_ROBUST_LIST => Ok(0),
        SYS_PRLIMIT64 => sys_prlimit64(a1, a2, a3, a4),
        SYS_UFS2_FORMAT => sys_ufs2_format(a1, a2, a3),
        SYS_GETRANDOM => sys_getrandom(a1, a2, a3),
        SYS_POLL => sys_poll(a1, a2, a3 as i64),
        SYS_DUP => sys_dup(a1),
        SYS_DUP2 => sys_dup2(a1, a2),
        SYS_DUP3 => sys_dup3(a1, a2, a3),
        SYS_PIPE2 => sys_pipe2(a1, a2),
        SYS_CHDIR => sys_chdir(a1),
        SYS_FCHDIR => process::with_context(|context| context.fchdir(a1).map(|_| 0))
            .and_then(|result| result),
        SYS_UMASK => Ok(0),
        SYS_CHROOT => sys_jail(a1),
        SYS_IOCTL => sys_ioctl(a1, a2, a3),
        SYS_CHMOD => sys_chmod(a1, a2),
        SYS_FCHMOD => sys_fchmod(a1, a2),
        SYS_STATFS => sys_statfs(a1, a2),
        SYS_FSTATFS => sys_fstatfs(a1, a2),
        SYS_FORK | SYS_VFORK => match process::try_fork(frame) {
            Ok(()) => unreachable!("try_fork diverges on success"),
            Err(error) => Err(error),
        },
        SYS_EXECVE => sys_execve(a1, a2, a3),
        SYS_WAIT4 => sys_wait4(a1 as i64, a2, a3),
        SYS_EXIT => process::exit(a1 as i32),
        SYS_REBOOT => sys_reboot(a1, a2, a3),
        _ => Err(ENOSYS),
    };

    // Deliver any pending, unblocked signal before returning to user mode.
    // If a signal handler is invoked, `frame` is rewritten and the result
    // below is discarded (the handler runs instead).
    let _delivered = process::deliver_pending_signals(frame);

    frame.rax = match result {
        Ok(value) => value as u64,
        Err(error) => error as u64,
    };
}

/// Dispatch one Zold-native system call (`int 0x80`).
///
/// Numbers come from the Zold core table in `abi` (`ZOLD_*`); arguments use
/// the same register convention as the Linux ABI.  Implementations are shared
/// with the compatibility layer because both ABIs operate on the same
/// process/fd state, but the numbering is owned by the Zold kernel.
pub fn handle_native(frame: &mut InterruptFrame) {
    let number = frame.rax;
    let a1 = frame.rdi;
    let a2 = frame.rsi;
    let a3 = frame.rdx;
    let a4 = frame.r10;
    let a5 = frame.r8;
    let a6 = frame.r9;

    let result = match number {
        ZOLD_WRITE => sys_write(a1, a2, a3),
        ZOLD_READ => sys_read(a1, a2, a3),
        ZOLD_OPEN => sys_open(a1, a2, a3),
        ZOLD_CLOSE => sys_close(a1),
        ZOLD_LSEEK => sys_lseek(a1, a2 as i64, a3),
        ZOLD_FSTAT => sys_fstat(a1, a2),
        ZOLD_BRK => sys_brk(a1),
        ZOLD_MMAP => sys_mmap(a1, a2, a3, a4, a5, a6),
        ZOLD_MUNMAP => sys_munmap(a1, a2),
        ZOLD_GETPID => sys_getpid(),
        ZOLD_UNAME => sys_uname(a1),
        ZOLD_CLOCK => sys_clock_gettime(a1, a2),
        ZOLD_DUP => sys_dup(a1),
        ZOLD_DUP2 => sys_dup2(a1, a2),
        ZOLD_PIPE => sys_pipe2(a1, a2),
        ZOLD_CHDIR => sys_chdir(a1),
        ZOLD_GETCWD => sys_getcwd(a1, a2),
        ZOLD_POLL => sys_poll(a1, a2, a3 as i64),
        ZOLD_JAIL => sys_jail(a1),
        ZOLD_ARCH_PRCTL => sys_arch_prctl(a1, a2),
        ZOLD_FORK => match process::try_fork(frame) {
            Ok(()) => unreachable!("try_fork diverges on success"),
            Err(error) => Err(error),
        },
        ZOLD_EXECVE => sys_execve(a1, a2, a3),
        ZOLD_WAIT => sys_wait4(a1 as i64, a2, a3),
        ZOLD_EXIT => process::exit(a1 as i32),
        _ => Err(ENOSYS),
    };

    frame.rax = match result {
        Ok(value) => value as u64,
        Err(error) => error as u64,
    };
}

/// Format a partition on a block-device fd as UFS2 and seed it from the
/// initramfs already in memory.  Arguments: `fd`, `offset_lba`, `num_sectors`.
fn sys_ufs2_format(fd: u64, offset_lba: u64, num_sectors: u64) -> Result<i64, i64> {
    process::sys_ufs2_format(fd, offset_lba, num_sectors)
}

// ---------------------------------------------------------------------------
// Character devices and files
// ---------------------------------------------------------------------------

fn user_add(base: u64, offset: u64) -> Result<u64, i64> {
    base.checked_add(offset).ok_or(EFAULT)
}

fn sys_read(fd: u64, buffer: u64, count: u64) -> Result<i64, i64> {
    if count == 0 {
        return Ok(0);
    }
    if count > 1 << 30 {
        return Err(EINVAL);
    }

    let kind = process::with_context(|context| context.fd_kind(fd))??;
    if kind == process::FdKind::Stdin {
        let flags = termios_lflag();
        let echo = flags & TERM_ECHO != 0;
        if flags & TERM_ICANON == 0 {
            // Raw mode (see TCSETS): bytes are delivered as they arrive with
            // no line editing; the first byte blocks, the rest drain whatever
            // is already queued so a large read cannot block forever.
            let mut done = 0u64;
            while done < count {
                let byte = if done == 0 {
                    console::read_byte_blocking()
                } else {
                    match console::try_read_byte() {
                        Some(byte) => byte,
                        None => break,
                    }
                };
                uaccess::copy_to_user(user_add(buffer, done)?, &[byte])?;
                if echo {
                    console::write_bytes(&[byte]);
                }
                done += 1;
            }
            return Ok(done as i64);
        }
        let mut done = 0u64;
        while done < count {
            let byte = console::read_byte_blocking();
            match byte {
                b'\r' | b'\n' => {
                    uaccess::copy_to_user(user_add(buffer, done)?, b"\n")?;
                    if echo {
                        console::write_bytes(b"\n");
                    }
                    done += 1;
                    break;
                }
                0x08 | 0x7F => {
                    if done > 0 {
                        done -= 1;
                        if echo {
                            console::write_bytes(b"\x08 \x08");
                        }
                    }
                }
                0x03 => break, // Ctrl-C has no signal delivery yet.
                _ => {
                    uaccess::copy_to_user(user_add(buffer, done)?, &[byte])?;
                    if echo {
                        console::write_bytes(&[byte]);
                    }
                    done += 1;
                }
            }
        }
        return Ok(done as i64);
    }

    let mut chunk = [0u8; 1024];
    let mut done = 0u64;
    while done < count {
        let amount = ((count - done) as usize).min(chunk.len());
        let read = process::with_context(|context| context.read_fd(fd, &mut chunk[..amount]))??;
        if read == 0 {
            break;
        }
        uaccess::copy_to_user(user_add(buffer, done)?, &chunk[..read])?;
        done += read as u64;
        if read < amount {
            break;
        }
    }
    Ok(done as i64)
}

fn sys_write(fd: u64, buffer: u64, count: u64) -> Result<i64, i64> {
    if count == 0 {
        return Ok(0);
    }
    if count > 1 << 30 {
        return Err(EINVAL);
    }

    let kind = process::with_context(|context| context.fd_kind(fd))??;
    let mut chunk = [0u8; 16384];
    let mut done = 0u64;
    while done < count {
        let amount = ((count - done) as usize).min(chunk.len());
        uaccess::copy_from_user(&mut chunk[..amount], user_add(buffer, done)?)?;
        let written = if kind == process::FdKind::Stdout || kind == process::FdKind::Stderr {
            console::write_bytes(&chunk[..amount]);
            amount
        } else {
            process::with_context(|context| context.write_fd(fd, &chunk[..amount]))??
        };
        if written == 0 {
            break;
        }
        done += written as u64;
        if written < amount {
            break;
        }
    }
    Ok(done as i64)
}

fn sys_readv(fd: u64, iov: u64, count: u64) -> Result<i64, i64> {
    if count > 1024 {
        return Err(EINVAL);
    }
    let mut total = 0i64;
    for index in 0..count {
        let entry: Iovec = uaccess::read_user(user_add(iov, index * 16)?)?;
        if entry.iov_len == 0 {
            continue;
        }
        let result = sys_read(fd, entry.iov_base, entry.iov_len)?;
        total += result;
        if (result as u64) < entry.iov_len {
            break;
        }
    }
    Ok(total)
}

fn sys_writev(fd: u64, iov: u64, count: u64) -> Result<i64, i64> {
    if count > 1024 {
        return Err(EINVAL);
    }
    let mut total = 0i64;
    for index in 0..count {
        let entry: Iovec = uaccess::read_user(user_add(iov, index * 16)?)?;
        if entry.iov_len != 0 {
            total += sys_write(fd, entry.iov_base, entry.iov_len)?;
        }
    }
    Ok(total)
}

fn sys_open(path: u64, flags: u64, _mode: u64) -> Result<i64, i64> {
    let path = uaccess::read_path(path)?;
    process::with_context(|context| context.open(path.as_str(), flags).map(|fd| fd as i64))?
}

fn sys_openat(dirfd: u64, path: u64, flags: u64, _mode: u64) -> Result<i64, i64> {
    if dirfd != AT_FDCWD {
        return Err(ENOTSUP);
    }
    sys_open(path, flags, 0)
}

fn sys_mkdirat(dirfd: u64, path: u64, mode: u64) -> Result<i64, i64> {
    if dirfd != AT_FDCWD {
        return Err(ENOTSUP);
    }
    let path = uaccess::read_path(path)?;
    process::with_context(|context| context.mkdir_path(path.as_str(), mode as u32).map(|_| 0))?
}

fn sys_unlinkat(dirfd: u64, path: u64, flags: u64) -> Result<i64, i64> {
    if dirfd != AT_FDCWD {
        return Err(ENOTSUP);
    }
    let path = uaccess::read_path(path)?;
    process::with_context(|context| context.unlink_path(path.as_str(), flags).map(|_| 0))?
}

fn sys_close(fd: u64) -> Result<i64, i64> {
    process::with_context(|context| context.close(fd).map(|_| 0))?
}

fn sys_lseek(fd: u64, offset: i64, whence: u64) -> Result<i64, i64> {
    process::with_context(|context| {
        context
            .lseek(fd, offset, whence)
            .map(|value| value as i64)
    })?
}

fn sys_fstat(fd: u64, buffer: u64) -> Result<i64, i64> {
    let mut stat = Stat::empty();
    process::with_context(|context| context.fstat(fd, &mut stat))??;
    uaccess::write_user(buffer, &stat)?;
    Ok(0)
}

fn sys_stat(path: u64, buffer: u64) -> Result<i64, i64> {
    let path = uaccess::read_path(path)?;
    let mut stat = Stat::empty();
    process::with_context(|context| context.stat_path(path.as_str(), &mut stat))??;
    uaccess::write_user(buffer, &stat)?;
    Ok(0)
}

fn sys_newfstatat(dirfd: u64, path: u64, buffer: u64, _flags: u64) -> Result<i64, i64> {
    if path == 0 {
        return sys_fstat(dirfd, buffer);
    }
    let mut text = [0u8; 256];
    let length = uaccess::read_cstring(path, &mut text)?;
    if length == 0 {
        return sys_fstat(dirfd, buffer);
    }
    let path = core::str::from_utf8(&text[..length]).map_err(|_| ENOENT)?;
    let mut stat = Stat::empty();
    process::with_context(|context| context.stat_path(path, &mut stat))??;
    uaccess::write_user(buffer, &stat)?;
    Ok(0)
}

fn sys_access(path: u64, mode: u64) -> Result<i64, i64> {
    let path = uaccess::read_path(path)?;
    process::with_context(|context| context.access_path(path.as_str(), mode as u32).map(|_| 0))?
}

fn sys_getdents64(fd: u64, buffer: u64, count: u64) -> Result<i64, i64> {
    if count == 0 {
        return Ok(0);
    }
    let mut chunk = [0u8; 4096];
    let amount = (count as usize).min(chunk.len());
    let written =
        process::with_context(|context| context.getdents(fd, &mut chunk[..amount]))??;
    uaccess::copy_to_user(buffer, &chunk[..written])?;
    Ok(written as i64)
}

// ---------------------------------------------------------------------------
// Memory
// ---------------------------------------------------------------------------

fn sys_brk(request: u64) -> Result<i64, i64> {
    process::with_context(|context| Ok(context.brk(request) as i64))?
}

fn sys_mmap(
    address: u64,
    length: u64,
    prot: u64,
    flags: u64,
    fd: u64,
    offset: u64,
) -> Result<i64, i64> {
    process::with_context(|context| {
        context
            .mmap(address, length, prot, flags, fd, offset)
            .map(|value| value as i64)
    })?
}

fn sys_munmap(address: u64, length: u64) -> Result<i64, i64> {
    process::with_context(|context| context.munmap(address, length).map(|_| 0))?
}

fn sys_mprotect(address: u64, length: u64, _prot: u64) -> Result<i64, i64> {
    if address % PAGE_SIZE != 0 {
        return Err(EINVAL);
    }
    let end = address.checked_add(length).ok_or(EINVAL)?;
    let mut page = address;
    while page < end {
        if crate::arch::x86_64::paging::translate_user(page).is_none() {
            return Err(ENOMEM);
        }
        page += PAGE_SIZE;
    }
    Ok(0)
}

// ---------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------

fn monotonic_ns() -> u64 {
    pit::uptime_ms().saturating_mul(1_000_000)
}

fn sys_nanosleep(request: u64, remaining: u64) -> Result<i64, i64> {
    let spec: Timespec = uaccess::read_user(request)?;
    if spec.tv_sec < 0 || spec.tv_nsec < 0 || spec.tv_nsec >= 1_000_000_000 {
        return Err(EINVAL);
    }
    let millis = (spec.tv_sec as u64)
        .saturating_mul(1000)
        .saturating_add((spec.tv_nsec as u64).div_ceil(1_000_000));
    if millis > 0 {
        clobber_interrupts(|| pit::sleep_ms(millis));
    }
    if remaining != 0 {
        let zero = Timespec::default();
        uaccess::write_user(remaining, &zero)?;
    }
    Ok(0)
}

fn sys_clock_nanosleep(clock: u64, _flags: u64, request: u64, remaining: u64) -> Result<i64, i64> {
    if clock != CLOCK_REALTIME && clock != CLOCK_MONOTONIC {
        return Err(EINVAL);
    }
    sys_nanosleep(request, remaining)
}

fn sys_clock_gettime(clock: u64, buffer: u64) -> Result<i64, i64> {
    if clock != CLOCK_REALTIME && clock != CLOCK_MONOTONIC {
        return Err(EINVAL);
    }
    let ns = monotonic_ns();
    let time = Timespec {
        tv_sec: (ns / 1_000_000_000) as i64,
        tv_nsec: (ns % 1_000_000_000) as i64,
    };
    uaccess::write_user(buffer, &time)?;
    Ok(0)
}

fn sys_gettimeofday(time: u64, timezone: u64) -> Result<i64, i64> {
    if time != 0 {
        let us = pit::uptime_ms().saturating_mul(1000);
        let value = Timeval {
            tv_sec: (us / 1_000_000) as i64,
            tv_usec: (us % 1_000_000) as i64,
        };
        uaccess::write_user(time, &value)?;
    }
    if timezone != 0 {
        let zone = [0i32; 2];
        uaccess::copy_to_user(timezone, unsafe {
            core::slice::from_raw_parts(zone.as_ptr() as *const u8, 8)
        })?;
    }
    Ok(0)
}

// ---------------------------------------------------------------------------
// Process / system information
// ---------------------------------------------------------------------------

fn sys_uname(buffer: u64) -> Result<i64, i64> {
    let name = Utsname::new();
    uaccess::write_user(buffer, &name)?;
    Ok(0)
}

fn sys_arch_prctl(code: u64, address: u64) -> Result<i64, i64> {
    match code {
        ARCH_SET_FS => {
            set_fs_base(address);
            process::with_context(|context| {
                context.fs_base = address;
                Ok(0)
            })?
        }
        ARCH_GET_FS => {
            let base = process::with_context(|context| Ok::<u64, i64>(context.fs_base))??;
            uaccess::write_user(address, &base)?;
            Ok(0)
        }
        ARCH_SET_GS => {
            set_gs_base(address);
            Ok(0)
        }
        ARCH_GET_GS => {
            uaccess::write_user(address, &0u64)?;
            Ok(0)
        }
        _ => Err(EINVAL),
    }
}

fn sys_prlimit64(_pid: u64, _resource: u64, _new: u64, old: u64) -> Result<i64, i64> {
    if old != 0 {
        let limit = Rlimit {
            rlim_cur: RLIM_INFINITY,
            rlim_max: RLIM_INFINITY,
        };
        uaccess::write_user(old, &limit)?;
    }
    Ok(0)
}

fn sys_getcwd(buffer: u64, size: u64) -> Result<i64, i64> {
    let cwd = process::with_context(|context| Ok::<_, i64>(context.getcwd()))
        .and_then(|result| result)
        .unwrap_or_else(|_| alloc::string::String::from("/"));
    if size < cwd.len() as u64 + 1 {
        return Err(ERANGE);
    }
    uaccess::copy_to_user(buffer, cwd.as_bytes())?;
    uaccess::copy_to_user(buffer + cwd.len() as u64, &[0])?;
    Ok(buffer as i64)
}

fn sys_getpid() -> Result<i64, i64> {
    process::with_context(|context| Ok::<_, i64>(context.pid as i64))
        .and_then(|result| result)
        .or(Ok(1))
}

fn sys_getppid() -> Result<i64, i64> {
    process::with_context(|context| Ok::<_, i64>(context.ppid as i64))
        .and_then(|result| result)
        .or(Ok(0))
}

fn sys_dup(fd: u64) -> Result<i64, i64> {
    process::with_context(|context| context.dup(fd).map(|value| value as i64))?
}

fn sys_dup2(oldfd: u64, newfd: u64) -> Result<i64, i64> {
    process::with_context(|context| context.dup2(oldfd, newfd).map(|value| value as i64))?
}

fn sys_dup3(oldfd: u64, newfd: u64, flags: u64) -> Result<i64, i64> {
    if flags & !O_CLOEXEC != 0 {
        return Err(EINVAL);
    }
    sys_dup2(oldfd, newfd)
}

fn sys_pipe2(fds: u64, flags: u64) -> Result<i64, i64> {
    if flags & !O_CLOEXEC != 0 {
        return Err(EINVAL);
    }
    let (read_fd, write_fd) =
        process::with_context(|context| context.pipe().map(|pair| (pair.0 as i32, pair.1 as i32)))??
            ;
    let mut encoded = [0u8; 8];
    encoded[0..4].copy_from_slice(&read_fd.to_le_bytes());
    encoded[4..8].copy_from_slice(&write_fd.to_le_bytes());
    uaccess::copy_to_user(fds, &encoded)?;
    Ok(0)
}

fn sys_chdir(path: u64) -> Result<i64, i64> {
    let path = uaccess::read_path(path)?;
    process::with_context(|context| context.chdir(path.as_str()).map(|_| 0))?
}

fn sys_jail(path: u64) -> Result<i64, i64> {
    let path = uaccess::read_path(path)?;
    process::with_context(|context| context.jail(path.as_str()).map(|_| 0))?
}

/// Default sane-mode termios for the single system console: canonical
/// input with echo, ICRNL/IXON/OPOST, CS8+CREAD at a B38400-shaped cflag,
/// and the usual control characters (cc[] starts at offset 17, after the
/// unused c_line byte at 16).
const fn termios_default() -> [u8; 36] {
    let mut termios = [0u8; 36];
    termios[1] = 0x05; // c_iflag = ICRNL|IXON (0x0500)
    termios[4] = 0x01; // c_oflag = OPOST
    termios[8] = 0xBD; // c_cflag = CS8|CREAD|B38400-ish (0x0030_00BD)
    termios[10] = 0x30;
    termios[12] = 0x1B; // c_lflag = ISIG|ICANON|ECHO|ECHOE (0x801B with IEXTEN)
    termios[13] = 0x80;
    termios[17] = 3; // VINTR
    termios[18] = 28; // VQUIT
    termios[19] = 127; // VERASE
    termios[20] = 21; // VKILL
    termios[21] = 4; // VEOF
    termios[23] = 1; // VMIN
    termios
}

/// The one console's live termios settings.  There is exactly one terminal
/// device in ZoldOS today, so the settings are machine-global rather than
/// per-fd; `sys_read` honours ICANON/ECHO for stdin (see there).
static TERMIOS: crate::sync::SpinLock<[u8; 36]> =
    crate::sync::SpinLock::new(termios_default());

fn termios_snapshot() -> [u8; 36] {
    *TERMIOS.lock()
}

fn termios_lflag() -> u32 {
    let termios = termios_snapshot();
    u32::from_le_bytes([termios[12], termios[13], termios[14], termios[15]])
}

fn sys_chmod(path: u64, mode: u64) -> Result<i64, i64> {
    let path = uaccess::read_path(path)?;
    process::with_context(|context| {
        context.chmod_path(path.as_str(), mode as u32).map(|_| 0)
    })?
}

fn sys_fchmod(fd: u64, mode: u64) -> Result<i64, i64> {
    process::with_context(|context| context.fchmod(fd, mode as u32).map(|_| 0))?
}

/// Interpret a uid/gid register: `u32::MAX` is the `-1` "leave unchanged"
/// sentinel used by the `set*re*`/`setres*` calls; anything else is an id.
fn id_arg(register: u64) -> i64 {
    let id = register as u32;
    if id == u32::MAX {
        -1
    } else {
        id as i64
    }
}

fn sys_getuid() -> Result<i64, i64> {
    process::with_context(|context| Ok(context.ids().0 as i64))?
}

fn sys_geteuid() -> Result<i64, i64> {
    process::with_context(|context| Ok(context.ids().1 as i64))?
}

fn sys_getgid() -> Result<i64, i64> {
    process::with_context(|context| Ok(context.ids().2 as i64))?
}

fn sys_getegid() -> Result<i64, i64> {
    process::with_context(|context| Ok(context.ids().3 as i64))?
}

fn sys_setuid(uid: u64) -> Result<i64, i64> {
    process::with_context(|context| context.setuid(uid as u32).map(|_| 0))?
}

fn sys_setgid(gid: u64) -> Result<i64, i64> {
    process::with_context(|context| context.setgid(gid as u32).map(|_| 0))?
}

fn sys_setreuid(ruid: u64, euid: u64) -> Result<i64, i64> {
    process::with_context(|context| context.setreuid(id_arg(ruid), id_arg(euid)).map(|_| 0))?
}

fn sys_setregid(rgid: u64, egid: u64) -> Result<i64, i64> {
    process::with_context(|context| context.setregid(id_arg(rgid), id_arg(egid)).map(|_| 0))?
}

fn sys_setresuid(ruid: u64, euid: u64, suid: u64) -> Result<i64, i64> {
    process::with_context(|context| {
        context
            .setresuid(id_arg(ruid), id_arg(euid), id_arg(suid))
            .map(|_| 0)
    })?
}

fn sys_setresgid(rgid: u64, egid: u64, sgid: u64) -> Result<i64, i64> {
    process::with_context(|context| {
        context
            .setresgid(id_arg(rgid), id_arg(egid), id_arg(sgid))
            .map(|_| 0)
    })?
}

fn sys_getgroups(size: u64, list: u64) -> Result<i64, i64> {
    let groups =
        process::with_context(|context| Ok::<alloc::vec::Vec<u32>, i64>(context.supplementary_groups().to_vec()))??;
    if list == 0 {
        return Ok(groups.len() as i64);
    }
    if (size as usize) < groups.len() {
        return Err(EINVAL);
    }
    let mut bytes = [0u8; 32 * 4];
    let count = groups.len().min(32);
    for (index, gid) in groups[..count].iter().enumerate() {
        bytes[index * 4..index * 4 + 4].copy_from_slice(&gid.to_le_bytes());
    }
    uaccess::copy_to_user(list, &bytes[..count * 4])?;
    Ok(count as i64)
}

fn sys_setgroups(size: u64, list: u64) -> Result<i64, i64> {
    if size > 32 {
        return Err(EINVAL);
    }
    let mut bytes = [0u8; 32 * 4];
    if size > 0 {
        uaccess::copy_from_user(&mut bytes[..size as usize * 4], list)?;
    }
    let mut groups = [0u32; 32];
    for index in 0..size as usize {
        groups[index] = u32::from_le_bytes([
            bytes[index * 4],
            bytes[index * 4 + 1],
            bytes[index * 4 + 2],
            bytes[index * 4 + 3],
        ]);
    }
    process::with_context(|context| context.setgroups(&groups[..size as usize]).map(|_| 0))?
}

fn sys_chown(path: u64, uid: u64, gid: u64) -> Result<i64, i64> {
    let path = uaccess::read_path(path)?;
    process::with_context(|context| {
        context
            .chown_path(path.as_str(), id_arg(uid), id_arg(gid))
            .map(|_| 0)
    })?
}

fn sys_fchown(fd: u64, uid: u64, gid: u64) -> Result<i64, i64> {
    process::with_context(|context| {
        context.fchown(fd, id_arg(uid), id_arg(gid)).map(|_| 0)
    })?
}

fn sys_statfs(path: u64, buffer: u64) -> Result<i64, i64> {
    let path = uaccess::read_path(path)?;
    let mut statfs = [0u8; STATFS_SIZE];
    process::with_context(|context| context.statfs_path(path.as_str(), &mut statfs))??;
    uaccess::copy_to_user(buffer, &statfs)?;
    Ok(0)
}

fn sys_fstatfs(fd: u64, buffer: u64) -> Result<i64, i64> {
    let mut statfs = [0u8; STATFS_SIZE];
    process::with_context(|context| context.statfs_fd(fd, &mut statfs))??;
    uaccess::copy_to_user(buffer, &statfs)?;
    Ok(0)
}

fn sys_ioctl(fd: u64, request: u64, argument: u64) -> Result<i64, i64> {
    process::with_context(|context| context.fd_kind(fd))??;
    match request {
        TCGETS => {
            let termios = termios_snapshot();
            uaccess::copy_to_user(argument, &termios)?;
            Ok(0)
        }
        TCSETS | TCSETSW | TCSETSF => {
            let mut termios = [0u8; 36];
            uaccess::copy_from_user(&mut termios, argument)?;
            *TERMIOS.lock() = termios;
            Ok(0)
        }
        TIOCGWINSZ => {
            let size = [24u16, 80u16, 0u16, 0u16];
            let mut encoded = [0u8; 8];
            encoded[0..2].copy_from_slice(&size[0].to_le_bytes());
            encoded[2..4].copy_from_slice(&size[1].to_le_bytes());
            uaccess::copy_to_user(argument, &encoded)?;
            Ok(0)
        }
        _ => Err(ENOTTY),
    }
}

fn sys_poll(fds: u64, count: u64, timeout_ms: i64) -> Result<i64, i64> {
    if count > 64 {
        return Err(EINVAL);
    }
    let mut entries: Vec<PollFd> = Vec::with_capacity(count as usize);
    for index in 0..count {
        entries.push(uaccess::read_user(user_add(fds, index * 8)?)?);
    }

    let compute = |entries: &mut [PollFd]| -> i64 {
        let mut ready = 0i64;
        for entry in entries.iter_mut() {
            entry.revents = if entry.fd < 0 {
                0
            } else {
                process::with_context(|context| {
                    Ok::<_, i64>(context.poll_revents(entry.fd as u64, entry.events))
                })
                .and_then(|result| result)
                .unwrap_or(POLLERR)
            };
            if entry.revents != 0 {
                ready += 1;
            }
        }
        ready
    };

    let mut ready = compute(&mut entries);
    if ready == 0 && timeout_ms != 0 {
        let remaining_ms = if timeout_ms > 0 {
            timeout_ms
        } else {
            i64::MAX
        };
        let mut slept = 0i64;
        loop {
            let slice = 10i64.min(remaining_ms.saturating_sub(slept).max(1));
            clobber_interrupts(|| pit::sleep_ms(slice as u64));
            slept += slice;
            ready = compute(&mut entries);
            if ready > 0 || slept >= remaining_ms {
                break;
            }
        }
    }

    for (index, entry) in entries.iter().enumerate() {
        uaccess::write_user(user_add(fds, index as u64 * 8)?, entry)?;
    }
    Ok(ready)
}

fn read_ptr_array(pointer: u64) -> Result<Vec<alloc::string::String>, i64> {
    let mut values = Vec::new();
    if pointer == 0 {
        return Ok(values);
    }
    for index in 0..64u64 {
        let slot: u64 = uaccess::read_user(user_add(pointer, index * 8)?)?;
        if slot == 0 {
            return Ok(values);
        }
        values.push(uaccess::read_path(slot)?);
    }
    Err(E2BIG)
}

fn sys_execve(path: u64, argv: u64, envp: u64) -> Result<i64, i64> {
    let path = uaccess::read_path(path)?;
    let mut argv = read_ptr_array(argv)?;
    if argv.is_empty() {
        argv.push(path.clone());
    }
    let envp = read_ptr_array(envp)?;
    process::validate_exec(path.as_str())?;
    process::request_exec(path, argv, envp)
}

fn sys_wait4(pid: i64, status_ptr: u64, _options: u64) -> Result<i64, i64> {
    let me = process::current_pid();
    // If the current process has no live children, there is nothing to wait
    // for: return ECHILD instead of blocking forever.
    if !process::has_live_children(me) {
        return Err(ECHILD);
    }
    loop {
        let Some((child_pid, status)) =
            process::with_context(|context| Ok::<_, i64>(context.take_wait()))
                .and_then(|result| result)?
        else {
            // No child has exited yet.  Wait for an interrupt (timer tick or
            // signal).  If a signal arrived, return EINTR so the caller can
            // handle it.
            if process::wait_for_interrupt_or_signal() {
                return Err(EINTR);
            }
            continue;
        };
        if pid != -1 && pid != child_pid as i64 {
            return Err(ECHILD);
        }
        if status_ptr != 0 {
            let word = ((status & 0xFF) << 8) as i32;
            uaccess::write_user(status_ptr, &word)?;
        }
        return Ok(child_pid as i64);
    }
}

fn sys_fcntl(fd: u64, command: u64, _argument: u64) -> Result<i64, i64> {
    let valid = fd <= 2
        || process::with_context(|context| Ok::<bool, i64>(context.has_fd(fd)))
            .ok()
            .and_then(|result| result.ok())
            .unwrap_or(false);
    if !valid {
        return Err(EBADF);
    }
    match command {
        1 => Ok(0),              // F_GETFD
        2 => Ok(0),              // F_SETFD
        3 => Ok(O_RDONLY as i64), // F_GETFL
        4 => Ok(0),              // F_SETFL
        _ => Err(EINVAL),
    }
}

fn sys_futex(
    address: u64,
    operation: u64,
    value: u64,
    _timeout: u64,
    _address2: u64,
    _value3: u64,
) -> Result<i64, i64> {
    let command = operation & 0x7F;
    match command {
        // FUTEX_WAIT / WAIT_BITSET: this kernel is single-threaded.  Report a
        // spurious wake-up instead of blocking forever.
        0 | 9 => {
            let current: u32 = uaccess::read_user(address)?;
            if current != value as u32 {
                Err(EAGAIN)
            } else {
                Ok(0)
            }
        }
        // FUTEX_WAKE / REQUEUE / etc. have nothing to wake.
        1 | 3 | 4 | 5 | 6 | 10 | 11 | 12 => Ok(0),
        _ => Err(ENOSYS),
    }
}

fn sys_getrandom(buffer: u64, count: u64, flags: u64) -> Result<i64, i64> {
    // Only GRND_NONBLOCK is meaningful without a blocking entropy source.
    if flags & !1 != 0 {
        return Err(EINVAL);
    }
    let mut state = unsafe { core::arch::x86_64::_rdtsc() }
        ^ pit::ticks().rotate_left(17)
        ^ buffer.rotate_left(7)
        ^ count;
    let mut chunk = [0u8; 256];
    let mut done = 0u64;
    while done < count {
        let amount = ((count - done) as usize).min(chunk.len());
        for byte in &mut chunk[..amount] {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = state as u8;
        }
        uaccess::copy_to_user(user_add(buffer, done)?, &chunk[..amount])?;
        done += amount as u64;
    }
    Ok(count as i64)
}

/// Linux reboot(2).  Requires both magic numbers, CAP_SYS_BOOT (root here),
/// and a recognised command: restart, halt or power-off.
fn sys_reboot(magic1: u64, magic2: u64, command: u64) -> Result<i64, i64> {
    if magic1 != LINUX_REBOOT_MAGIC1 || magic2 != LINUX_REBOOT_MAGIC2 {
        return Err(EINVAL);
    }
    // Only privileged (uid 0) processes may reboot/halt/power-off.
    let (ruid, euid, _rgid, _egid) =
        process::with_context(|context| Ok::<_, i64>(context.ids()))??;
    let _ = ruid;
    if euid != 0 {
        return Err(EPERM);
    }
    match command {
        LINUX_REBOOT_CMD_RESTART => crate::arch::x86_64::reboot(),
        LINUX_REBOOT_CMD_HALT => crate::arch::x86_64::halt_forever(),
        LINUX_REBOOT_CMD_POWER_OFF => crate::arch::x86_64::poweroff(),
        _ => Err(EINVAL),
    }
}
