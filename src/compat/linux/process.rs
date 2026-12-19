//! Native user-process loader and address-space bookkeeping.
//!
//! A process is loaded from the embedded initramfs, mapped with `PTE_USER`,
//! entered with `iretq`, and runs until it invokes `exit`/`exit_group`.
//!
//! The kernel is still single-core and cooperative, but the loader now
//! supports a small process stack so shells can use `fork`/`execve`/`wait4`:
//! `fork` suspends the parent (pages unmapped, frames kept), runs the child
//! on copied pages at the fork return point, then restores the parent with
//! `wait4` status pending.  `execve` replaces the current image in place and
//! preserves the fd table, cwd and jail root.  Open file descriptions and
//! pipes live in a shared table so `dup`/`dup2` and forked children observe
//! the same offsets, as POSIX requires.

use super::abi::*;
use super::abi::{sig_mask, SigAction};
use super::elf::{self, ElfError, ElfImage};
use crate::arch::x86_64::paging::{
    self, PageTableError, PTE_NO_EXECUTE, PTE_PRESENT, PTE_USER, PTE_WRITABLE,
};
use crate::arch::x86_64::{enter_user_mode, enter_user_regs, exit_user_mode, gdt, UserRegs};
use crate::boot::phys_to_virt;
use crate::drivers::{ahci, ata, pit};
use crate::fs::{initramfs, root};
use crate::fs::block::{AhciDisk, AtaDisk, BlockDevice, PartitionDevice};
use crate::fs::ufs2::Ufs;
use crate::interrupts::InterruptFrame;
use crate::memory;
use crate::memory::frame::PhysFrame;
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub const USER_STACK_TOP: u64 = 0x0000_0000_7FFF_0000;
pub const USER_STACK_SIZE: u64 = 256 * 1024;
pub const USER_PHDR_BASE: u64 = 0x0000_0000_003F_0000;
pub const USER_HEAP_BASE: u64 = 0x0000_0000_0100_0000;
pub const USER_MMAP_BASE: u64 = 0x0000_0000_0200_0000;
pub const USER_MMAP_LIMIT: u64 = 0x0000_0000_7000_0000;

const STACK_BOTTOM: u64 = USER_STACK_TOP - USER_STACK_SIZE;
/// Pipes buffer in the kernel heap because producer and consumer never run
/// concurrently under the current synchronous loader.  The capacity must
/// therefore exceed the largest producer that a non-reading consumer may
/// abandon (for example `cat /bin/ksh | true`).
const PIPE_CAPACITY: usize = 1024 * 1024;
/// Frames left untouched by `mmap` for page tables, heap growth and the next
/// process image.
const MMAP_FRAME_RESERVE: u64 = 256;
const MAX_FORK_DEPTH: u32 = 8;
/// File-access bitmask used by the credential checks (matches the low
/// permission bits of a mode: read/write/execute).
pub const PERM_EXEC: u32 = 1;
pub const PERM_WRITE: u32 = 2;
pub const PERM_READ: u32 = 4;
/// Exit code used to hand control back to the loader loop after fork/exec.
const LOADER_SENTINEL: i32 = -1_000_000_000;

/// Lifecycle state of a user process.
///
/// * `Ready` — eligible to run; waiting for the scheduler to pick it.
/// * `Running` — currently executing in ring 3 (only one at a time).
/// * `Blocked` — waiting on an event (pipe, wait4, …); not eligible to run.
/// * `Zombie` — terminated; its exit status is pending collection by its parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessState {
    Ready,
    Running,
    Blocked,
    Zombie,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessError {
    NotFound,
    Elf(ElfError),
    OutOfMemory,
    Map(PageTableError),
    StackOverflow,
    InvalidExecutable,
    Internal,
}

impl From<ElfError> for ProcessError {
    fn from(value: ElfError) -> Self {
        Self::Elf(value)
    }
}

impl From<PageTableError> for ProcessError {
    fn from(value: PageTableError) -> Self {
        Self::Map(value)
    }
}

impl From<ProcessError> for i64 {
    fn from(value: ProcessError) -> Self {
        match value {
            ProcessError::NotFound => ESRCH,
            ProcessError::Elf(_) => ENOEXEC,
            ProcessError::OutOfMemory => ENOMEM,
            ProcessError::Map(_) => EFAULT,
            ProcessError::StackOverflow => ENOMEM,
            ProcessError::InvalidExecutable => ENOEXEC,
            ProcessError::Internal => EFAULT,
        }
    }
}

// ---------------------------------------------------------------------------
// Shared open-file descriptions and pipes
// ---------------------------------------------------------------------------

/// A whole-disk block device behind a ring-3 fd.  `/dev/hda|hdb` map to
/// the legacy IDE drives; `/dev/sda`..`/dev/sdf` map to AHCI ports in
/// order.  Both backends are sector-aligned (512-byte) byte streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockDev {
    Ide(ata::AtaDrive),
    Sata(usize),
}

impl BlockDev {
    fn sectors(&self) -> Option<u64> {
        match self {
            BlockDev::Ide(drive) => ata::info(*drive).map(|i| i.sectors),
            BlockDev::Sata(port) => ahci::info(*port).map(|i| i.sectors),
        }
    }

    fn read(&self, byte_pos: u64, buffer: &mut [u8]) -> bool {
        match self {
            BlockDev::Ide(drive) => ata::read_sectors(*drive, byte_pos, buffer),
            BlockDev::Sata(port) => ahci::read_sectors(*port, byte_pos, buffer),
        }
    }

    fn write(&self, byte_pos: u64, buffer: &[u8]) -> bool {
        match self {
            BlockDev::Ide(drive) => ata::write_sectors(*drive, byte_pos, buffer),
            BlockDev::Sata(port) => ahci::write_sectors(*port, byte_pos, buffer),
        }
    }

    /// Linux-style major/minor for stat: IDE 3.x, SCSI/SATA 8.x.
    fn rdev(&self) -> u64 {
        match self {
            BlockDev::Ide(ata::AtaDrive::Master) => (3 << 8) | 0,
            BlockDev::Ide(ata::AtaDrive::Slave) => (3 << 8) | 64,
            BlockDev::Sata(port) => (8 << 8) | ((*port as u64) * 16),
        }
    }

    /// Convert this block drive into a `Box<dyn BlockDevice>` so the UFS2
    /// formatter can format and seed a partition on it.
    fn as_block_device(self) -> Option<Box<dyn BlockDevice>> {
        match self {
            BlockDev::Sata(port) => Some(Box::new(AhciDisk::new(port))),
            BlockDev::Ide(drive) => Some(Box::new(AtaDisk::new(drive))),
        }
    }
}

/// Format a partition on a block-device fd as UFS2 and seed it from the
/// initramfs already in memory.  Arguments: `fd`, `offset_lba`, `num_sectors`.
pub fn sys_ufs2_format(fd: u64, offset_lba: u64, num_sectors: u64) -> Result<i64, i64> {
    with_context(|context| {
        let id = context.fd_desc(fd)?;
        let drive = {
            let tables = TABLES.lock();
            match &tables.descs[id].kind {
                DescKind::Block(drive) => *drive,
                _ => return Err(EBADF),
            }
        };
        let device = drive.as_block_device().ok_or(ENODEV)?;
        let part_device = Box::new(PartitionDevice::new(device, offset_lba, num_sectors));
        let mut fs = Ufs::on_device(part_device);
        fs.format().map_err(|_| EIO)?;
        let entries = initramfs::archive_entries();
        fs.seed(&entries).map_err(|_| EIO)?;
        Ok(0)
    })?
}

#[derive(Clone, Debug)]
enum DescKind {
    Stdin,
    Stdout,
    Stderr,
    File { path: String, is_dir: bool },
    /// Synthesized read-only `/proc` content, snapshotted at open time.
    ProcFile(Vec<u8>),
    PipeRead(usize),
    PipeWrite(usize),
    /// Raw disk serviced in-kernel (legacy IDE via the ATA PIO driver,
    /// SATA via AHCI).  Offsets must stay sector-aligned.
    Block(BlockDev),
    /// `/dev/null`: reads as EOF, writes are discarded.
    Null,
    /// `/dev/zero`: reads as infinite zeros, writes are discarded.
    Zero,
}

struct Desc {
    kind: DescKind,
    refs: usize,
    offset: usize,
    dir_index: usize,
}

struct Pipe {
    buffer: VecDeque<u8>,
}

struct Tables {
    descs: Vec<Desc>,
    pipes: Vec<Pipe>,
    /// Slots whose last fd was closed.  Reusing them keeps long-lived
    /// open/close loops from growing the tables without bound.
    free_descs: Vec<usize>,
    free_pipes: Vec<usize>,
}

impl Tables {
    fn new() -> Self {
        let mut tables = Self {
            descs: Vec::new(),
            pipes: Vec::new(),
            free_descs: Vec::new(),
            free_pipes: Vec::new(),
        };
        tables.descs.push(Desc {
            kind: DescKind::Stdin,
            refs: 1,
            offset: 0,
            dir_index: 0,
        });
        tables.descs.push(Desc {
            kind: DescKind::Stdout,
            refs: 1,
            offset: 0,
            dir_index: 0,
        });
        tables.descs.push(Desc {
            kind: DescKind::Stderr,
            refs: 1,
            offset: 0,
            dir_index: 0,
        });
        tables
    }

    fn desc_ref(&mut self, id: usize) {
        if let Some(desc) = self.descs.get_mut(id) {
            desc.refs += 1;
        }
    }

    /// Allocate a description slot, reusing a freed slot when possible.
    fn alloc_desc(&mut self, desc: Desc) -> usize {
        if let Some(id) = self.free_descs.pop() {
            self.descs[id] = desc;
            id
        } else {
            self.descs.push(desc);
            self.descs.len() - 1
        }
    }

    /// Allocate a pipe buffer slot, reusing a freed slot when possible.
    fn alloc_pipe(&mut self) -> usize {
        if let Some(pipe) = self.free_pipes.pop() {
            self.pipes[pipe].buffer.clear();
            pipe
        } else {
            self.pipes.push(Pipe {
                buffer: VecDeque::new(),
            });
            self.pipes.len() - 1
        }
    }

    fn desc_unref(&mut self, id: usize) {
        let Some(desc) = self.descs.get_mut(id) else {
            return;
        };
        if desc.refs == 0 {
            return;
        }
        desc.refs -= 1;
        if desc.refs > 0 {
            return;
        }
        // Last fd closed: release the slot and any owned heap data.
        let pipe = match &desc.kind {
            DescKind::PipeRead(pipe) | DescKind::PipeWrite(pipe) => Some(*pipe),
            _ => None,
        };
        desc.kind = DescKind::Stdin;
        desc.offset = 0;
        desc.dir_index = 0;
        self.free_descs.push(id);
        if let Some(pipe) = pipe {
            if !self.pipe_has_readers(pipe) && !self.pipe_has_writers(pipe) {
                if let Some(slot) = self.pipes.get_mut(pipe) {
                    slot.buffer = VecDeque::new();
                }
                self.free_pipes.push(pipe);
            }
        }
    }

    fn pipe_has_readers(&self, pipe: usize) -> bool {
        self.descs
            .iter()
            .any(|d| d.refs > 0 && matches!(d.kind, DescKind::PipeRead(p) if p == pipe))
    }

    fn pipe_has_writers(&self, pipe: usize) -> bool {
        self.descs
            .iter()
            .any(|d| d.refs > 0 && matches!(d.kind, DescKind::PipeWrite(p) if p == pipe))
    }
}

static TABLES: SpinLock<Tables> = SpinLock::new(Tables {
    descs: Vec::new(),
    pipes: Vec::new(),
    free_descs: Vec::new(),
    free_pipes: Vec::new(),
});
static CURRENT: SpinLock<Option<UserContext>> = SpinLock::new(None);
static PENDING: SpinLock<Option<Pending>> = SpinLock::new(None);
static NEXT_PID: AtomicU64 = AtomicU64::new(1);
static FORK_DEPTH: AtomicU32 = AtomicU32::new(0);

// ---------------------------------------------------------------------------
// /proc subset: live process registry + synthesized entries
// ---------------------------------------------------------------------------
//
// The Zold kernel is cooperative: at most one user context runs at a time
// and forked parents are suspended until their child exits.  The registry
// mirrors that reality — it holds every context that has been loaded and
// not yet exited, with the argv it was exec'd with.  `/proc/<pid>/status`
// reports the running context as R and every suspended parent as S.

#[derive(Clone)]
struct ProcInfo {
    pid: u64,
    ppid: u64,
    cmdline: Vec<String>,
}

static PROCS: SpinLock<Vec<ProcInfo>> = SpinLock::new(Vec::new());

/// Size of each process's private kernel stack (used as TSS.RSP0).
pub const KERNEL_STACK_SIZE: usize = 32 * 1024;

/// Allocate a private kernel stack for a process.  Returns the stack top
/// address (highest byte), suitable for programming into TSS.RSP0.
pub fn alloc_kernel_stack() -> Result<u64, ProcessError> {
    let pages = KERNEL_STACK_SIZE / PAGE_SIZE as usize;
    let mut first_phys: Option<u64> = None;
    let mut last_phys: Option<u64> = None;
    for _ in 0..pages {
        let frame = memory::allocate_frame().ok_or(ProcessError::OutOfMemory)?;
        let phys = frame.start_address();
        if first_phys.is_none() {
            first_phys = Some(phys);
        }
        last_phys = Some(phys);
        // SAFETY: freshly allocated frame, direct-mapped, exclusively ours.
        unsafe {
            core::ptr::write_bytes(phys_to_virt(phys) as *mut u8, 0, PAGE_SIZE as usize);
        }
    }
    // The stack grows down; the top is one page past the last allocated page.
    let top = last_phys.expect("at least one page") + PAGE_SIZE;
    // Keep the first page allocated so we can free the whole range later.
    let _ = first_phys;
    Ok(top)
}

/// Free a kernel stack previously allocated by `alloc_kernel_stack`.
pub fn free_kernel_stack(top: u64) {
    let pages = KERNEL_STACK_SIZE / PAGE_SIZE as usize;
    let mut phys = top - PAGE_SIZE;
    for _ in 0..pages {
        if let Some(frame) = memory::frame::PhysFrame::from_address(phys) {
            let _ = memory::deallocate_frame(frame);
        }
        phys = phys.checked_sub(PAGE_SIZE).expect("stack page alignment");
    }
}

/// Global process table: every live user process, indexed by insertion order.
/// PIDs are stable (never reused while the system runs) so a process's slot
/// can be found by linear scan on `pid`.
static PROCESS_TABLE: SpinLock<Vec<UserContext>> = SpinLock::new(Vec::new());

/// PID of the currently running process, or 0 if none.
static CURRENT_PID: AtomicU64 = AtomicU64::new(0);

/// Register a process in the global table.  The process must not already be
/// present (callers ensure uniqueness via `alloc_pid`).
fn proc_table_insert(ctx: UserContext) {
    PROCESS_TABLE.lock().push(ctx);
}

/// Remove a process from the global table by pid.
fn proc_table_remove(pid: u64) {
    PROCESS_TABLE.lock().retain(|ctx| ctx.pid != pid);
}

/// Find a process in the global table by pid.
fn proc_table_find(pid: u64) -> Option<UserContext> {
    PROCESS_TABLE.lock().iter().find(|ctx| ctx.pid == pid).cloned()
}

/// Update a process in the global table (state, regs, etc.).
fn proc_table_update<F>(pid: u64, f: F) -> Result<(), ProcessError>
where
    F: FnOnce(&mut UserContext),
{
    let mut table = PROCESS_TABLE.lock();
    table
        .iter_mut()
        .find(|ctx| ctx.pid == pid)
        .ok_or(ProcessError::NotFound)
        .map(|ctx| f(ctx))
}

/// Set the current running pid.
pub fn set_current_pid(pid: u64) {
    CURRENT_PID.store(pid, Ordering::SeqCst);
}

/// The pid of the currently running process, or 0 if none.
pub fn current_pid() -> u64 {
    CURRENT_PID.load(Ordering::SeqCst)
}

/// True when `pid` has at least one live (non-zombie) child in the process
/// table.  Used by `wait4` to decide whether blocking makes sense.
pub fn has_live_children(pid: u64) -> bool {
    PROCESS_TABLE
        .lock()
        .iter()
        .any(|ctx| ctx.ppid == pid && ctx.state != ProcessState::Zombie)
}

/// Choose the next `Ready` process in round-robin order after `after_pid`.
/// Returns `None` when no other process is ready to run.
fn pick_next(after_pid: u64) -> Option<UserContext> {
    let table = PROCESS_TABLE.lock();
    let len = table.len();
    if len == 0 {
        return None;
    }
    // Find the index of `after_pid` (if present) and scan forward wrapping
    // around, looking for the first Ready process that is not after_pid.
    let start = table.iter().position(|ctx| ctx.pid == after_pid).unwrap_or(0);
    for offset in 1..=len {
        let idx = (start + offset) % len;
        let ctx = &table[idx];
        if ctx.state == ProcessState::Ready && ctx.pid != after_pid {
            return Some(ctx.clone());
        }
    }
    None
}

/// Mark a process as Running and record it as the current CPU process.
fn mark_running(pid: u64) -> Result<(), ProcessError> {
    proc_table_update(pid, |ctx| {
        ctx.state = ProcessState::Running;
    })?;
    set_current_pid(pid);
    Ok(())
}

/// Mark a process as Ready (eligible to run, not currently executing).
fn mark_ready(pid: u64) -> Result<(), ProcessError> {
    proc_table_update(pid, |ctx| {
        ctx.state = ProcessState::Ready;
    })
}

/// Mark a process as Blocked (waiting on an event; not eligible to run).
fn mark_blocked(pid: u64) -> Result<(), ProcessError> {
    proc_table_update(pid, |ctx| {
        ctx.state = ProcessState::Blocked;
    })
}

/// Mark a process as Zombie (terminated, awaiting `wait4`).
fn mark_zombie(pid: u64) -> Result<(), ProcessError> {
    proc_table_update(pid, |ctx| {
        ctx.state = ProcessState::Zombie;
    })
}

/// Save the current user-mode register state from `frame` into the running
/// process's context, then select the next Ready process and copy its saved
/// registers into `frame`.  The `iretq` at the end of the interrupt/syscall
/// stub then resumes the next process.
///
/// Returns `true` when a context switch was performed (the caller should not
/// touch `frame` after this), `false` when there is no other process to run
/// (the current process keeps running).
pub fn cooperative_yield(frame: &mut InterruptFrame) -> bool {
    let me = current_pid();
    if me == 0 {
        return false;
    }

    // Save the current process's user registers into its context and mark it
    // Ready so it can be scheduled again later.
    let my_regs = regs_from_frame(frame);
    if let Err(_) = proc_table_update(me, |ctx| {
        ctx.saved_regs = Some(my_regs);
        ctx.state = ProcessState::Ready;
    }) {
        return false;
    }

    // Pick the next process to run.
    let next = match pick_next(me) {
        Some(n) => n,
        None => {
            // No other ready process: keep running, restore state to Running.
            let _ = proc_table_update(me, |ctx| {
                ctx.state = ProcessState::Running;
                ctx.saved_regs = Some(my_regs);
            });
            return false;
        }
    };

    let next_pid = next.pid;

    // Mark the next process Running.
    let _ = mark_running(next_pid);

    // Restore the next process's saved registers into the frame so `iretq`
    // resumes it.  A freshly forked child has no saved regs yet; the frame
    // already holds its entry state (set up by `fork_child`/`enter_user_regs`).
    if let Some(saved) = next.saved_regs {
        frame.rip = saved.rip;
        frame.rsp = saved.rsp;
        frame.rax = saved.rax;
        frame.rbx = saved.rbx;
        frame.rcx = saved.rcx;
        frame.rdx = saved.rdx;
        frame.rsi = saved.rsi;
        frame.rdi = saved.rdi;
        frame.rbp = saved.rbp;
        frame.r8 = saved.r8;
        frame.r9 = saved.r9;
        frame.r10 = saved.r10;
        frame.r11 = saved.r11;
        frame.r12 = saved.r12;
        frame.r13 = saved.r13;
        frame.r14 = saved.r14;
        frame.r15 = saved.r15;
        // RFLAGS/CS/SS/CPL come from the frame as set up by iretq; we keep the
        // existing user CS/RFLAGS from the current frame to remain at CPL3.
    }

    // Switch address space, kernel stack (TSS.RSP0) and FS base before iretq.
    paging::write_cr3(next.pml4_phys);
    gdt::set_kernel_stack(next.kernel_stack_top);
    super::set_fs_base(next.fs_base);

    // Deliver any pending, unblocked signal before returning to user mode for
    // the next process.  This ensures signals sent while a process was not
    // running are handled promptly after preemption, not deferred until its
    // next syscall.
    let _ = deliver_pending_signals(frame);

    true
}

/// Suspend the currently running process and switch to the next Ready one.
/// Called from a syscall handler when the current process voluntarily yields
/// (e.g. `sched_yield`, blocking pipe read, ...).  Returns `true` if a switch
/// occurred.
pub fn sys_yield(frame: &mut InterruptFrame) -> bool {
    cooperative_yield(frame)
}

/// Timer tick handler: preemptively switch away from the current process if
/// another Ready process exists.  Called from the LAPIC timer interrupt.
pub fn timer_tick(frame: &mut InterruptFrame) -> bool {
    cooperative_yield(frame)
}

/// True when the current process has a pending, unblocked signal.  Used by
/// blocking syscalls (pipe read/write, ...) to return EINTR instead of
/// waiting forever when a signal arrives.
pub fn has_pending_signal() -> bool {
    let me = current_pid();
    if me == 0 {
        return false;
    }
    let ctx = match proc_table_find(me) {
        Some(c) => c,
        None => return false,
    };
    let pending = ctx.sig_pending & !ctx.sig_mask;
    pending != 0
}

/// `wait_for_interrupt_or_signal`: sti/hlt/cli then report whether a signal
/// is pending for the current process.  Blocking syscalls use this to wake
/// up and return EINTR when a signal arrives.
pub fn wait_for_interrupt_or_signal() -> bool {
    unsafe {
        core::arch::asm!("sti; hlt; cli", options(nomem, nostack, preserves_flags));
    }
    has_pending_signal()
}

/// `clone(flags, stack, ptid, ctid, tls)`: create a new process that shares
/// parts of the parent's execution context according to `flags`.  On success,
/// the child starts with `rax = 0`; the parent gets the child's pid in `rax`.
/// Errors are returned to the parent as negative errno.
pub fn sys_clone(
    frame: &mut InterruptFrame,
    flags: u64,
    stack: u64,
    ptid: u64,
    ctid: u64,
    tls: u64,
) -> Result<i64, i64> {
    let _ = tls; // TLS not yet supported; stored for future use.

    let me = current_pid();
    if me == 0 {
        return Err(ESRCH);
    }

    let mut parent = match proc_table_find(me) {
        Some(c) => c,
        None => return Err(ESRCH),
    };

    let child_pid = alloc_pid();

    // Copy the parent's pages (copy-on-write is not yet implemented; we copy
    // the frames like fork).
    let child_pages = {
        let mut copied: Vec<PageRec> = Vec::with_capacity(parent.pages.len());
        for rec in &parent.pages {
            let frame_alloc = memory::allocate_frame().ok_or(ENOMEM)?;
            let phys = frame_alloc.start_address();
            // SAFETY: both frames are direct-mapped.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    phys_to_virt(rec.phys) as *const u8,
                    phys_to_virt(phys) as *mut u8,
                    PAGE_SIZE as usize,
                );
            }
            copied.push(PageRec {
                virt: rec.virt,
                phys,
                flags: rec.flags,
                mapped: false,
            });
        }
        copied
    };

    let mut child = parent.fork_child(child_pages, child_pid)?;

    // Inherit thread-group sharing per clone flags.
    let share_vm = flags & CLONE_VM != 0;
    let share_fs = flags & CLONE_FS != 0;
    let share_files = flags & CLONE_FILES != 0;
    let share_sighand = flags & CLONE_SIGHAND != 0;
    let share_thread = flags & CLONE_THREAD != 0;
    let _ = share_vm; // VM sharing not yet distinguished from copy.
    if !share_fs {
        child.cwd = parent.cwd.clone();
        child.root = parent.root.clone();
    }
    if !share_files {
        child.fds = parent.fds.clone();
    }
    if !share_sighand {
        child.sig_mask = parent.sig_mask;
        child.sig_pending = parent.sig_pending;
        child.sig_actions = parent.sig_actions;
    }
    // Threads in the same group share the leader's tgid; exit_group
    // terminates the whole group.
    if share_thread {
        child.tgid = parent.tgid;
    }

    // Set up the child's initial registers: it starts at the same instruction
    // pointer as the parent but with rax = 0 (child sees 0 from clone).
    let mut child_regs = regs_from_frame(frame);
    child_regs.rax = 0;
    child_regs.rip = frame.rip;
    if stack != 0 {
        child_regs.rsp = stack;
    }
    child.saved_regs = Some(child_regs);

    // Set parent tid in the parent (if requested) before returning.
    if ptid != 0 {
        let _ = write_u64_user(ptid, child_pid);
    }
    // Set child tid in the child (if requested).
    if ctid != 0 {
        let _ = write_u64_user(ctid, child_pid);
    }

    child.state = ProcessState::Ready;
    proc_table_insert(child.clone());
    proc_register(child_pid, me, parent_cmdline(&parent));

    // Return child pid to the parent.
    Ok(child_pid as i64)
}

/// `exit_group(status)`: terminate all threads in the current thread group
/// with `status`.  Since the kernel is currently single-threaded per process,
/// this is equivalent to `exit(status)` but exits all related processes.
pub fn sys_exit_group(status: i32) -> ! {
    let me = current_pid();
    if me != 0 {
        // Determine the thread group id of the calling process.
        let tgid = {
            let table = PROCESS_TABLE.lock();
            table.iter().find(|ctx| ctx.pid == me).map(|ctx| ctx.tgid)
        };
        // Mark every process in the same thread group as Zombie so that
        // exit_group terminates the whole group, not just the caller.
        if let Some(tgid) = tgid {
            let victims: Vec<u64> = {
                let table = PROCESS_TABLE.lock();
                table
                    .iter()
                    .filter(|ctx| ctx.tgid == tgid)
                    .map(|ctx| ctx.pid)
                    .collect()
            };
            for pid in victims {
                let _ = proc_table_update(pid, |ctx| {
                    ctx.state = ProcessState::Zombie;
                    ctx.saved_regs = None;
                });
                // Wake any parent blocked in wait4 for this child.
                if let Some(parent_pid) = {
                    let table = PROCESS_TABLE.lock();
                    table.iter().find(|ctx| ctx.pid == pid).map(|ctx| ctx.ppid)
                } {
                    let _ = proc_table_update(parent_pid, |parent| {
                        if parent.pending_wait.is_none() {
                            parent.pending_wait = Some((pid, status));
                        }
                    });
                }
            }
        }
    }
    // SAFETY: called only from the syscall dispatcher for an active process.
    unsafe { crate::arch::x86_64::exit_user_mode(status) }
}

/// Return the cmdline of the parent process for /proc registration.
fn parent_cmdline(parent: &UserContext) -> Vec<String> {
    PROCS.lock()
        .iter()
        .find(|entry| entry.pid == parent.pid)
        .map(|entry| entry.cmdline.clone())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Signals
// ---------------------------------------------------------------------------

/// Send signal `sig` to process `pid`.  Returns `Ok(())` when the target
/// exists, `Err(ESRCH)` otherwise.  `sig == 0` only checks existence.
pub fn sys_kill(pid: u64, sig: u64) -> Result<i64, i64> {
    if sig > SIG_MAX {
        return Err(EINVAL);
    }
    let target = {
        let table = PROCESS_TABLE.lock();
        table.iter().find(|ctx| ctx.pid == pid).map(|ctx| ctx.pid)
    };
    let Some(target_pid) = target else {
        return Err(ESRCH);
    };
    if sig == 0 {
        // Existence check only.
        return Ok(0);
    }
    // SIGKILL and SIGSTOP cannot be blocked or ignored; handle immediately.
    if sig == SIGKILL {
        proc_table_update(target_pid, |ctx| {
            ctx.state = ProcessState::Zombie;
            ctx.sig_pending |= sig_mask(sig);
            ctx.saved_regs = None;
        })?;
        return Ok(0);
    }
    if sig == SIGSTOP {
        proc_table_update(target_pid, |ctx| {
            ctx.state = ProcessState::Blocked;
            ctx.sig_pending |= sig_mask(sig);
        })?;
        return Ok(0);
    }
    // Deliver the signal and wake the target if it is blocked waiting on an
    // event (pipe read, wait4, ...).  It will become Ready and the signal
    // will be delivered on its next return to user mode.
    proc_table_update(target_pid, |ctx| {
        ctx.sig_pending |= sig_mask(sig);
        if ctx.state == ProcessState::Blocked {
            ctx.state = ProcessState::Ready;
        }
    })?;
    Ok(0)
}

/// `rt_sigaction(sig, act, oldact, sigsetsize)`: examine and change a signal
/// action.  `sigsetsize` must equal `core::mem::size_of::<u64>()` (8).
pub fn sys_rt_sigaction(
    sig: u64,
    act_ptr: u64,
    oldact_ptr: u64,
    sigsetsize: u64,
) -> Result<i64, i64> {
    if sig == 0 || sig > SIG_MAX {
        return Err(EINVAL);
    }
    if sig == SIGKILL || sig == SIGSTOP {
        return Err(EINVAL);
    }
    if sigsetsize != 8 {
        return Err(EINVAL);
    }

    let me = current_pid();
    let ctx = match proc_table_find(me) {
        Some(c) => c,
        None => return Err(ESRCH),
    };

    // Read old action if requested.
    if oldact_ptr != 0 {
        let old = ctx.sig_actions[sig as usize];
        // SAFETY: oldact_ptr is a user address supplied by the caller.
        write_u64_user(oldact_ptr, old.handler)?;
        write_u64_user(oldact_ptr + 8, old.flags)?;
        write_u64_user(oldact_ptr + 16, old.restorer)?;
        write_u64_user(oldact_ptr + 24, old.mask)?;
    }

    // Install new action if requested.
    if act_ptr != 0 {
        let new = SigAction {
            handler: read_u64_user(act_ptr)?,
            flags: read_u64_user(act_ptr + 8)?,
            restorer: read_u64_user(act_ptr + 16)?,
            mask: read_u64_user(act_ptr + 24)?,
        };
        proc_table_update(me, |c| {
            c.sig_actions[sig as usize] = new;
        })?;
    }
    Ok(0)
}

/// `rt_sigprocmask(how, set, oldset, sigsetsize)`: examine and change the
/// signal mask.  `how`: SIG_BLOCK=0, SIG_UNBLOCK=1, SIG_SETMASK=2.
pub fn sys_rt_sigprocmask(
    how: u64,
    set_ptr: u64,
    oldset_ptr: u64,
    sigsetsize: u64,
) -> Result<i64, i64> {
    if sigsetsize != 8 {
        return Err(EINVAL);
    }
    let me = current_pid();
    let ctx = match proc_table_find(me) {
        Some(c) => c,
        None => return Err(ESRCH),
    };

    if oldset_ptr != 0 {
        // SAFETY: oldset_ptr is a user address.
        write_u64_user(oldset_ptr, ctx.sig_mask)?;
    }

    if set_ptr != 0 {
        let new_set = read_u64_user(set_ptr)?;
        let mask = match how {
            0 => ctx.sig_mask | new_set,       // SIG_BLOCK
            1 => ctx.sig_mask & !new_set,      // SIG_UNBLOCK
            2 => new_set,                       // SIG_SETMASK
            _ => return Err(EINVAL),
        };
        // SIGKILL and SIGSTOP cannot be blocked.
        let mask = mask & !(sig_mask(SIGKILL) | sig_mask(SIGSTOP));
        proc_table_update(me, |c| {
            c.sig_mask = mask;
        })?;
    }
    Ok(0)
}

/// `sigaltstack(ss, old_ss)`: get/set the alternate signal stack for the
/// current process.  When an alternate stack is active and a signal is
/// delivered, the signal context is built on `ss_sp + ss_size` instead of the
/// regular user stack.
pub fn sys_sigaltstack(ss_ptr: u64, old_ss_ptr: u64) -> Result<i64, i64> {
    let me = current_pid();
    let ctx = match proc_table_find(me) {
        Some(c) => c,
        None => return Err(ESRCH),
    };

    // Return the current altstack if requested.
    if old_ss_ptr != 0 {
        let alt = ctx.sig_altstack;
        write_u64_user(old_ss_ptr, alt.ss_sp)?;
        write_u64_user(old_ss_ptr + 8, alt.ss_flags as u64)?;
        write_u64_user(old_ss_ptr + 16, alt.ss_size)?;
    }

    // Install the new altstack if requested.
    if ss_ptr != 0 {
        let ss = SigAltStack {
            ss_sp: read_u64_user(ss_ptr)?,
            ss_flags: read_u64_user(ss_ptr + 8)? as i32,
            ss_size: read_u64_user(ss_ptr + 16)?,
        };
        // Cannot modify the altstack while it is in use.
        if (ctx.sig_altstack.ss_flags & SS_ONSTACK as i32) != 0
            && (ss.ss_flags & SS_DISABLE as i32) == 0
        {
            return Err(EINVAL);
        }
        proc_table_update(me, |c| {
            c.sig_altstack = ss;
        })?;
    }
    Ok(0)
}

/// `rt_sigsuspend(mask, sigsetsize)`: temporarily replace the signal mask with
/// `mask` and block until an unblocked signal is delivered.  Returns `EINTR`
/// when a signal arrives; the signal handler runs on return to user mode
/// (via `deliver_pending_signals` in the syscall return path), and the
/// original mask is restored by `rt_sigreturn`.
pub fn sys_rt_sigsuspend(user_mask_ptr: u64, _sigsetsize: u64) -> Result<i64, i64> {
    let me = current_pid();
    if me == 0 {
        return Err(ESRCH);
    }
    // Read the new signal mask from user space.
    let new_mask = read_u64_user(user_mask_ptr)?;
    // SIGKILL and SIGSTOP cannot be blocked.
    let new_mask = new_mask & !(sig_mask(SIGKILL) | sig_mask(SIGSTOP));
    proc_table_update(me, |c| {
        c.sig_mask = new_mask;
    })?;
    // Block until an unblocked signal becomes pending.  Timer ticks interrupt
    // the hlt and we re-check pending signals each time.
    loop {
        if wait_for_interrupt_or_signal() {
            return Err(EINTR);
        }
    }
}

/// `sigpending(set)`: returns the set of pending signals for the calling
/// process, written to the `sigset_t` at `set_ptr`.
pub fn sys_sigpending(set_ptr: u64) -> Result<i64, i64> {
    let me = current_pid();
    if me == 0 {
        return Err(ESRCH);
    }
    let ctx = match proc_table_find(me) {
        Some(c) => c,
        None => return Err(ESRCH),
    };
    write_u64_user(set_ptr, ctx.sig_pending)?;
    Ok(0)
}

/// `rt_sigreturn()`: return from a signal handler.  Restores the register
/// state and signal mask saved on the user stack by the signal delivery path,
/// then resumes execution where it was interrupted.  Never returns to the
/// caller directly: execution continues via `iretq` with the restored frame.
pub fn sys_rt_sigreturn(frame: &mut InterruptFrame) -> ! {
    let me = current_pid();
    let _ = match proc_table_find(me) {
        Some(_) => {}
        None => unsafe { crate::arch::x86_64::exit_user_mode(1) },
    };
    let rsp = frame.rsp;
    // The signal context lives at the current user RSP.  Read it back.
    let saved_rip = read_u64_user(rsp).unwrap_or(0);
    let saved_rsp = read_u64_user(rsp + 8).unwrap_or(rsp);
    let _saved_rflags = read_u64_user(rsp + 16).unwrap_or(0);
    let saved_mask = read_u64_user(rsp + 24).unwrap_or(0);
    // Remaining callee-saved registers follow.
    let saved_regs = UserRegs {
        rip: saved_rip,
        rsp: saved_rsp,
        rax: read_u64_user(rsp + 32).unwrap_or(0),
        rbx: read_u64_user(rsp + 40).unwrap_or(0),
        rcx: read_u64_user(rsp + 48).unwrap_or(0),
        rdx: read_u64_user(rsp + 56).unwrap_or(0),
        rsi: read_u64_user(rsp + 64).unwrap_or(0),
        rdi: read_u64_user(rsp + 72).unwrap_or(0),
        rbp: read_u64_user(rsp + 80).unwrap_or(0),
        r8: read_u64_user(rsp + 88).unwrap_or(0),
        r9: read_u64_user(rsp + 96).unwrap_or(0),
        r10: read_u64_user(rsp + 104).unwrap_or(0),
        r11: read_u64_user(rsp + 112).unwrap_or(0),
        r12: read_u64_user(rsp + 120).unwrap_or(0),
        r13: read_u64_user(rsp + 128).unwrap_or(0),
        r14: read_u64_user(rsp + 136).unwrap_or(0),
        r15: read_u64_user(rsp + 144).unwrap_or(0),
    };
    // Restore signal mask.
    let _ = proc_table_update(me, |c| {
        c.sig_mask = saved_mask & !(sig_mask(SIGKILL) | sig_mask(SIGSTOP));
        c.saved_regs = Some(saved_regs);
    });

    // Restore registers into the frame and drop below the signal context on
    // the user stack, then `iretq` resumes the interrupted context.
    frame.rip = saved_regs.rip;
    frame.rsp = saved_regs.rsp;
    frame.rax = saved_regs.rax;
    frame.rbx = saved_regs.rbx;
    frame.rcx = saved_regs.rcx;
    frame.rdx = saved_regs.rdx;
    frame.rsi = saved_regs.rsi;
    frame.rdi = saved_regs.rdi;
    frame.rbp = saved_regs.rbp;
    frame.r8 = saved_regs.r8;
    frame.r9 = saved_regs.r9;
    frame.r10 = saved_regs.r10;
    frame.r11 = saved_regs.r11;
    frame.r12 = saved_regs.r12;
    frame.r13 = saved_regs.r13;
    frame.r14 = saved_regs.r14;
    frame.r15 = saved_regs.r15;
    // RFLAGS/CS/SS/CPL are restored from the frame itself by iretq.
    unsafe { crate::arch::x86_64::exit_user_mode(0) };
}

/// Deliver signal `sig` to the current process by rewriting `frame` to invoke
/// its signal handler, with a signal context built on the user stack.
/// Returns `true` when the signal was delivered (frame rewritten), `false`
/// when the signal has the default action or is ignored.
pub fn deliver_signal_to_user_frame(frame: &mut InterruptFrame, sig: u64) -> bool {
    let me = current_pid();
    if me == 0 {
        return false;
    }
    let ctx = match proc_table_find(me) {
        Some(c) => c,
        None => return false,
    };
    let action = ctx.sig_actions[sig as usize];

    // Default action: not delivered here (caller terminates the process).
    if action.handler == SIG_DFL {
        return false;
    }
    // Ignored: not delivered.
    if action.handler == SIG_IGN {
        return false;
    }

    // Build a signal context on the user stack: 160 bytes below RSP.
    let mut rsp = frame.rsp;
    rsp = rsp.checked_sub(160).expect("signal stack overflow");
    rsp &= !0xF;

    let cursor = rsp;
    let _ = write_u64_user(cursor, frame.rip);
    let _ = write_u64_user(cursor + 8, frame.rsp);
    let _ = write_u64_user(cursor + 16, frame.rflags);
    let _ = write_u64_user(cursor + 24, ctx.sig_mask);
    let _ = write_u64_user(cursor + 32, frame.rax);
    let _ = write_u64_user(cursor + 40, frame.rbx);
    let _ = write_u64_user(cursor + 48, frame.rcx);
    let _ = write_u64_user(cursor + 56, frame.rdx);
    let _ = write_u64_user(cursor + 64, frame.rsi);
    let _ = write_u64_user(cursor + 72, frame.rdi);
    let _ = write_u64_user(cursor + 80, frame.rbp);
    let _ = write_u64_user(cursor + 88, frame.r8);
    let _ = write_u64_user(cursor + 96, frame.r9);
    let _ = write_u64_user(cursor + 104, frame.r10);
    let _ = write_u64_user(cursor + 112, frame.r11);
    let _ = write_u64_user(cursor + 120, frame.r12);
    let _ = write_u64_user(cursor + 128, frame.r13);
    let _ = write_u64_user(cursor + 136, frame.r14);
    let _ = write_u64_user(cursor + 144, frame.r15);

    // Apply the handler's signal mask.
    let new_mask = ctx.sig_mask | action.mask | sig_mask(sig);
    let _ = proc_table_update(me, |c| {
        c.sig_mask = new_mask & !(sig_mask(SIGKILL) | sig_mask(SIGSTOP));
    });

    // Rewrite the frame to invoke the handler.
    frame.rsp = rsp;
    frame.rip = action.handler;
    frame.rdi = sig;
    frame.rsi = rsp;
    frame.rdx = 0;
    frame.rcx = 0;
    frame.r8 = 0;
    frame.r9 = 0;

    true
}

/// Read a u64 from user virtual address `virt` in the current process's
/// address space.
fn read_u64_user(virt: u64) -> Result<u64, i64> {
    let me = current_pid();
    let ctx = match proc_table_find(me) {
        Some(c) => c,
        None => return Err(ESRCH),
    };
    let phys = paging::translate_user_in(virt, ctx.pml4_phys).ok_or(EFAULT)?;
    // SAFETY: `phys` is a valid user frame, direct-mapped.
    let val = unsafe { core::ptr::read_volatile(phys_to_virt(phys) as *const u64) };
    Ok(val)
}

/// Write a u64 to user virtual address `virt` in the current process's
/// address space.
fn write_u64_user(virt: u64, val: u64) -> Result<(), i64> {
    let me = current_pid();
    let ctx = match proc_table_find(me) {
        Some(c) => c,
        None => return Err(ESRCH),
    };
    let phys = paging::translate_user_in(virt, ctx.pml4_phys).ok_or(EFAULT)?;
    // SAFETY: `phys` is a valid user frame, direct-mapped.
    unsafe { core::ptr::write_volatile(phys_to_virt(phys) as *mut u64, val) };
    Ok(())
}

/// Deliver one pending, unblocked signal to the current process by rewriting
/// `frame` to invoke its signal handler.  Returns `true` when a signal was
/// delivered (the caller should not modify `frame` further), `false` when no
/// signal is pending/deliverable.
pub fn deliver_pending_signals(frame: &mut InterruptFrame) -> bool {
    let me = current_pid();
    if me == 0 {
        return false;
    }
    let ctx = match proc_table_find(me) {
        Some(c) => c,
        None => return false,
    };
    let pending = ctx.sig_pending & !ctx.sig_mask;
    if pending == 0 {
        return false;
    }
    // Pick the lowest-numbered pending signal.
    let sig = (1..=SIG_MAX)
        .find(|&s| pending & sig_mask(s) != 0)
        .unwrap();
    let action = ctx.sig_actions[sig as usize];

    // SIGKILL/SIGSTOP with default action are handled elsewhere (sys_kill).
    // If the handler is SIG_IGN, drop the pending signal.
    if action.handler == SIG_IGN {
        let _ = proc_table_update(me, |c| {
            c.sig_pending &= !sig_mask(sig);
        });
        return false;
    }

    // Build a signal context on the user stack: 160 bytes below RSP.
    let mut rsp = frame.rsp;
    rsp = rsp.checked_sub(160).expect("signal stack overflow");
    rsp &= !0xF;

    // Write the signal context:
    //   [0]   saved rip
    //   [8]   saved rsp (after the signal context, i.e. original frame rsp)
    //   [16]  saved rflags
    //   [24]  saved sig_mask
    //   [32..] saved rax..r15
    let cursor = rsp;
    write_u64_user(cursor, frame.rip).ok();
    write_u64_user(cursor + 8, frame.rsp).ok(); // stack after signal context
    write_u64_user(cursor + 16, frame.rflags).ok();
    write_u64_user(cursor + 24, ctx.sig_mask).ok();
    write_u64_user(cursor + 32, frame.rax).ok();
    write_u64_user(cursor + 40, frame.rbx).ok();
    write_u64_user(cursor + 48, frame.rcx).ok();
    write_u64_user(cursor + 56, frame.rdx).ok();
    write_u64_user(cursor + 64, frame.rsi).ok();
    write_u64_user(cursor + 72, frame.rdi).ok();
    write_u64_user(cursor + 80, frame.rbp).ok();
    write_u64_user(cursor + 88, frame.r8).ok();
    write_u64_user(cursor + 96, frame.r9).ok();
    write_u64_user(cursor + 104, frame.r10).ok();
    write_u64_user(cursor + 112, frame.r11).ok();
    write_u64_user(cursor + 120, frame.r12).ok();
    write_u64_user(cursor + 128, frame.r13).ok();
    write_u64_user(cursor + 136, frame.r14).ok();
    write_u64_user(cursor + 144, frame.r15).ok();

    // Apply the handler's signal mask.
    let new_mask = ctx.sig_mask | action.mask | sig_mask(sig);
    let _ = proc_table_update(me, |c| {
        c.sig_pending &= !sig_mask(sig); // clear delivered signal
        c.sig_mask = new_mask & !(sig_mask(SIGKILL) | sig_mask(SIGSTOP));
    });

    // Rewrite the frame to invoke the handler.
    frame.rsp = rsp;
    frame.rip = action.handler;
    frame.rdi = sig; // first argument: signal number
    frame.rsi = rsp; // second argument: pointer to signal context (optional)
    frame.rdx = 0;
    frame.rcx = 0;
    frame.r8 = 0;
    frame.r9 = 0;

    true
}

fn proc_register(pid: u64, ppid: u64, cmdline: Vec<String>) {
    let mut procs = PROCS.lock();
    if let Some(entry) = procs.iter_mut().find(|entry| entry.pid == pid) {
        entry.ppid = ppid;
        entry.cmdline = cmdline;
    } else {
        procs.push(ProcInfo { pid, ppid, cmdline });
    }
}

fn proc_update(pid: u64, cmdline: Vec<String>) {
    if let Some(entry) = PROCS.lock().iter_mut().find(|entry| entry.pid == pid) {
        entry.cmdline = cmdline;
    }
}

fn proc_remove(pid: u64) {
    PROCS.lock().retain(|entry| entry.pid != pid);
}

fn proc_find(pid: u64) -> Option<ProcInfo> {
    PROCS.lock().iter().find(|entry| entry.pid == pid).cloned()
}

fn proc_snapshot() -> Vec<ProcInfo> {
    PROCS.lock().clone()
}

fn proc_name(cmdline: &[String]) -> String {
    let first = cmdline.first().map(|arg| arg.as_str()).unwrap_or("(unknown)");
    match first.rfind('/') {
        Some(index) => String::from(&first[index + 1..]),
        None => String::from(first),
    }
}

fn proc_status_content(info: &ProcInfo, running_pid: u64) -> Vec<u8> {
    let (state, word) = if info.pid == running_pid {
        ("R", "running")
    } else {
        ("S", "sleeping")
    };
    let mut text = String::new();
    let _ = write!(
        text,
        "Name:\t{}\nState:\t{} ({})\nPid:\t{}\nPPid:\t{}\nUid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\n",
        proc_name(&info.cmdline),
        state,
        word,
        info.pid,
        info.ppid
    );
    text.into_bytes()
}

fn proc_cmdline_content(info: &ProcInfo) -> Vec<u8> {
    let mut content = Vec::new();
    for arg in &info.cmdline {
        content.extend_from_slice(arg.as_bytes());
        content.push(0);
    }
    content
}

fn proc_root_entries(snapshot: &[ProcInfo]) -> Vec<(String, bool)> {
    let mut entries = Vec::with_capacity(snapshot.len() + 3);
    for info in snapshot {
        let mut pid = String::new();
        let _ = write!(pid, "{}", info.pid);
        entries.push((pid, true));
    }
    entries.push((String::from("self"), true));
    entries.push((String::from("uptime"), false));
    entries.push((String::from("meminfo"), false));
    entries
}

fn proc_uptime_content() -> Vec<u8> {
    let ms = pit::uptime_ms();
    let seconds = ms / 1000;
    let centis = (ms % 1000) / 10;
    let mut text = String::new();
    let _ = write!(text, "{seconds}.{centis:02} {seconds}.{centis:02}\n");
    text.into_bytes()
}

fn proc_meminfo_content() -> Vec<u8> {
    match memory::stats() {
        Some(stats) => {
            // Frame size is 4 KiB, so frames are already KiB units.
            let mut text = String::new();
            let _ = write!(
                text,
                "MemTotal:       {} kB\nMemFree:        {} kB\n",
                stats.total_frames * 4,
                stats.free_frames * 4
            );
            text.into_bytes()
        }
        None => Vec::new(),
    }
}

fn parse_proc_pid(text: &str) -> Option<u64> {
    if text.is_empty() {
        return None;
    }
    let mut pid = 0u64;
    for &byte in text.as_bytes() {
        if !byte.is_ascii_digit() {
            return None;
        }
        pid = pid.checked_mul(10)?.checked_add((byte - b'0') as u64)?;
    }
    Some(pid)
}

enum ProcNode {
    Dir,
    PidDir(u64),
    File(Vec<u8>),
}

/// Resolve an initramfs-relative path (`proc`, `proc/self/status`,
/// `proc/2/cmdline`, ...) against the synthetic `/proc` tree.  Ordinary
/// files that merely start with the letters `proc` do not match.
fn proc_resolve(resolved: &str, self_pid: u64) -> Option<ProcNode> {
    let rest = resolved.strip_prefix("proc")?;
    if rest.is_empty() {
        return Some(ProcNode::Dir);
    }
    let rest = rest.strip_prefix('/')?;
    match rest {
        "uptime" => Some(ProcNode::File(proc_uptime_content())),
        "meminfo" => Some(ProcNode::File(proc_meminfo_content())),
        "self" => proc_find(self_pid).map(|_| ProcNode::PidDir(self_pid)),
        "self/status" => proc_find(self_pid)
            .map(|info| ProcNode::File(proc_status_content(&info, self_pid))),
        "self/cmdline" => {
            proc_find(self_pid).map(|info| ProcNode::File(proc_cmdline_content(&info)))
        }
        _ => {
            let (head, tail) = match rest.split_once('/') {
                Some(pair) => pair,
                None => (rest, ""),
            };
            let pid = parse_proc_pid(head)?;
            let info = proc_find(pid)?;
            match tail {
                "" => Some(ProcNode::PidDir(pid)),
                "status" => Some(ProcNode::File(proc_status_content(&info, self_pid))),
                "cmdline" => Some(ProcNode::File(proc_cmdline_content(&info))),
                _ => None,
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PageRec {
    virt: u64,
    phys: u64,
    flags: u64,
    mapped: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FdKind {
    Stdin,
    Stdout,
    Stderr,
    File,
    Dir,
    PipeRead,
    PipeWrite,
    Block,
    Null,
    Char,
}

#[derive(Clone)]
pub struct UserContext {
    /// Physical address of this process's PML4.  Loaded into CR3 whenever the
    /// process runs in ring 3; the clone shares the kernel's direct-map
    /// mappings so the kernel remains reachable during syscalls.
    pml4_phys: u64,
    pages: Vec<PageRec>,
    fds: Vec<Option<usize>>,
    cwd: String,
    root: String,
    heap_start: u64,
    heap_end: u64,
    mmap_next: u64,
    pub fs_base: u64,
    pub pid: u64,
    pub ppid: u64,
    /// Thread group leader pid.  Equals `pid` for the group leader; threads
    /// created with `CLONE_THREAD` share the leader's `tgid`.  `exit_group`
    /// terminates every process in the same thread group.
    pub tgid: u64,
    /// Lifecycle state.  Exactly one process may be `Running` at a time.
    pub state: ProcessState,
    /// Top of this process's private kernel stack (used as TSS.RSP0 on
    /// user->kernel transitions).  Zero means "use the bootstrap stack".
    pub kernel_stack_top: u64,
    /// Real/effective/saved user and group ids.  A fresh top-level program
    /// starts as root; `login` drops privileges with `setgid`/`setuid`.
    pub ruid: u32,
    pub euid: u32,
    pub suid: u32,
    pub rgid: u32,
    pub egid: u32,
    pub sgid: u32,
    /// Supplementary groups (without the effective gid, which is separate).
    pub groups: Vec<u32>,
    pending_wait: Option<(u64, i32)>,
    /// Saved user-mode registers when this process is not running.  Populated
    /// on a cooperative context switch-out and restored on switch-in.
    pub saved_regs: Option<UserRegs>,
    /// Signals blocked from delivery (bit `sig` set means signal `sig` is
    /// masked).  SIGKILL and SIGSTOP cannot be blocked.
    pub sig_mask: u64,
    /// Signals pending delivery (bit `sig` set means signal `sig` is
    /// pending).
    pub sig_pending: u64,
    /// Signal disposition for each signal number (index `sig`).  `handler ==
    /// SIG_DFL` means default action, `SIG_IGN` means ignore, otherwise the
    /// handler address.
    pub sig_actions: [SigAction; 65],
    /// Alternate signal stack (sigaltstack).  When `ss_flags & SS_DISABLE ==
    /// 0` and `ss_flags & SS_ONSTACK != 0`, signal delivery uses `ss_sp` +
    /// `ss_size` as the stack top instead of the regular user stack.
    pub sig_altstack: SigAltStack,
}

enum Pending {
    Exec {
        path: String,
        argv: Vec<String>,
        envp: Vec<String>,
    },
    Fork {
        child_regs: UserRegs,
        parent_regs: UserRegs,
        child_pages: Vec<PageRec>,
        child_pid: u64,
    },
}

struct Suspended {
    ctx: UserContext,
    regs: UserRegs,
    child_pid: u64,
}

enum Enter {
    Fresh(u64, u64),
    Regs(UserRegs),
}

fn alloc_pid() -> u64 {
    NEXT_PID.fetch_add(1, Ordering::SeqCst)
}

fn reset_tables() {
    PROCS.lock().clear();
    *TABLES.lock() = Tables::new();
    NEXT_PID.store(1, Ordering::SeqCst);
    FORK_DEPTH.store(0, Ordering::SeqCst);
    *PENDING.lock() = None;
}

fn wait_for_interrupt() {
    // SAFETY: enabling interrupts lets the PIT/keyboard refill buffers; the
    // handler only touches device state, never this stack.
    unsafe {
        core::arch::asm!("sti; hlt; cli", options(nomem, nostack, preserves_flags));
    }
}

/// Load and execute `path` with `args`.  Returns the program's exit status.
pub fn run(path: &str, args: &[&str]) -> Result<i32, ProcessError> {
    run_with_env(path, args, &[])
}

/// Load and execute `path` with `args` and `envp` (each `"KEY=value"`).
pub fn run_with_env(path: &str, args: &[&str], envp: &[&str]) -> Result<i32, ProcessError> {
    if !initramfs::is_ready() {
        // Late/standalone use: only works when the kernel was built with an
        // embedded image.  Normal boots load the initramfs module earlier.
        initramfs::init().map_err(|_| ProcessError::InvalidExecutable)?;
    }
    reset_tables();

    let mut argv: Vec<String> = Vec::with_capacity(args.len() + 1);
    argv.push(String::from(path));
    argv.extend(args.iter().map(|arg| String::from(*arg)));
    let env_owned: Vec<String> = envp.iter().map(|entry| String::from(*entry)).collect();

    let mut ctx = UserContext::new(alloc_pid(), 0)?;
    let (entry, stack) = ctx.load_image(path, &argv, &env_owned)?;
    let ctx_pid = ctx.pid;
    proc_register(ctx_pid, 0, argv.clone());
    ctx.state = ProcessState::Running;
    proc_table_insert(ctx.clone());
    *CURRENT.lock() = Some(ctx);
    set_current_pid(ctx_pid);

    let mut suspended: Vec<Suspended> = Vec::new();
    let mut enter = Enter::Fresh(entry, stack);

    loop {
        let status = {
            let (pml4_phys, fs_base) = {
                let guard = CURRENT.lock();
                let context = guard.as_ref().ok_or(ProcessError::Internal)?;
                (context.pml4_phys, context.fs_base)
            };
            super::set_fs_base(fs_base);
            // Switch to this process's address space before entering ring 3.
            // The cloned PML4 retains the kernel's higher-half mappings, so
            // syscalls and interrupts continue to reach kernel code and data
            // until `exit_user_mode` restores the kernel PML4.
            paging::write_cr3(pml4_phys);
            // SAFETY: the current context's pages are mapped with PTE_USER.
            match enter {
                Enter::Fresh(entry, stack) => unsafe { enter_user_mode(entry, stack) },
                Enter::Regs(ref regs) => unsafe { enter_user_regs(regs) },
            }
        };

        if let Some(pending) = PENDING.lock().take() {
            match pending {
                Pending::Exec { path, argv, envp } => {
                    let mut context = CURRENT
                        .lock()
                        .take()
                        .ok_or(ProcessError::Internal)?;
                    context.release_pages();
                    context.heap_end = context.heap_start;
                    context.mmap_next = USER_MMAP_BASE;
                    context.fs_base = 0;
                    context.pending_wait = None;
                    let (entry, stack) = context.load_image(&path, &argv, &envp)?;
                    proc_update(context.pid, argv.clone());
                    *CURRENT.lock() = Some(context);
                    enter = Enter::Fresh(entry, stack);
                    continue;
                }
                Pending::Fork {
                    child_regs,
                    parent_regs,
                    child_pages,
                    child_pid,
                } => {
                    let mut parent = CURRENT
                        .lock()
                        .take()
                        .ok_or(ProcessError::Internal)?;
                    parent.unmap_all_pages();
                    FORK_DEPTH.fetch_add(1, Ordering::SeqCst);
                    let parent_pid = parent.pid;
                    let parent_cmdline = proc_find(parent_pid)
                        .map(|info| info.cmdline)
                        .unwrap_or_default();
                    let mut child = parent.fork_child(child_pages, child_pid)?;
                    proc_register(child_pid, parent_pid, parent_cmdline);
                    child.state = ProcessState::Running;
                    proc_table_insert(child.clone());
                    set_current_pid(child_pid);
                    suspended.push(Suspended {
                        ctx: parent,
                        regs: parent_regs,
                        child_pid,
                    });
                    *CURRENT.lock() = Some(child);
                    enter = Enter::Regs(child_regs);
                    continue;
                }
            }
        }

        let mut context = CURRENT.lock().take().ok_or(ProcessError::Internal)?;
        proc_remove(context.pid);
        // Mark the finished process as Zombie so its exit status can be
        // collected by wait4.  It stays in the process table until reaped.
        let _ = proc_table_update(context.pid, |ctx| {
            ctx.state = ProcessState::Zombie;
            ctx.saved_regs = None;
        });
        set_current_pid(0);
        if let Some(mut parent) = suspended.pop() {
            // Child finished: free its pages, restore the parent, and let its
            // next wait4 collect the status.
            context.release_all();
            super::set_fs_base(0);
            parent.ctx.remap_all_pages()?;
            parent.ctx.pending_wait = Some((parent.child_pid, status));
            let mut regs = parent.regs;
            regs.rax = parent.child_pid;
            FORK_DEPTH.fetch_sub(1, Ordering::SeqCst);
            parent.ctx.state = ProcessState::Running;
            set_current_pid(parent.ctx.pid);
            *CURRENT.lock() = Some(parent.ctx);
            enter = Enter::Regs(regs);
            continue;
        }

        context.release_all();
        super::set_fs_base(0);
        proc_table_remove(context.pid);
        return Ok(status);
    }
}

/// Terminate the active user process.
pub fn exit(code: i32) -> ! {
    // SAFETY: called only from the syscall dispatcher for an active process.
    unsafe { exit_user_mode(code) }
}

/// Request `execve`: replace the current image, preserving fds/cwd/root.
/// Never returns to the syscall handler.
pub fn request_exec(path: String, argv: Vec<String>, envp: Vec<String>) -> ! {
    *PENDING.lock() = Some(Pending::Exec { path, argv, envp });
    // SAFETY: called only from the syscall dispatcher for an active process.
    unsafe { exit_user_mode(LOADER_SENTINEL) }
}

/// Snapshot registers from an interrupt frame (fork return point).
pub fn regs_from_frame(frame: &InterruptFrame) -> UserRegs {
    UserRegs {
        rip: frame.rip,
        rsp: frame.rsp,
        rax: frame.rax,
        rbx: frame.rbx,
        rcx: frame.rcx,
        rdx: frame.rdx,
        rsi: frame.rsi,
        rdi: frame.rdi,
        rbp: frame.rbp,
        r8: frame.r8,
        r9: frame.r9,
        r10: frame.r10,
        r11: frame.r11,
        r12: frame.r12,
        r13: frame.r13,
        r14: frame.r14,
        r15: frame.r15,
    }
}

/// Fork the active process.  On success this never returns to the syscall
/// handler: the loader suspends the parent and resumes the child with
/// `rax = 0`.  Errors (depth limit, OOM) are returned to the parent instead.
pub fn try_fork(frame: &InterruptFrame) -> Result<(), i64> {
    if FORK_DEPTH.load(Ordering::SeqCst) >= MAX_FORK_DEPTH {
        return Err(EAGAIN);
    }

    let mut parent_regs = regs_from_frame(frame);
    let child_pid = alloc_pid();
    parent_regs.rax = child_pid;

    let mut child_regs = regs_from_frame(frame);
    child_regs.rax = 0;

    let child_pages = {
        let guard = CURRENT.lock();
        let context = guard.as_ref().ok_or(ENOSYS)?;
        let mut copied: Vec<PageRec> = Vec::with_capacity(context.pages.len());
        for rec in &context.pages {
            let frame = memory::allocate_frame().ok_or(ENOMEM)?;
            let phys = frame.start_address();
            // SAFETY: both frames are direct-mapped; the source is owned by
            // the parent and the destination was just allocated.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    phys_to_virt(rec.phys) as *const u8,
                    phys_to_virt(phys) as *mut u8,
                    PAGE_SIZE as usize,
                );
            }
            copied.push(PageRec {
                virt: rec.virt,
                phys,
                flags: rec.flags,
                mapped: false,
            });
        }
        copied
    };

    *PENDING.lock() = Some(Pending::Fork {
        child_regs,
        parent_regs,
        child_pages,
        child_pid,
    });
    // SAFETY: called only from the syscall dispatcher for an active process.
    unsafe { exit_user_mode(LOADER_SENTINEL) }
}

/// Run a closure with the active process context.
pub fn with_context<R>(f: impl FnOnce(&mut UserContext) -> R) -> Result<R, i64> {
    let mut guard = CURRENT.lock();
    let context = guard.as_mut().ok_or(ENOSYS)?;
    Ok(f(context))
}

/// Parse a `#!` shebang from the start of `data`.
///
/// Returns the interpreter path and an optional single argument (everything
/// after it up to whitespace) from the first line.  Returns `None` when the
/// file does not start with `#!` or when the interpreter is empty.
fn shebang_target(data: &[u8]) -> Option<(&str, Option<&str>)> {
    let rest = data.strip_prefix(b"#!")?;
    let line_end = rest
        .iter()
        .position(|&b| b == b'\n' || b == b'\r')
        .unwrap_or(rest.len());
    let line = &rest[..line_end];
    // Strip a trailing '\r' (CRLF shebangs).
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let text = core::str::from_utf8(line).ok()?;
    let mut parts = text.split_whitespace();
    let interpreter = parts.next()?;
    if interpreter.is_empty() {
        return None;
    }
    let argument = parts.next();
    Some((interpreter, argument))
}

/// Validate that `path` names a loadable ELF for the active process.
///
/// `execve` must fail synchronously for missing or non-ELF images: the
/// loader loop cannot report an error once the current image has been
/// replaced, so the dispatcher checks here first and only then requests the
/// (infallible-after-validation, apart from OOM) image replacement.
pub fn validate_exec(path: &str) -> Result<(), i64> {
    let resolved = with_context(|context| context.resolve(path))?;
    let (data, _mode) = root::find(resolved.as_str()).ok_or(ENOENT)?;
    // Executing requires search permission on the image itself; root still
    // needs at least one execute bit (matching `check_access` semantics).
    with_context(|context| {
        let meta = root::lookup(resolved.as_str()).ok_or(ENOENT)?;
        context.check_access(meta.mode, meta.uid, meta.gid, PERM_EXEC)
    })??;
    if shebang_target(&data).is_some() {
        // Script: validate that its interpreter is a real ELF image so
        // missing/incorrect shebangs fail at execve time rather than after
        // a context switch.
        let (interpreter, _arg) = shebang_target(&data).unwrap();
        let interp_resolved = with_context(|context| context.resolve(interpreter))
            .map_err(|_| ENOEXEC)?;
        let (interp_data, _interp_mode) = root::find(&interp_resolved).ok_or(ENOEXEC)?;
        if shebang_target(&interp_data).is_some() {
            // Interpreter is itself a script; fall through to let the
            // runtime resolve it (bounded by load_image_shebang's flag).
            return Ok(());
        }
        return elf::parse(&interp_data).map(|_| ()).map_err(|_| ENOEXEC);
    }
    elf::parse(&data).map(|_| ()).map_err(|_| ENOEXEC)
}

/// Parse a resolved `dev/sdX` path (X = a-f, or bare `sd` for port 0)
/// into an AHCI port index.
fn sata_port(resolved: &str) -> Option<usize> {
    let rest = resolved.strip_prefix("dev/sd")?;
    if rest.is_empty() {
        return Some(0); // /dev/sd -> first AHCI port
    }
    let mut chars = rest.chars();
    let letter = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let index = (letter as u32).wrapping_sub(b'a' as u32);
    (index < ahci::MAX_PORTS as u32).then_some(index as usize)
}

impl UserContext {
    fn new(pid: u64, ppid: u64) -> Result<Self, ProcessError> {
        let mut fds: Vec<Option<usize>> = Vec::new();
        fds.push(Some(0));
        fds.push(Some(1));
        fds.push(Some(2));
        // Clone the kernel PML4 so the process address space shares the
        // kernel's direct-map mappings (reachable during syscalls) while
        // the low half starts empty for the process's own pages.
        let pml4_phys = paging::clone_kernel_pml4()
            .map_err(|_| ProcessError::OutOfMemory)?;
        // Allocate a private kernel stack used as TSS.RSP0 on user->kernel
        // transitions.  A stack of 0 means "not yet allocated".
        let kernel_stack_top = alloc_kernel_stack().unwrap_or(0);
        Ok(Self {
            pml4_phys,
            pages: Vec::new(),
            fds,
            cwd: String::from("/"),
            root: String::new(),
            heap_start: USER_HEAP_BASE,
            heap_end: USER_HEAP_BASE,
            mmap_next: USER_MMAP_BASE,
            fs_base: 0,
            pid,
            ppid,
            tgid: pid,
            state: ProcessState::Ready,
            kernel_stack_top,
            ruid: 0,
            euid: 0,
            suid: 0,
            rgid: 0,
            egid: 0,
            sgid: 0,
            groups: Vec::new(),
            pending_wait: None,
            saved_regs: None,
            sig_mask: 0,
            sig_pending: 0,
            sig_actions: [SigAction::default(); 65],
            sig_altstack: SigAltStack::default(),
        })
    }

    // ------------------------------------------------------------------
    // Credentials and permission checks
    // ------------------------------------------------------------------

    pub fn privileged(&self) -> bool {
        self.euid == 0
    }

    /// The `ruid`/`euid`/`rgid`/`egid` tuple reported by the `get*id` calls.
    pub fn ids(&self) -> (u32, u32, u32, u32) {
        (self.ruid, self.euid, self.rgid, self.egid)
    }

    pub fn supplementary_groups(&self) -> &[u32] {
        &self.groups
    }

    /// Granted permission bits for `want` (R_OK/W_OK/X_OK style bitmask).
    /// Root may read and write anything and may execute only when some
    /// execute bit is set; everyone else is matched against the owner,
    /// group (effective or supplementary) or other class.
    pub fn check_access(
        &self,
        mode: u16,
        owner_uid: u32,
        owner_gid: u32,
        want: u32,
    ) -> Result<(), i64> {
        if want == 0 {
            return Ok(());
        }
        if self.privileged() {
            if want & PERM_EXEC != 0 && mode & 0o111 == 0 {
                return Err(EACCES);
            }
            return Ok(());
        }
        let shift = if self.euid == owner_uid {
            6
        } else if self.egid == owner_gid || self.groups.iter().any(|g| *g == owner_gid) {
            3
        } else {
            0
        };
        let bits = u32::from((mode >> shift) & 0o7);
        if bits & want == want {
            Ok(())
        } else {
            Err(EACCES)
        }
    }

    /// `setgid`-style privilege test for group changes.
    fn group_privileged(&self) -> bool {
        self.egid == 0
    }

    pub fn setuid(&mut self, uid: u32) -> Result<(), i64> {
        if uid == u32::MAX {
            return Err(EINVAL);
        }
        if self.privileged() {
            self.ruid = uid;
            self.euid = uid;
            self.suid = uid;
            Ok(())
        } else if uid == self.ruid || uid == self.suid {
            self.euid = uid;
            Ok(())
        } else {
            Err(EPERM)
        }
    }

    pub fn setgid(&mut self, gid: u32) -> Result<(), i64> {
        if gid == u32::MAX {
            return Err(EINVAL);
        }
        if self.group_privileged() {
            self.rgid = gid;
            self.egid = gid;
            self.sgid = gid;
            Ok(())
        } else if gid == self.rgid || gid == self.sgid {
            self.egid = gid;
            Ok(())
        } else {
            Err(EPERM)
        }
    }

    /// `setreuid(ruid, euid)` with `-1` meaning "leave unchanged".
    pub fn setreuid(&mut self, ruid: i64, euid: i64) -> Result<(), i64> {
        let new_ruid = if ruid < 0 { self.ruid } else { ruid as u32 };
        let new_euid = if euid < 0 { self.euid } else { euid as u32 };
        let allowed = self.privileged()
            || new_ruid == self.ruid
            || new_ruid == self.suid
            || new_euid == self.ruid
            || new_euid == self.suid;
        if !allowed {
            return Err(EPERM);
        }
        self.ruid = new_ruid;
        self.euid = new_euid;
        if ruid >= 0 || (euid >= 0 && euid as u32 != self.ruid) {
            self.suid = new_euid;
        }
        Ok(())
    }

    pub fn setregid(&mut self, rgid: i64, egid: i64) -> Result<(), i64> {
        let new_rgid = if rgid < 0 { self.rgid } else { rgid as u32 };
        let new_egid = if egid < 0 { self.egid } else { egid as u32 };
        let allowed = self.group_privileged()
            || new_rgid == self.rgid
            || new_rgid == self.sgid
            || new_egid == self.rgid
            || new_egid == self.sgid;
        if !allowed {
            return Err(EPERM);
        }
        self.rgid = new_rgid;
        self.egid = new_egid;
        if rgid >= 0 || (egid >= 0 && egid as u32 != self.rgid) {
            self.sgid = new_egid;
        }
        Ok(())
    }

    /// `setresuid(ruid, euid, suid)` with `-1` meaning "leave unchanged".
    /// An unprivileged caller may only pick ids it already holds.
    pub fn setresuid(&mut self, ruid: i64, euid: i64, suid: i64) -> Result<(), i64> {
        let pick = |value: i64, current: u32| if value < 0 { current } else { value as u32 };
        let new_ruid = pick(ruid, self.ruid);
        let new_euid = pick(euid, self.euid);
        let mut new_suid = pick(suid, self.suid);
        let mine = |value: u32| value == self.ruid || value == self.euid || value == self.suid;
        let allowed = self.privileged()
            || ((ruid < 0 || mine(new_ruid))
                && (euid < 0 || mine(new_euid))
                && (suid < 0 || mine(new_suid)));
        if !allowed {
            return Err(EPERM);
        }
        if suid < 0 && (ruid >= 0 || (euid >= 0 && new_euid != self.ruid)) {
            new_suid = new_euid;
        }
        self.ruid = new_ruid;
        self.euid = new_euid;
        self.suid = new_suid;
        Ok(())
    }

    pub fn setresgid(&mut self, rgid: i64, egid: i64, sgid: i64) -> Result<(), i64> {
        let pick = |value: i64, current: u32| if value < 0 { current } else { value as u32 };
        let new_rgid = pick(rgid, self.rgid);
        let new_egid = pick(egid, self.egid);
        let mut new_sgid = pick(sgid, self.sgid);
        let mine = |value: u32| value == self.rgid || value == self.egid || value == self.sgid;
        let allowed = self.group_privileged()
            || ((rgid < 0 || mine(new_rgid))
                && (egid < 0 || mine(new_egid))
                && (sgid < 0 || mine(new_sgid)));
        if !allowed {
            return Err(EPERM);
        }
        if sgid < 0 && (rgid >= 0 || (egid >= 0 && new_egid != self.rgid)) {
            new_sgid = new_egid;
        }
        self.rgid = new_rgid;
        self.egid = new_egid;
        self.sgid = new_sgid;
        Ok(())
    }

    pub fn setgroups(&mut self, groups: &[u32]) -> Result<(), i64> {
        if !self.privileged() {
            return Err(EPERM);
        }
        if groups.len() > 32 {
            return Err(EINVAL);
        }
        self.groups.clear();
        self.groups.extend_from_slice(groups);
        Ok(())
    }

    /// Parent directory of an initramfs-relative resolved path (`""` = root).
    fn parent_path(resolved: &str) -> String {
        match resolved.rfind('/') {
            Some(index) => String::from(&resolved[..index]),
            None => String::new(),
        }
    }

    /// Require `want` permission on `resolved` itself.
    fn require_path_access(&self, resolved: &str, want: u32) -> Result<(), i64> {
        let meta = root::lookup(resolved).ok_or(ENOENT)?;
        self.check_access(meta.mode, meta.uid, meta.gid, want)
    }

    /// Require `want` permission on the parent directory of `resolved`.
    fn require_parent_access(&self, resolved: &str, want: u32) -> Result<(), i64> {
        let parent = Self::parent_path(resolved);
        match root::lookup(parent.as_str()) {
            Some(meta) => self.check_access(meta.mode, meta.uid, meta.gid, want),
            None => Err(ENOENT),
        }
    }

    // ------------------------------------------------------------------
    // Path resolution (cwd + jail root)
    // ------------------------------------------------------------------

    /// Resolve `path` to an initramfs-relative path, honouring cwd and root.
    pub fn resolve(&self, path: &str) -> String {
        let mut comps: Vec<String> = Vec::new();
        let root_comps: Vec<&str> = self
            .root
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        let floor = root_comps.len();
        for part in &root_comps {
            comps.push(String::from(*part));
        }
        if !path.starts_with('/') {
            for part in self.cwd.split('/').filter(|part| !part.is_empty()) {
                comps.push(String::from(part));
            }
        }
        for part in path.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    if comps.len() > floor {
                        comps.pop();
                    }
                }
                other => comps.push(String::from(other)),
            }
        }
        comps.join("/")
    }

    fn user_absolute(&self, init_path: &str) -> String {
        let stripped = if self.root.is_empty() {
            init_path
        } else {
            init_path
                .strip_prefix(self.root.as_str())
                .and_then(|rest| rest.strip_prefix('/'))
                .unwrap_or(init_path)
        };
        if stripped.is_empty() {
            String::from("/")
        } else {
            let mut out = String::from("/");
            out.push_str(stripped);
            out
        }
    }

    fn is_dir_init(&self, init_path: &str) -> bool {
        if init_path.is_empty() || init_path == self.root {
            return true;
        }
        root::is_dir(init_path)
    }

    pub fn chdir(&mut self, path: &str) -> Result<(), i64> {
        let resolved = self.resolve(path);
        if root::lookup(resolved.as_str()).map(|meta| meta.is_file()).unwrap_or(false) {
            return Err(ENOTDIR);
        }
        if !self.is_dir_init(resolved.as_str()) {
            return Err(ENOENT);
        }
        if let Some(meta) = root::lookup(resolved.as_str()) {
            self.check_access(meta.mode, meta.uid, meta.gid, PERM_EXEC)?;
        }
        self.cwd = self.user_absolute(resolved.as_str());
        Ok(())
    }

    pub fn fchdir(&mut self, fd: u64) -> Result<(), i64> {
        let kind = self.fd_kind(fd)?;
        if kind != FdKind::Dir {
            return Err(ENOTDIR);
        }
        let path = {
            let tables = TABLES.lock();
            let id = self.fd_desc(fd)?;
            match &tables.descs[id].kind {
                DescKind::File { path, .. } => path.clone(),
                _ => return Err(ENOTDIR),
            }
        };
        if !self.is_dir_init(path.as_str()) {
            return Err(ENOENT);
        }
        self.cwd = self.user_absolute(path.as_str());
        Ok(())
    }

    pub fn getcwd(&self) -> String {
        self.cwd.clone()
    }

    /// Jail: confine all future path resolution under `path` (like chroot).
    pub fn jail(&mut self, path: &str) -> Result<(), i64> {
        let resolved = self.resolve(path);
        if root::lookup(resolved.as_str()).map(|meta| meta.is_file()).unwrap_or(false) {
            return Err(ENOTDIR);
        }
        if !self.is_dir_init(resolved.as_str()) {
            return Err(ENOENT);
        }
        self.root = resolved;
        self.cwd = String::from("/");
        Ok(())
    }

    // ------------------------------------------------------------------
    // Image loading
    // ------------------------------------------------------------------

    fn load_image(
        &mut self,
        execfn: &str,
        argv: &[String],
        envp: &[String],
    ) -> Result<(u64, u64), ProcessError> {
        self.load_image_shebang(execfn, argv, envp, true)
    }

    /// Load an executable, honouring a `#!` shebang on the first line.
    ///
    /// Kernel scripts (`#!/bin/ksh`, `#!/bin/sh`, ...) are re-executed
    /// through their interpreter with the script as the first argument.
    /// `allow_shebang` guards against infinite recursion when the
    /// interpreter is itself a script.
    fn load_image_shebang(
        &mut self,
        execfn: &str,
        argv: &[String],
        envp: &[String],
        allow_shebang: bool,
    ) -> Result<(u64, u64), ProcessError> {
        let resolved = self.resolve(execfn);
        let (data, _mode) = root::find(resolved.as_str()).ok_or(ProcessError::NotFound)?;
        if allow_shebang {
            if let Some((interpreter, interpreter_arg)) = shebang_target(&data) {
                let mut inner_argv: Vec<String> = Vec::with_capacity(argv.len() + 2);
                inner_argv.push(String::from(interpreter));
                if let Some(arg) = interpreter_arg {
                    inner_argv.push(String::from(arg));
                }
                inner_argv.push(String::from(execfn));
                inner_argv.extend(argv.iter().skip(1).cloned());
                return self.load_image_shebang(
                    &inner_argv[0],
                    &inner_argv,
                    envp,
                    false,
                );
            }
        }
        let image = elf::parse(&data)?;
        self.load_segments(&data, &image)?;
        self.map_stack()?;
        let phdr = self.map_program_headers(&data, &image)?;
        let argv_refs: Vec<&str> = argv.iter().map(|arg| arg.as_str()).collect();
        let env_refs: Vec<&str> = envp.iter().map(|entry| entry.as_str()).collect();
        let stack = self.build_stack(execfn, &argv_refs, &env_refs, &image, phdr)?;
        Ok((image.entry, stack))
    }

    fn load_segments(&mut self, data: &[u8], image: &ElfImage) -> Result<(), ProcessError> {
        for segment in &image.segments {
            let start = segment.vaddr & !(PAGE_SIZE - 1);
            let end = (segment.vaddr + segment.memsz + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
            if end <= start || end > STACK_BOTTOM {
                return Err(ProcessError::InvalidExecutable);
            }
            for page in (start..end).step_by(PAGE_SIZE as usize) {
                self.ensure_page(page, !segment.executable(), self.pml4_phys)?;
            }
        }

        for segment in &image.segments {
            for index in 0..segment.filesz {
                let offset = segment.offset + index;
                let byte = *data.get(offset as usize).ok_or(ProcessError::InvalidExecutable)?;
                self.write_byte(segment.vaddr + index, byte, self.pml4_phys)?;
            }
        }
        Ok(())
    }

    fn map_stack(&mut self) -> Result<(), ProcessError> {
        // Leave the page at STACK_BOTTOM intentionally unmapped as a user
        // stack guard page: any overflow past the bottom of the mapped
        // stack hits a not-present page and terminates the process in
        // ring 3 (SIGSEGV-like) instead of corrupting adjacent memory.
        paging::register_guard_page(STACK_BOTTOM, paging::GUARD_KIND_STACK);
        for page in (STACK_BOTTOM + PAGE_SIZE..USER_STACK_TOP).step_by(PAGE_SIZE as usize) {
            self.ensure_page(page, true, self.pml4_phys)?;
        }
        Ok(())
    }

    fn map_program_headers(
        &mut self,
        data: &[u8],
        image: &ElfImage,
    ) -> Result<u64, ProcessError> {
        let bytes = image
            .program_header_bytes(data)
            .ok_or(ProcessError::InvalidExecutable)?;
        let pages = bytes.len().div_ceil(PAGE_SIZE as usize);
        if USER_PHDR_BASE + pages as u64 * PAGE_SIZE > 0x40_0000 {
            return Err(ProcessError::InvalidExecutable);
        }
        for index in 0..pages {
            self.ensure_page(USER_PHDR_BASE + index as u64 * PAGE_SIZE, true, self.pml4_phys)?;
        }
        for (index, &byte) in bytes.iter().enumerate() {
            self.write_byte(USER_PHDR_BASE + index as u64, byte, self.pml4_phys)?;
        }
        Ok(USER_PHDR_BASE)
    }

    fn ensure_page(
        &mut self,
        virt: u64,
        no_execute: bool,
        pml4: u64,
    ) -> Result<(), ProcessError> {
        if paging::translate_user_in(virt, pml4).is_some() {
            return Ok(());
        }
        let frame = memory::allocate_frame().ok_or(ProcessError::OutOfMemory)?;
        // SAFETY: the frame was just allocated and is direct-mapped.
        unsafe {
            core::ptr::write_bytes(phys_to_virt(frame.start_address()) as *mut u8, 0, PAGE_SIZE as usize);
        }
        let mut flags = PTE_PRESENT | PTE_USER | PTE_WRITABLE;
        if no_execute && crate::cpu::nx_enabled() {
            flags |= PTE_NO_EXECUTE;
        }
        if let Err(error) = paging::map_page_in(virt, frame.start_address(), flags, pml4) {
            let _ = memory::deallocate_frame(frame);
            return Err(ProcessError::Map(error));
        }
        self.pages.push(PageRec {
            virt,
            phys: frame.start_address(),
            flags,
            mapped: true,
        });
        Ok(())
    }

    fn write_byte(&self, virt: u64, byte: u8, pml4: u64) -> Result<(), ProcessError> {
        let phys = paging::translate_user_in(virt, pml4).ok_or(ProcessError::InvalidExecutable)?;
        // SAFETY: `translate_user_in` validated the mapping and the direct map
        // aliases the user frame.
        unsafe { core::ptr::write_volatile(phys_to_virt(phys) as *mut u8, byte) };
        Ok(())
    }

    fn write_bytes(&self, mut virt: u64, bytes: &[u8], pml4: u64) -> Result<(), ProcessError> {
        for &byte in bytes {
            self.write_byte(virt, byte, pml4)?;
            virt += 1;
        }
        Ok(())
    }

    fn write_u64(&self, virt: u64, value: u64, pml4: u64) -> Result<(), ProcessError> {
        self.write_bytes(virt, &value.to_le_bytes(), pml4)
    }

    fn unmap_all_pages(&mut self) {
        for rec in &mut self.pages {
            if rec.mapped {
                let _ = paging::unmap_page_in(rec.virt, self.pml4_phys);
                rec.mapped = false;
            }
        }
    }

    fn remap_all_pages(&mut self) -> Result<(), ProcessError> {
        for rec in &mut self.pages {
            if !rec.mapped {
                paging::map_page_in(rec.virt, rec.phys, rec.flags, self.pml4_phys)?;
                rec.mapped = true;
            }
        }
        Ok(())
    }

    fn release_pages(&mut self) {
        for rec in self.pages.drain(..) {
            if rec.mapped {
                let _ = paging::unmap_page_in(rec.virt, self.pml4_phys);
            }
            if let Some(frame) = PhysFrame::from_address(rec.phys) {
                let _ = memory::deallocate_frame(frame);
            }
        }
    }

    fn close_all_fds(&mut self) {
        let mut tables = TABLES.lock();
        for slot in self.fds.drain(..) {
            if let Some(id) = slot {
                tables.desc_unref(id);
            }
        }
    }

    fn release_all(&mut self) {
        self.release_pages();
        self.close_all_fds();
        if self.kernel_stack_top != 0 {
            free_kernel_stack(self.kernel_stack_top);
            self.kernel_stack_top = 0;
        }
        paging::destroy_user_pml4(self.pml4_phys);
    }

    fn fork_child(
        &mut self,
        mut child_pages: Vec<PageRec>,
        child_pid: u64,
    ) -> Result<UserContext, ProcessError> {
        let child_pml4 = paging::clone_kernel_pml4()?;
        for rec in &mut child_pages {
            paging::map_page_in(rec.virt, rec.phys, rec.flags, child_pml4)?;
            rec.mapped = true;
        }
        let kernel_stack_top = alloc_kernel_stack().unwrap_or(0);
        {
            let mut tables = TABLES.lock();
            for slot in &self.fds {
                if let Some(id) = slot {
                    tables.desc_ref(*id);
                }
            }
        }
        Ok(UserContext {
            pml4_phys: child_pml4,
            pages: child_pages,
            fds: self.fds.clone(),
            cwd: self.cwd.clone(),
            root: self.root.clone(),
            heap_start: self.heap_start,
            heap_end: self.heap_end,
            mmap_next: self.mmap_next,
            fs_base: self.fs_base,
            pid: child_pid,
            ppid: self.pid,
            tgid: child_pid,
            state: ProcessState::Ready,
            kernel_stack_top,
            ruid: self.ruid,
            euid: self.euid,
            suid: self.suid,
            rgid: self.rgid,
            egid: self.egid,
            sgid: self.sgid,
            groups: self.groups.clone(),
            pending_wait: None,
            saved_regs: None,
            sig_mask: self.sig_mask,
            sig_pending: 0,
            sig_actions: self.sig_actions,
            sig_altstack: self.sig_altstack,
        })
    }

    // ------------------------------------------------------------------
    // Initial stack
    // ------------------------------------------------------------------

    fn build_stack(
        &mut self,
        execfn: &str,
        argv: &[&str],
        envp: &[&str],
        image: &ElfImage,
        phdr: u64,
    ) -> Result<u64, ProcessError> {
        let mut sp = USER_STACK_TOP - 16;
        let mut pointers: Vec<u64> = Vec::with_capacity(argv.len());
        for arg in argv.iter().rev() {
            let bytes = arg.as_bytes();
            sp = sp
                .checked_sub(bytes.len() as u64 + 1)
                .ok_or(ProcessError::StackOverflow)?;
            if sp < STACK_BOTTOM {
                return Err(ProcessError::StackOverflow);
            }
            self.write_bytes(sp, bytes, self.pml4_phys)?;
            self.write_byte(sp + bytes.len() as u64, 0, self.pml4_phys)?;
            pointers.push(sp);
        }
        pointers.reverse();
        if pointers.is_empty() {
            return Err(ProcessError::InvalidExecutable);
        }

        let mut env_pointers: Vec<u64> = Vec::with_capacity(envp.len());
        for entry in envp.iter().rev() {
            let bytes = entry.as_bytes();
            sp = sp
                .checked_sub(bytes.len() as u64 + 1)
                .ok_or(ProcessError::StackOverflow)?;
            if sp < STACK_BOTTOM {
                return Err(ProcessError::StackOverflow);
            }
            self.write_bytes(sp, bytes, self.pml4_phys)?;
            self.write_byte(sp + bytes.len() as u64, 0, self.pml4_phys)?;
            env_pointers.push(sp);
        }
        env_pointers.reverse();

        let platform = b"x86_64\0";
        sp = sp
            .checked_sub(platform.len() as u64)
            .ok_or(ProcessError::StackOverflow)?;
        if sp < STACK_BOTTOM {
            return Err(ProcessError::StackOverflow);
        }
        self.write_bytes(sp, platform, self.pml4_phys)?;
        let platform_ptr = sp;

        sp = sp.checked_sub(16).ok_or(ProcessError::StackOverflow)?;
        if sp < STACK_BOTTOM {
            return Err(ProcessError::StackOverflow);
        }
        let random_ptr = sp;
        let seed = crate::drivers::pit::ticks()
            ^ (USER_STACK_TOP << 1)
            ^ (image.entry << 7);
        let mut random = seed;
        for index in 0..16 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            self.write_byte(random_ptr + index, random as u8, self.pml4_phys)?;
        }

        sp &= !0xF;
        let auxv: [(u64, u64); 17] = [
            (AT_PHDR, phdr),
            (AT_PHENT, elf::PHDR_SIZE as u64),
            (AT_PHNUM, image.phnum as u64),
            (AT_PAGESZ, PAGE_SIZE),
            (AT_BASE, 0),
            (AT_FLAGS, 0),
            (AT_ENTRY, image.entry),
            (AT_UID, 0),
            (AT_EUID, 0),
            (AT_GID, 0),
            (AT_EGID, 0),
            (AT_SECURE, 0),
            (AT_RANDOM, random_ptr),
            (AT_EXECFN, pointers[0]),
            (AT_PLATFORM, platform_ptr),
            (AT_HWCAP, 0),
            (AT_CLKTCK, crate::drivers::pit::TICK_HZ),
        ];

        let total = 8
            + 8 * (argv.len() as u64 + 1)
            + 8 * (envp.len() as u64 + 1)
            + 16 * (auxv.len() as u64 + 1);
        let base = sp
            .checked_sub(total)
            .ok_or(ProcessError::StackOverflow)?
            & !0xF;
        if base < STACK_BOTTOM {
            return Err(ProcessError::StackOverflow);
        }

        let mut cursor = base;
        self.write_u64(cursor, argv.len() as u64, self.pml4_phys)?;
        cursor += 8;
        for &pointer in &pointers {
            self.write_u64(cursor, pointer, self.pml4_phys)?;
            cursor += 8;
        }
        self.write_u64(cursor, 0, self.pml4_phys)?; // argv terminator
        cursor += 8;
        for &pointer in &env_pointers {
            self.write_u64(cursor, pointer, self.pml4_phys)?;
            cursor += 8;
        }
        self.write_u64(cursor, 0, self.pml4_phys)?; // envp terminator
        cursor += 8;
        for &(key, value) in &auxv {
            self.write_u64(cursor, key, self.pml4_phys)?;
            self.write_u64(cursor + 8, value, self.pml4_phys)?;
            cursor += 16;
        }
        self.write_u64(cursor, AT_NULL, self.pml4_phys)?;
        self.write_u64(cursor + 8, 0, self.pml4_phys)?;

        let _ = execfn;
        Ok(base)
    }

    // ------------------------------------------------------------------
    // File descriptors
    // ------------------------------------------------------------------

    /// Open a synthesized `/proc` node (see `proc_resolve`).
    fn open_proc(&mut self, path: String, node: ProcNode, flags: u64) -> Result<u64, i64> {
        let writable = flags & (O_WRONLY | O_RDWR | O_CREAT | O_TRUNC) != 0;
        let kind = match node {
            ProcNode::File(content) => {
                if writable {
                    return Err(EACCES);
                }
                if flags & O_DIRECTORY != 0 {
                    return Err(ENOTDIR);
                }
                DescKind::ProcFile(content)
            }
            ProcNode::Dir | ProcNode::PidDir(_) => {
                if writable {
                    return Err(EISDIR);
                }
                DescKind::File { path, is_dir: true }
            }
        };
        let id = {
            let mut tables = TABLES.lock();
            tables.alloc_desc(Desc {
                kind,
                refs: 1,
                offset: 0,
                dir_index: 0,
            })
        };
        match self.alloc_fd(id) {
            Ok(fd) => Ok(fd),
            Err(error) => {
                TABLES.lock().desc_unref(id);
                Err(error)
            }
        }
    }

    fn open_char(&mut self, kind: DescKind, flags: u64) -> Result<u64, i64> {
        if flags & (O_DIRECTORY | O_CREAT | O_TRUNC) != 0 {
            return Err(EINVAL);
        }
        let id = {
            let mut tables = TABLES.lock();
            tables.alloc_desc(Desc {
                kind,
                refs: 1,
                offset: 0,
                dir_index: 0,
            })
        };
        match self.alloc_fd(id) {
            Ok(fd) => Ok(fd),
            Err(error) => {
                TABLES.lock().desc_unref(id);
                Err(error)
            }
        }
    }

    fn open_block(&mut self, drive: BlockDev, flags: u64) -> Result<u64, i64> {
        let accmode = flags & 0o3;
        let wants_write = accmode == O_WRONLY || accmode == O_RDWR;
        if wants_write && !self.privileged() {
            return Err(EACCES);
        }
        if flags & O_DIRECTORY != 0 || flags & O_CREAT != 0 || flags & O_TRUNC != 0 {
            return Err(EINVAL);
        }
        if drive.sectors().filter(|&n| n != 0).is_none() {
            return Err(ENODEV);
        }
        let id = {
            let mut tables = TABLES.lock();
            tables.alloc_desc(Desc {
                kind: DescKind::Block(drive),
                refs: 1,
                offset: 0,
                dir_index: 0,
            })
        };
        match self.alloc_fd(id) {
            Ok(fd) => Ok(fd),
            Err(error) => {
                TABLES.lock().desc_unref(id);
                Err(error)
            }
        }
    }

    pub fn open(&mut self, path: &str, flags: u64) -> Result<u64, i64> {
        let resolved = self.resolve(path);
        if resolved == "dev/hda" {
            return self.open_block(BlockDev::Ide(ata::AtaDrive::Master), flags);
        }
        if resolved == "dev/hdb" {
            return self.open_block(BlockDev::Ide(ata::AtaDrive::Slave), flags);
        }
        if let Some(port) = sata_port(&resolved) {
            return self.open_block(BlockDev::Sata(port), flags);
        }
        if resolved == "dev/null" {
            return self.open_char(DescKind::Null, flags);
        }
        if resolved == "dev/zero" {
            return self.open_char(DescKind::Zero, flags);
        }
        if let Some(node) = proc_resolve(resolved.as_str(), self.pid) {
            return self.open_proc(resolved, node, flags);
        }
        let writable = flags & (O_WRONLY | O_RDWR | O_CREAT | O_TRUNC) != 0;

        let mut meta = root::lookup(resolved.as_str());
        if meta.is_none() {
            if flags & O_CREAT == 0 {
                return Err(ENOENT);
            }
            if !root::is_mounted() {
                return Err(EROFS);
            }
            self.require_parent_access(resolved.as_str(), PERM_WRITE | PERM_EXEC)?;
            root::create_owned(resolved.as_str(), 0o644, self.euid, self.egid)
                .map_err(map_ufs_error)?;
            meta = root::lookup(resolved.as_str());
        } else if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
            return Err(EEXIST);
        }

        let Some(meta) = meta else {
            return Err(ENOENT);
        };
        let is_dir = meta.is_dir();
        if flags & O_DIRECTORY != 0 && !is_dir {
            return Err(ENOTDIR);
        }
        if writable && is_dir {
            return Err(EISDIR);
        }
        // Permission check before any truncation: read for O_RDONLY/O_RDWR
        // and directory listing, write for O_WRONLY/O_RDWR/O_TRUNC/O_APPEND.
        let accmode = flags & 0o3;
        let mut want = 0u32;
        if accmode == O_RDONLY || accmode == O_RDWR {
            want |= PERM_READ;
        }
        if accmode == O_WRONLY || accmode == O_RDWR || flags & (O_TRUNC | O_APPEND) != 0 {
            want |= PERM_WRITE;
        }
        if is_dir {
            want |= PERM_READ;
        }
        self.check_access(meta.mode, meta.uid, meta.gid, want)?;
        if writable && flags & O_TRUNC != 0 {
            root::truncate(resolved.as_str()).map_err(map_ufs_error)?;
        }
        let start_offset = if flags & O_APPEND != 0 {
            root::lookup(resolved.as_str())
                .map(|meta| meta.size as usize)
                .unwrap_or(0)
        } else {
            0
        };

        let id = {
            let mut tables = TABLES.lock();
            tables.alloc_desc(Desc {
                kind: DescKind::File {
                    path: resolved,
                    is_dir,
                },
                refs: 1,
                offset: start_offset,
                dir_index: 0,
            })
        };
        match self.alloc_fd(id) {
            Ok(fd) => Ok(fd),
            Err(error) => {
                TABLES.lock().desc_unref(id);
                Err(error)
            }
        }
    }

    pub fn has_fd(&self, fd: u64) -> bool {
        self.fds
            .get(fd as usize)
            .map(|slot| slot.is_some())
            .unwrap_or(false)
    }

    fn fd_desc(&self, fd: u64) -> Result<usize, i64> {
        self.fds
            .get(fd as usize)
            .copied()
            .flatten()
            .ok_or(EBADF)
    }

    pub fn fd_kind(&self, fd: u64) -> Result<FdKind, i64> {
        let id = self.fd_desc(fd)?;
        let tables = TABLES.lock();
        Ok(match &tables.descs[id].kind {
            DescKind::Stdin => FdKind::Stdin,
            DescKind::Stdout => FdKind::Stdout,
            DescKind::Stderr => FdKind::Stderr,
            DescKind::File { is_dir: true, .. } => FdKind::Dir,
            DescKind::File { .. } => FdKind::File,
            DescKind::ProcFile(_) => FdKind::File,
            DescKind::PipeRead(_) => FdKind::PipeRead,
            DescKind::PipeWrite(_) => FdKind::PipeWrite,
            DescKind::Block(_) => FdKind::Block,
            DescKind::Null => FdKind::Null,
            DescKind::Zero => FdKind::Char,
        })
    }

    fn alloc_fd(&mut self, id: usize) -> Result<u64, i64> {
        for (index, slot) in self.fds.iter_mut().enumerate() {
            if slot.is_none() {
                *slot = Some(id);
                return Ok(index as u64);
            }
        }
        if self.fds.len() >= 1024 {
            return Err(EMFILE);
        }
        self.fds.push(Some(id));
        Ok((self.fds.len() - 1) as u64)
    }

    pub fn close(&mut self, fd: u64) -> Result<(), i64> {
        let slot = self
            .fds
            .get_mut(fd as usize)
            .ok_or(EBADF)?;
        let id = slot.take().ok_or(EBADF)?;
        TABLES.lock().desc_unref(id);
        Ok(())
    }

    pub fn dup(&mut self, fd: u64) -> Result<u64, i64> {
        let id = self.fd_desc(fd)?;
        TABLES.lock().desc_ref(id);
        self.alloc_fd(id)
    }

    pub fn dup2(&mut self, oldfd: u64, newfd: u64) -> Result<u64, i64> {
        let id = self.fd_desc(oldfd)?;
        if oldfd == newfd {
            return Ok(newfd);
        }
        if (newfd as usize) >= self.fds.len() {
            if newfd as usize >= 1024 {
                return Err(EBADF);
            }
            self.fds.resize(newfd as usize + 1, None);
        }
        if let Some(existing) = self.fds[newfd as usize].take() {
            TABLES.lock().desc_unref(existing);
        }
        TABLES.lock().desc_ref(id);
        self.fds[newfd as usize] = Some(id);
        Ok(newfd)
    }

    pub fn pipe(&mut self) -> Result<(u64, u64), i64> {
        let (read_id, write_id) = {
            let mut tables = TABLES.lock();
            let pipe = tables.alloc_pipe();
            let read_id = tables.alloc_desc(Desc {
                kind: DescKind::PipeRead(pipe),
                refs: 1,
                offset: 0,
                dir_index: 0,
            });
            let write_id = tables.alloc_desc(Desc {
                kind: DescKind::PipeWrite(pipe),
                refs: 1,
                offset: 0,
                dir_index: 0,
            });
            (read_id, write_id)
        };
        let read_fd = self.alloc_fd(read_id)?;
        let write_fd = match self.alloc_fd(write_id) {
            Ok(fd) => fd,
            Err(error) => {
                let _ = self.close(read_fd);
                TABLES.lock().desc_unref(write_id);
                return Err(error);
            }
        };
        Ok((read_fd, write_fd))
    }

    pub fn read_fd(&mut self, fd: u64, buffer: &mut [u8]) -> Result<usize, i64> {
        let id = self.fd_desc(fd)?;
        let (kind, path, offset, is_dir) = {
            let tables = TABLES.lock();
            let desc = &tables.descs[id];
            let (path, is_dir) = match &desc.kind {
                DescKind::File { path, is_dir } => (path.clone(), *is_dir),
                _ => (String::new(), false),
            };
            (desc.kind.clone(), path, desc.offset, is_dir)
        };
        match kind {
            DescKind::File { .. } => {
                if is_dir {
                    return Err(EISDIR);
                }
                let count = root::read_at(path.as_str(), offset as u64, buffer)
                    .map_err(map_ufs_error)?;
                let mut tables = TABLES.lock();
                tables.descs[id].offset += count;
                Ok(count)
            }
            DescKind::Block(drive) => {
                if offset % 512 != 0 || buffer.len() % 512 != 0 {
                    return Err(EINVAL);
                }
                let capacity = drive.sectors().ok_or(ENODEV)? * 512;
                if offset as u64 >= capacity {
                    return Ok(0);
                }
                let available = ((capacity - offset as u64) / ata::SECTOR_SIZE as u64)
                    * ata::SECTOR_SIZE as u64;
                let count = (buffer.len() as u64).min(available) as usize;
                if count == 0 {
                    return Ok(0);
                }
                if !drive.read(offset as u64, &mut buffer[..count]) {
                    return Err(EIO);
                }
                TABLES.lock().descs[id].offset += count;
                Ok(count)
            }
            DescKind::Null => Ok(0),
            DescKind::Zero => {
                buffer.fill(0);
                TABLES.lock().descs[id].offset += buffer.len();
                Ok(buffer.len())
            }
            DescKind::ProcFile(data) => {
                let start = offset.min(data.len());
                let count = buffer.len().min(data.len() - start);
                buffer[..count].copy_from_slice(&data[start..start + count]);
                TABLES.lock().descs[id].offset += count;
                Ok(count)
            }
            DescKind::PipeRead(pipe) => loop {
                {
                    let mut tables = TABLES.lock();
                    if let Some(byte_count) = {
                        let pipe_buf = &mut tables.pipes[pipe].buffer;
                        let count = buffer.len().min(pipe_buf.len());
                        for slot in &mut buffer[..count] {
                            *slot = pipe_buf.pop_front().unwrap_or(0);
                        }
                        if count > 0 {
                            Some(count)
                        } else {
                            None
                        }
                    } {
                        return Ok(byte_count);
                    }
                    if !tables.pipe_has_writers(pipe) {
                        return Ok(0);
                    }
                }
                if wait_for_interrupt_or_signal() {
                    return Err(EINTR);
                }
            },
            _ => Err(EBADF),
        }
    }

    pub fn write_fd(&mut self, fd: u64, buffer: &[u8]) -> Result<usize, i64> {
        let id = self.fd_desc(fd)?;
        let (kind, offset) = {
            let tables = TABLES.lock();
            (tables.descs[id].kind.clone(), tables.descs[id].offset)
        };
        match kind {
            DescKind::PipeWrite(pipe) => loop {
                let mut tables = TABLES.lock();
                if !tables.pipe_has_readers(pipe) {
                    return Err(EPIPE);
                }
                let pipe_buf = &mut tables.pipes[pipe].buffer;
                let space = PIPE_CAPACITY.saturating_sub(pipe_buf.len());
                if space == 0 {
                    drop(tables);
                    if wait_for_interrupt_or_signal() {
                        return Err(EINTR);
                    }
                    continue;
                }
                let count = buffer.len().min(space);
                for &byte in &buffer[..count] {
                    pipe_buf.push_back(byte);
                }
                return Ok(count);
            },
            DescKind::File { path, is_dir } => {
                if is_dir {
                    return Err(EISDIR);
                }
                let count = root::write_at(path.as_str(), offset as u64, buffer)
                    .map_err(map_ufs_error)?;
                TABLES.lock().descs[id].offset += count;
                Ok(count)
            }
            DescKind::Block(drive) => {
                if offset % 512 != 0 || buffer.len() % 512 != 0 {
                    return Err(EINVAL);
                }
                if !drive.write(offset as u64, buffer) {
                    return Err(EIO);
                }
                TABLES.lock().descs[id].offset += buffer.len();
                Ok(buffer.len())
            }
            DescKind::Null | DescKind::Zero => {
                TABLES.lock().descs[id].offset += buffer.len();
                Ok(buffer.len())
            }
            _ => Err(EBADF),
        }
    }

    pub fn lseek(&mut self, fd: u64, offset: i64, whence: u64) -> Result<u64, i64> {
        let id = self.fd_desc(fd)?;
        let (is_dir, current_offset, end_base) = {
            let tables = TABLES.lock();
            let desc = &tables.descs[id];
            match &desc.kind {
                DescKind::File { path, is_dir } => (
                    *is_dir,
                    desc.offset,
                    root::lookup(path.as_str()).map(|meta| meta.size as i64).unwrap_or(0),
                ),
                DescKind::Block(drive) => (
                    false,
                    desc.offset,
                    drive.sectors().map(|n| (n * 512) as i64).unwrap_or(0),
                ),
                DescKind::Null | DescKind::Zero => (false, desc.offset, 0),
                DescKind::ProcFile(data) => (false, desc.offset, data.len() as i64),
                _ => return Err(ESPIPE),
            }
        };
        if is_dir {
            if whence != SEEK_SET || offset != 0 {
                return Err(EINVAL);
            }
            TABLES.lock().descs[id].dir_index = 0;
            return Ok(0);
        }
        let base = match whence {
            SEEK_SET => 0i64,
            SEEK_CUR => current_offset as i64,
            SEEK_END => end_base,
            _ => return Err(EINVAL),
        };
        let next = base.checked_add(offset).ok_or(EINVAL)?;
        if next < 0 {
            return Err(EINVAL);
        }
        TABLES.lock().descs[id].offset = next as usize;
        Ok(next as u64)
    }

    pub fn fstat(&mut self, fd: u64, stat: &mut Stat) -> Result<(), i64> {
        let id = self.fd_desc(fd)?;
        let kind = {
            let tables = TABLES.lock();
            tables.descs[id].kind.clone()
        };
        match kind {
            DescKind::ProcFile(data) => {
                *stat = Stat::empty();
                stat.st_mode = S_IFREG | 0o444;
                stat.st_size = data.len() as i64;
                stat.st_nlink = 1;
                stat.st_blksize = 4096;
                Ok(())
            }
            DescKind::Block(drive) => {
                let sectors = drive.sectors().ok_or(ENODEV)?;
                *stat = Stat::empty();
                stat.st_mode = S_IFBLK | 0o660;
                stat.st_rdev = drive.rdev() as u64;
                stat.st_size = (sectors * 512) as i64;
                stat.st_nlink = 1;
                stat.st_blksize = 512;
                stat.st_blocks = sectors as i64;
                Ok(())
            }
            DescKind::Null => {
                *stat = Stat::empty();
                stat.st_mode = S_IFCHR | 0o666;
                stat.st_rdev = (1 << 8) | 3;
                stat.st_nlink = 1;
                stat.st_blksize = 4096;
                Ok(())
            }
            DescKind::Zero => {
                *stat = Stat::empty();
                stat.st_mode = S_IFCHR | 0o666;
                stat.st_rdev = (1 << 8) | 5;
                stat.st_nlink = 1;
                stat.st_blksize = 4096;
                Ok(())
            }
            DescKind::File { path, .. } => fill_stat(stat, path.as_str()),
            DescKind::PipeRead(_) | DescKind::PipeWrite(_) => {
                *stat = Stat::empty();
                stat.st_mode = S_IFIFO | 0o644;
                stat.st_nlink = 1;
                Ok(())
            }
            _ => {
                *stat = Stat::empty();
                stat.st_mode = S_IFCHR | 0o666;
                stat.st_nlink = 1;
                Ok(())
            }
        }
    }

    pub fn stat_path(&mut self, path: &str, stat: &mut Stat) -> Result<(), i64> {
        let resolved = self.resolve(path);
        if resolved == "dev" {
            *stat = Stat::empty();
            stat.st_mode = S_IFDIR | 0o755;
            stat.st_nlink = 2;
            stat.st_blksize = 4096;
            return Ok(());
        }
        if resolved == "dev/zero" {
            *stat = Stat::empty();
            stat.st_mode = S_IFCHR | 0o666;
            stat.st_rdev = (1 << 8) | 5;
            stat.st_nlink = 1;
            stat.st_blksize = 4096;
            return Ok(());
        }
        if resolved == "dev/hda" || resolved == "dev/hdb" || resolved == "dev/null"
            || sata_port(&resolved).is_some()
        {
            let drive = if resolved == "dev/hda" {
                Some(BlockDev::Ide(ata::AtaDrive::Master))
            } else if resolved == "dev/hdb" {
                Some(BlockDev::Ide(ata::AtaDrive::Slave))
            } else {
                sata_port(&resolved).map(BlockDev::Sata)
            };
            if let Some(drive) = drive {
                let sectors = drive.sectors().ok_or(ENODEV)?;
                *stat = Stat::empty();
                stat.st_mode = S_IFBLK | 0o660;
                stat.st_rdev = drive.rdev() as u64;
                stat.st_size = (sectors * 512) as i64;
                stat.st_nlink = 1;
                stat.st_blksize = 512;
                stat.st_blocks = sectors as i64;
                return Ok(());
            }
            *stat = Stat::empty();
            stat.st_mode = S_IFCHR | 0o666;
            stat.st_rdev = (1 << 8) | 3;
            stat.st_nlink = 1;
            stat.st_blksize = 4096;
            return Ok(());
        }
        if let Some(node) = proc_resolve(resolved.as_str(), self.pid) {
            *stat = Stat::empty();
            stat.st_blksize = 4096;
            match node {
                ProcNode::Dir | ProcNode::PidDir(_) => {
                    stat.st_mode = S_IFDIR | 0o755;
                    stat.st_size = 0;
                    stat.st_nlink = 2;
                }
                ProcNode::File(content) => {
                    stat.st_mode = S_IFREG | 0o444;
                    stat.st_size = content.len() as i64;
                    stat.st_nlink = 1;
                }
            }
            return Ok(());
        }
        fill_stat(stat, resolved.as_str())
    }

    pub fn access_path(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        let resolved = self.resolve(path);
        if proc_resolve(resolved.as_str(), self.pid).is_some() {
            if mode == 0 {
                return Ok(());
            }
            return self.check_access(0o444, 0, 0, mode);
        }
        let meta = root::lookup(resolved.as_str()).ok_or(ENOENT)?;
        self.check_access(meta.mode, meta.uid, meta.gid, mode)
    }

    /// `chmod(2)` on a path: permission bits only, through the UFS2 root.
    /// Only the owner (or root) may change a file's mode.
    pub fn chmod_path(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        let resolved = self.resolve(path);
        if let Some(meta) = root::lookup(resolved.as_str()) {
            if !self.privileged() && self.euid != meta.uid {
                return Err(EPERM);
            }
        }
        root::set_mode(resolved.as_str(), (mode & 0o7777) as u16).map_err(map_ufs_error)
    }

    /// `fchmod(2)` on an open file descriptor.
    pub fn fchmod(&mut self, fd: u64, mode: u32) -> Result<(), i64> {
        let id = self.fd_desc(fd)?;
        let kind = {
            let tables = TABLES.lock();
            tables.descs[id].kind.clone()
        };
        match kind {
            DescKind::File { path, .. } => {
                if let Some(meta) = root::lookup(path.as_str()) {
                    if !self.privileged() && self.euid != meta.uid {
                        return Err(EPERM);
                    }
                }
                root::set_mode(path.as_str(), (mode & 0o7777) as u16).map_err(map_ufs_error)
            }
            _ => Err(EINVAL),
        }
    }

    /// `chown(2)`: root may set any owner; the owner may change the group to
    /// a group it belongs to and may not change the user.
    pub fn chown_path(&mut self, path: &str, uid: i64, gid: i64) -> Result<(), i64> {
        let resolved = self.resolve(path);
        self.apply_chown(resolved.as_str(), uid, gid)
    }

    pub fn fchown(&mut self, fd: u64, uid: i64, gid: i64) -> Result<(), i64> {
        let id = self.fd_desc(fd)?;
        let path = {
            let tables = TABLES.lock();
            match &tables.descs[id].kind {
                DescKind::File { path, .. } => path.clone(),
                _ => return Err(EINVAL),
            }
        };
        self.apply_chown(path.as_str(), uid, gid)
    }

    fn apply_chown(&mut self, resolved: &str, uid: i64, gid: i64) -> Result<(), i64> {
        let meta = root::lookup(resolved).ok_or(ENOENT)?;
        if !self.privileged() {
            if self.euid != meta.uid {
                return Err(EPERM);
            }
            if uid >= 0 && uid as u32 != self.euid {
                return Err(EPERM);
            }
            if gid >= 0 && gid as u32 != self.egid && !self.groups.iter().any(|g| *g == gid as u32) {
                return Err(EPERM);
            }
        }
        let new_uid = if uid < 0 { None } else { Some(uid as u32) };
        let new_gid = if gid < 0 { None } else { Some(gid as u32) };
        root::set_owner(resolved, new_uid, new_gid).map_err(map_ufs_error)
    }

    /// `statfs(2)` on a path, serialized into the x86_64 `struct statfs`
    /// layout (112 bytes, fields are native longs).
    pub fn statfs_path(&mut self, path: &str, buffer: &mut [u8; STATFS_SIZE]) -> Result<(), i64> {
        let resolved = self.resolve(path);
        if root::lookup(resolved.as_str()).is_none()
            && proc_resolve(resolved.as_str(), self.pid).is_none()
        {
            return Err(ENOENT);
        }
        fill_statfs(buffer);
        Ok(())
    }

    /// `fstatfs(2)` on an open file descriptor.
    pub fn statfs_fd(&mut self, fd: u64, buffer: &mut [u8; STATFS_SIZE]) -> Result<(), i64> {
        let id = self.fd_desc(fd)?;
        let kind = {
            let tables = TABLES.lock();
            tables.descs[id].kind.clone()
        };
        match kind {
            DescKind::File { .. } | DescKind::ProcFile(_) => {
                fill_statfs(buffer);
                Ok(())
            }
            _ => Err(EINVAL),
        }
    }

    pub fn mkdir_path(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        let resolved = self.resolve(path);
        self.require_parent_access(resolved.as_str(), PERM_WRITE | PERM_EXEC)?;
        root::mkdir_owned(resolved.as_str(), (mode & 0o7777) as u16, self.euid, self.egid)
            .map_err(map_ufs_error)
    }

    pub fn unlink_path(&mut self, path: &str, flags: u64) -> Result<(), i64> {
        let resolved = self.resolve(path);
        let target = root::lookup(resolved.as_str());
        if flags & AT_REMOVEDIR != 0 {
            match &target {
                Some(meta) if meta.is_dir() => {}
                Some(_) => return Err(ENOTDIR),
                None => return Err(ENOENT),
            }
        }
        let target = target.ok_or(ENOENT)?;
        self.require_parent_access(resolved.as_str(), PERM_WRITE | PERM_EXEC)?;
        // Sticky directory: only the file owner, the directory owner or root
        // may remove an entry.
        let parent = Self::parent_path(resolved.as_str());
        if let Some(parent_meta) = root::lookup(parent.as_str()) {
            if parent_meta.mode & 0o1000 != 0
                && !self.privileged()
                && self.euid != target.uid
                && self.euid != parent_meta.uid
            {
                return Err(EPERM);
            }
        }
        root::unlink(resolved.as_str()).map_err(map_ufs_error)
    }

    pub fn getdents(&mut self, fd: u64, buffer: &mut [u8]) -> Result<usize, i64> {
        let id = self.fd_desc(fd)?;
        let (path, start) = {
            let tables = TABLES.lock();
            match &tables.descs[id].kind {
                DescKind::File { path, is_dir: true } => {
                    (path.clone(), tables.descs[id].dir_index)
                }
                DescKind::File { .. } => return Err(ENOTDIR),
                _ => return Err(ENOTDIR),
            }
        };
        let entries = if path == "dev" {
            root::dev_entries()
        } else if path == "proc" {
            proc_root_entries(&proc_snapshot())
        } else if path.starts_with("proc/") {
            // A per-process directory (numeric pid or `self`).
            alloc::vec![
                (String::from("status"), false),
                (String::from("cmdline"), false),
            ]
        } else {
            root::list_dir(path.as_str())
        };
        let mut written = 0usize;
        let mut index = start;
        for (position, (name, is_dir)) in entries.iter().enumerate().skip(start) {
            let name_bytes = name.as_bytes();
            let record_len = (19 + name_bytes.len() + 1 + 7) & !7;
            if written + record_len > buffer.len() {
                break;
            }
            let header = Dirent64Header {
                d_ino: position as u64 + 1,
                d_off: position as i64 + 1,
                d_reclen: record_len as u16,
                d_type: if *is_dir {
                DT_DIR
            } else if path == "dev" || path.starts_with("dev/") {
                let mut node = String::new();
                node.push_str(path.as_str());
                if !path.ends_with('/') {
                    node.push('/');
                }
                node.push_str(name.as_str());
                if root::is_dev_block(node.as_str()) {
                    DT_BLK
                } else {
                    DT_CHR
                }
            } else {
                DT_REG
            },
            };
            // SAFETY: the header is plain-old-data and the destination slice is
            // large enough for `record_len` bytes.
            unsafe {
                core::ptr::write_unaligned(
                    buffer.as_mut_ptr().add(written) as *mut Dirent64Header,
                    header,
                );
                core::ptr::write_bytes(
                    buffer.as_mut_ptr().add(written + 19),
                    0,
                    record_len - 19,
                );
                core::ptr::copy_nonoverlapping(
                    name_bytes.as_ptr(),
                    buffer.as_mut_ptr().add(written + 19),
                    name_bytes.len(),
                );
            }
            written += record_len;
            index = position + 1;
        }
        TABLES.lock().descs[id].dir_index = index;
        Ok(written)
    }

    // ------------------------------------------------------------------
    // Poll and wait
    // ------------------------------------------------------------------

    pub fn poll_revents(&mut self, fd: u64, events: i16) -> i16 {
        const POLLIN: i16 = 0x0001;
        const POLLOUT: i16 = 0x0004;
        const POLLERR: i16 = 0x0008;
        const POLLHUP: i16 = 0x0010;

        let Ok(id) = self.fd_desc(fd) else {
            return POLLERR;
        };
        let (kind, offset) = {
            let tables = TABLES.lock();
            (tables.descs[id].kind.clone(), tables.descs[id].offset)
        };
        let mut revents = 0i16;
        match kind {
            DescKind::Stdin => {
                if events & POLLIN != 0 && crate::console::input_ready() {
                    revents |= POLLIN;
                }
            }
            DescKind::Stdout | DescKind::Stderr => {
                if events & POLLOUT != 0 {
                    revents |= POLLOUT;
                }
            }
            DescKind::File { path, is_dir } => {
                if events & POLLOUT != 0 {
                    revents |= POLLOUT;
                }
                if events & POLLIN != 0 {
                    let ready = if is_dir {
                        true
                    } else {
                        root::lookup(path.as_str())
                            .map(|meta| (offset as u64) < meta.size)
                            .unwrap_or(false)
                    };
                    if ready {
                        revents |= POLLIN;
                    }
                }
            }
            DescKind::ProcFile(data) => {
                if events & POLLIN != 0 && offset < data.len() {
                    revents |= POLLIN;
                }
            }
            DescKind::PipeRead(pipe) => {
                let tables = TABLES.lock();
                let has_data = !tables.pipes[pipe].buffer.is_empty();
                let has_writers = tables.pipe_has_writers(pipe);
                if events & POLLIN != 0 && (has_data || !has_writers) {
                    revents |= POLLIN;
                }
                if !has_writers {
                    revents |= POLLHUP;
                }
            }
            DescKind::PipeWrite(pipe) => {
                let tables = TABLES.lock();
                if !tables.pipe_has_readers(pipe) {
                    revents |= POLLERR;
                } else if events & POLLOUT != 0
                    && tables.pipes[pipe].buffer.len() < PIPE_CAPACITY
                {
                    revents |= POLLOUT;
                }
            }
            DescKind::Block(_) | DescKind::Null | DescKind::Zero => {
                revents |= POLLIN | POLLOUT;
            }
        }
        revents
    }

    pub fn take_wait(&mut self) -> Option<(u64, i32)> {
        self.pending_wait.take()
    }

    // ------------------------------------------------------------------
    // brk / mmap
    // ------------------------------------------------------------------

    pub fn brk(&mut self, requested: u64) -> u64 {
        if requested == 0 {
            return self.heap_end;
        }
        if requested < self.heap_start || requested > USER_MMAP_BASE {
            return self.heap_end;
        }
        let target = (requested + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        if target > self.heap_end {
            for page in (self.heap_end..target).step_by(PAGE_SIZE as usize) {
                if self.ensure_page(page, true, self.pml4_phys).is_err() {
                    return self.heap_end;
                }
            }
        } else if target < self.heap_end {
            self.release_range(target, self.heap_end);
        }
        self.heap_end = target;
        target
    }

    pub fn mmap(
        &mut self,
        address: u64,
        length: u64,
        _prot: u64,
        flags: u64,
        fd: u64,
        _offset: u64,
    ) -> Result<u64, i64> {
        if length == 0 {
            return Err(EINVAL);
        }
        if flags & MAP_ANONYMOUS == 0 || fd != u64::MAX {
            return Err(ENODEV);
        }
        let size = length
            .checked_add(PAGE_SIZE - 1)
            .ok_or(ENOMEM)?
            & !(PAGE_SIZE - 1);
        let base = if flags & MAP_FIXED != 0 {
            if address % PAGE_SIZE != 0 {
                return Err(EINVAL);
            }
            address
        } else {
            self.mmap_next
        };
        let end = base.checked_add(size).ok_or(ENOMEM)?;
        if base < USER_MMAP_BASE || end > USER_MMAP_LIMIT {
            return Err(ENOMEM);
        }
        let pages = size / PAGE_SIZE;
        // The cooperative loader backs every mapping with physical frames up
        // front.  Reject a request that cannot fit instead of draining the
        // frame allocator and crashing the kernel later.
        let free = memory::stats()
            .map(|stats| stats.free_frames as u64)
            .unwrap_or(0);
        if pages > free.saturating_sub(MMAP_FRAME_RESERVE) {
            return Err(ENOMEM);
        }
        for page in (base..end).step_by(PAGE_SIZE as usize) {
            if paging::translate_user_in(page, self.pml4_phys).is_some() {
                return Err(ENOMEM);
            }
        }
        for page in (base..end).step_by(PAGE_SIZE as usize) {
            if self.ensure_page(page, true, self.pml4_phys).is_err() {
                // Roll back everything this call managed to map so a failed
                // large request leaves no partial mapping or leaked frames.
                self.release_range(base, end);
                return Err(ENOMEM);
            }
        }
        self.mmap_next = end;
        Ok(base)
    }

    pub fn munmap(&mut self, address: u64, length: u64) -> Result<(), i64> {
        if address % PAGE_SIZE != 0 {
            return Err(EINVAL);
        }
        let size = (length + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let end = address.checked_add(size).ok_or(EINVAL)?;
        self.release_range(address, end);
        Ok(())
    }

    fn release_range(&mut self, start: u64, end: u64) {
        let mut index = 0;
        while index < self.pages.len() {
            let rec = self.pages[index];
            if rec.virt >= start && rec.virt < end {
                self.pages.remove(index);
                if rec.mapped {
                    let _ = paging::unmap_page_in(rec.virt, self.pml4_phys);
                }
                if let Some(frame) = PhysFrame::from_address(rec.phys) {
                    let _ = memory::deallocate_frame(frame);
                }
            } else {
                index += 1;
            }
        }
    }
}

/// Fill an x86_64 `struct statfs` buffer from the live filesystem: the
/// writable UFS2 root once mounted, the read-only embedded initramfs before
/// that.  Field offsets follow the public UAPI layout:
///
/// | offset | field     |
/// |--------|-----------|
/// | 0      | f_type    |
/// | 8      | f_bsize   |
/// | 16     | f_blocks  |
/// | 24     | f_bfree   |
/// | 32     | f_bavail  |
/// | 40     | f_files   |
/// | 48     | f_ffree   |
/// | 56     | f_fsid    |
/// | 64     | f_namelen |
/// | 72     | f_frsize  |
fn fill_statfs(buffer: &mut [u8; STATFS_SIZE]) {
    buffer.fill(0);
    let mut put = |offset: usize, value: u64| {
        buffer[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    };
    // 'Z' 'O' 'L' 'D' as the fsid volume tag for both roots.
    const ZOLD_FSID: u64 = 0x444c_4f5a;
    if let Some(stats) = root::stats() {
        // UFS2: 8 KiB blocks; stats.free_blocks is counted in those blocks
        // and stats.bytes is the whole 16 MiB disk.
        const BLOCK: u64 = 8192;
        put(0, 0x1954_0119); // UFS2 magic (fs.h UFSMAGIC)
        put(8, BLOCK);
        put(16, stats.bytes as u64 / BLOCK);
        put(24, stats.free_blocks);
        put(32, stats.free_blocks);
        put(40, stats.free_inodes + (stats.files + stats.directories) as u64);
        put(48, stats.free_inodes);
        put(56, ZOLD_FSID);
        put(64, 255);
        put(72, BLOCK);
    } else {
        let mut total: u64 = 0;
        let mut count: u64 = 0;
        for entry in initramfs::archive_entries() {
            total += entry.data.len() as u64;
            count += 1;
        }
        put(0, ZOLD_FSID);
        put(8, 4096);
        put(16, total.div_ceil(4096));
        put(40, count);
        put(56, ZOLD_FSID);
        put(64, 255);
        put(72, 4096);
    }
}

fn fill_stat(stat: &mut Stat, path: &str) -> Result<(), i64> {
    let meta = root::lookup(path).ok_or(ENOENT)?;
    *stat = Stat::empty();
    stat.st_nlink = meta.nlink.max(1) as u64;
    stat.st_mode = u32::from(meta.mode & 0o177777);
    stat.st_uid = meta.uid;
    stat.st_gid = meta.gid;
    stat.st_size = meta.size as i64;
    stat.st_blocks = meta.blocks as i64;
    stat.st_blksize = 4096;
    Ok(())
}

/// Translate an internal UFS error into the Linux errno ABI.
fn map_ufs_error(error: crate::fs::ufs2::UfsError) -> i64 {
    use crate::fs::ufs2::UfsError;
    match error {
        UfsError::NotFound => ENOENT,
        UfsError::NotDirectory => ENOTDIR,
        UfsError::IsDirectory => EISDIR,
        UfsError::Exists => EEXIST,
        UfsError::NoSpace => ENOSPC,
        UfsError::ReadOnly => EROFS,
        UfsError::NameTooLong => ENAMETOOLONG,
        UfsError::Invalid => EINVAL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context_with(cwd: &str, root: &str) -> UserContext {
        let mut context = UserContext {
            pages: Vec::new(),
            fds: Vec::new(),
            cwd: String::from(cwd),
            root: String::from(root),
            heap_start: USER_HEAP_BASE,
            heap_end: USER_HEAP_BASE,
            mmap_next: USER_MMAP_BASE,
            fs_base: 0,
            pid: 1,
            ppid: 0,
            tgid: 1,
            state: ProcessState::Ready,
            kernel_stack_top: 0,
            ruid: 0,
            euid: 0,
            suid: 0,
            rgid: 0,
            egid: 0,
            sgid: 0,
            groups: Vec::new(),
            pending_wait: None,
            saved_regs: None,
            sig_mask: 0,
            sig_pending: 0,
            sig_actions: [SigAction::default(); 65],
            sig_altstack: SigAltStack::default(),
            pml4_phys: 0,
        };
        let _ = &mut context;
        context
    }

    #[test]
    fn resolve_absolute_and_relative_paths() {
        let root = context_with("/", "");
        assert_eq!(root.resolve("/bin/hello"), "bin/hello");
        assert_eq!(root.resolve("etc/motd"), "etc/motd");
        assert_eq!(root.resolve("/"), "");

        let bin = context_with("/bin", "");
        assert_eq!(bin.resolve("hello"), "bin/hello");
        assert_eq!(bin.resolve("../etc/motd"), "etc/motd");
        assert_eq!(bin.resolve("../../etc/motd"), "etc/motd");
    }

    #[test]
    fn resolve_confined_by_jail_root() {
        let jailed = context_with("/", "jail");
        assert_eq!(jailed.resolve("/bin/hello"), "jail/bin/hello");
        assert_eq!(jailed.resolve("../bin/hello"), "jail/bin/hello");

        let inner = context_with("/bin", "jail");
        assert_eq!(inner.resolve("hello"), "jail/bin/hello");
        assert_eq!(inner.resolve(".."), "jail");
    }

    #[test]
    fn proc_status_and_cmdline_content() {
        let info = ProcInfo {
            pid: 2,
            ppid: 1,
            cmdline: alloc::vec![String::from("/bin/ps"), String::from("-p"), String::from("1")],
        };
        let running = proc_status_content(&info, 2);
        let text = core::str::from_utf8(&running).unwrap();
        assert!(text.contains("Name:\tps\n"), "{text}");
        assert!(text.contains("State:\tR (running)"), "{text}");
        assert!(text.contains("Pid:\t2\n"), "{text}");
        assert!(text.contains("PPid:\t1\n"), "{text}");
        // A suspended parent reads as sleeping, not running.
        let parent = ProcInfo { pid: 1, ppid: 0, cmdline: alloc::vec![String::from("/bin/ksh")] };
        let parent_content = proc_status_content(&parent, 2);
        let text = core::str::from_utf8(&parent_content).unwrap();
        assert!(text.contains("State:\tS (sleeping)"), "{text}");
        assert_eq!(
            proc_cmdline_content(&info),
            Vec::from(&b"/bin/ps\x00-p\x001\x00"[..])
        );
    }

    #[test]
    fn proc_root_entries_and_pid_parsing() {
        let snapshot = alloc::vec![
            ProcInfo { pid: 1, ppid: 0, cmdline: alloc::vec![String::from("/bin/ksh")] },
            ProcInfo { pid: 2, ppid: 1, cmdline: alloc::vec![String::from("/bin/ps")] },
        ];
        let entries = proc_root_entries(&snapshot);
        assert_eq!(entries[0], (String::from("1"), true));
        assert_eq!(entries[1], (String::from("2"), true));
        assert_eq!(entries[2], (String::from("self"), true));
        assert_eq!(entries[3], (String::from("uptime"), false));
        assert_eq!(entries[4], (String::from("meminfo"), false));

        assert_eq!(parse_proc_pid("42"), Some(42));
        assert_eq!(parse_proc_pid(""), None);
        assert_eq!(parse_proc_pid("4x"), None);
        assert_eq!(parse_proc_pid("99999999999999999999999"), None);

        // Ordinary files whose names merely start with "proc" stay ordinary.
        assert!(proc_resolve("procfile", 1).is_none());
        assert!(proc_resolve("proc2/status", 1).is_none());
        assert!(matches!(proc_resolve("proc", 1), Some(ProcNode::Dir)));
        assert!(matches!(proc_resolve("proc/uptime", 1), Some(ProcNode::File(_))));
    }

    #[test]
    fn stack_top_is_page_aligned_and_below_user_top() {
        assert_eq!(USER_STACK_TOP % PAGE_SIZE, 0);
        assert!(USER_STACK_TOP < USER_TOP);
        assert!(USER_MMAP_LIMIT < USER_STACK_TOP);
    }
}
