//! x86_64-specific primitives.

pub mod gdt;
pub mod idt;
pub mod mem;
pub mod paging;
pub mod port;

use core::arch::{asm, global_asm};

// Switch to a new stack and call an entry point.  Written in assembly because
// Rust cannot express replacing RSP safely.  Intel syntax matches the default
// for `global_asm!`.
global_asm!(
    ".section .text",
    ".global zold_call_on_stack",
    ".type zold_call_on_stack, @function",
    "zold_call_on_stack:",
    "    mov rsp, rdi",
    "    call rsi",
    "    ud2",
    ".size zold_call_on_stack, . - zold_call_on_stack",
);

// Enter ring 3 and return when the user process executes the exit syscall.
//
// The kernel context is the Rust caller of `zold_enter_user`: its RSP and
// callee-saved registers are stored in the kernel image.  `zold_user_exit`
// abandons the syscall stack and resumes that exact context.  This keeps the
// bootstrap process synchronous: `run_user` loads, executes and waits for the
// program without a scheduler.
global_asm!(
    ".section .text",
    ".global zold_enter_user",
    ".type zold_enter_user, @function",
    "zold_enter_user:",
    "    push rbp",
    "    push rbx",
    "    push r12",
    "    push r13",
    "    push r14",
    "    push r15",
    "    mov [rip + zold_kernel_rsp], rsp",
    "    mov ax, 0x23",
    "    mov ds, ax",
    "    mov es, ax",
    "    push 0x23",          // user SS
    "    push rsi",           // user RSP
    "    push 0x202",         // RFLAGS: IF=1
    "    push 0x1B",          // user CS
    "    push rdi",           // user RIP
    "    iretq",
    ".size zold_enter_user, . - zold_enter_user",

    ".global zold_user_exit",    ".type zold_user_exit, @function",
    "zold_user_exit:",
    "    cli",
    "    mov rsp, [rip + zold_kernel_rsp]",
    "    mov rax, rdi",       // exit status is the return value
    "    mov cx, 0x10",
    "    mov ds, cx",
    "    mov es, cx",
    "    pop r15",
    "    pop r14",
    "    pop r13",
    "    pop r12",
    "    pop rbx",
    "    pop rbp",
    "    sti",
    "    ret",
    ".size zold_user_exit, . - zold_user_exit",

    ".section .bss",
    ".align 8",
    "zold_kernel_rsp:",
    "    .quad 0",
);

// Enter ring 3 with a full register snapshot (fork resume path).
//
// Same kernel-context contract as `zold_enter_user`, but every general
// register is loaded from the `UserRegs` struct pointed to by RDI before the
// `iretq`.  The IRET frame is built on the kernel stack first; RSP itself is
// only switched by the `iretq` popping the saved user RSP.
global_asm!(
    ".section .text",
    ".global zold_enter_user_regs",
    ".type zold_enter_user_regs, @function",
    "zold_enter_user_regs:",
    "    push rbp",
    "    push rbx",
    "    push r12",
    "    push r13",
    "    push r14",
    "    push r15",
    "    mov [rip + zold_kernel_rsp], rsp",
    "    mov rax, [rdi + 8]",      // user RSP
    "    push 0x23",               // user SS
    "    push rax",                // user RSP
    "    push 0x202",              // RFLAGS: IF=1
    "    push 0x1B",               // user CS
    "    mov rax, [rdi]",          // user RIP
    "    push rax",
    "    mov rbx, [rdi + 24]",
    "    mov rcx, [rdi + 32]",
    "    mov rdx, [rdi + 40]",
    "    mov rsi, [rdi + 48]",
    "    mov r8, [rdi + 72]",
    "    mov r9, [rdi + 80]",
    "    mov r10, [rdi + 88]",
    "    mov r11, [rdi + 96]",
    "    mov r12, [rdi + 104]",
    "    mov r13, [rdi + 112]",
    "    mov r14, [rdi + 120]",
    "    mov r15, [rdi + 128]",
    "    mov rbp, [rdi + 64]",
    "    mov rax, [rdi + 16]",
    "    mov rdi, [rdi + 56]",
    "    iretq",
    ".size zold_enter_user_regs, . - zold_enter_user_regs",
);

extern "C" {
    fn zold_call_on_stack(stack_top: u64, entry: extern "C" fn() -> !) -> !;
    fn zold_enter_user(entry: u64, stack_top: u64) -> i32;
    fn zold_enter_user_regs(regs: *const UserRegs) -> i32;
    fn zold_user_exit(code: i32) -> !;
}

/// Abandon the current stack and start executing `entry` on `stack_top`.
///
/// # Safety
/// `stack_top` must point to the top of a writable, mapped stack that is not in
/// use, and `entry` must never return.
pub unsafe fn switch_to_stack(stack_top: u64, entry: extern "C" fn() -> !) -> ! {
    // SAFETY: the caller guarantees a valid stack and a diverging entry point.
    unsafe { zold_call_on_stack(stack_top, entry) }
}

/// Enter ring 3 at `entry` with `stack_top`.
///
/// Returns the exit status when the user program invokes the exit syscall.
///
/// # Safety
/// The entry point and stack must be mapped with `PTE_USER`, and the user
/// program must eventually call exit or the kernel will not regain control.
pub unsafe fn enter_user_mode(entry: u64, stack_top: u64) -> i32 {
    // SAFETY: the caller guarantees a valid user address space.
    unsafe { zold_enter_user(entry, stack_top) }
}

/// Abandon the current syscall frame and resume the kernel context that called
/// [`enter_user_mode`].  Never returns to the syscall handler.
///
/// # Safety
/// Must only be called from the syscall dispatcher while a user process is
/// active.
pub unsafe fn exit_user_mode(code: i32) -> ! {
    // SAFETY: the caller is the syscall handler for an active user process.
    unsafe { zold_user_exit(code) }
}

/// Complete user register snapshot used to resume a process after `fork`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UserRegs {
    pub rip: u64,
    pub rsp: u64,
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
}

/// Enter ring 3 with every general register taken from `regs`.
///
/// Returns the exit status when the user program invokes the exit syscall.
/// Used to resume a parent suspended by `fork` and to start its child.
///
/// # Safety
/// `regs.rip`/`regs.rsp` must be mapped with `PTE_USER`, and the program must
/// eventually exit or `execve`.
pub unsafe fn enter_user_regs(regs: &UserRegs) -> i32 {
    // SAFETY: the caller guarantees a valid user address space and snapshot.
    unsafe { zold_enter_user_regs(regs) }
}

/// Disable maskable interrupts on the current CPU.
#[inline]
pub unsafe fn disable_interrupts() {
    // SAFETY: cli only changes the current CPU's interrupt flag.
    unsafe { asm!("cli", options(nomem, nostack, preserves_flags)) };
}

/// Enable maskable interrupts on the current CPU.
#[inline]
pub unsafe fn enable_interrupts() {
    // SAFETY: sti only changes the current CPU's interrupt flag.
    unsafe { asm!("sti", options(nomem, nostack, preserves_flags)) };
}

/// Return the current interrupt flag without changing it.
#[inline]
pub fn interrupts_enabled() -> bool {
    let flags: u64;
    // SAFETY: pushfq/pop only touch the stack and a general register.
    unsafe { asm!("pushfq; pop {}", out(reg) flags, options(nomem, preserves_flags)) };
    flags & (1 << 9) != 0
}

/// Stop the CPU forever.  Interrupts are disabled first so a timer cannot wake
/// the machine out of the final halt loop.
pub fn halt_forever() -> ! {
    // SAFETY: the kernel deliberately stops here.
    unsafe {
        disable_interrupts();
        loop {
            asm!("hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

/// Power off via ACPI PM1a control register (QEMU and most real hardware).
/// Falls back to the ISA debug exit port (QEMU `-device isa-debug-exit`),
/// then to a halt loop.
pub fn qemu_exit(_success: bool) -> ! {
    // SAFETY: port I/O is privileged; this runs in kernel mode.
    unsafe {
        // ACPI PM1a_CNT at 0x604 (QEMU default): SLP_TYPa(5) | SLP_EN.
        asm!("out dx, ax", in("dx") 0x604u16, in("ax") 0x3400u16,
             options(nomem, nostack, preserves_flags));
        // ISA debug exit (QEMU with -device isa-debug-exit,iobase=0xf4).
        asm!("out dx, ax", in("dx") 0xF4u16, in("ax") 0x10u16,
             options(nomem, nostack, preserves_flags));
    }
    halt_forever()
}

/// Reboot via the keyboard controller (8042) reset command.  Falls back to a
/// triple fault (which resets most BIOS/UEFI virtual machines).
pub fn reboot() -> ! {
    // SAFETY: port I/O is privileged; this runs in kernel mode.
    unsafe {
        // Disable interrupts and wait for the 8042 input buffer to clear.
        disable_interrupts();
        let mut ready = false;
        for _ in 0..100_000 {
            let status: u8;
            asm!("in al, dx", out("al") status, in("dx") 0x64u16, options(nomem, nostack, preserves_flags));
            if status & 0x02 == 0 {
                ready = true;
                break;
            }
            core::hint::spin_loop();
        }
        if ready {
            asm!("out dx, al", in("dx") 0x64u16, in("al") 0xFEu8, options(nomem, nostack, preserves_flags));
        }
    }
    // Fallback: cause a triple fault by firing INT without a valid IDT.
    // SAFETY: intentionally invalid; this is the last instruction before reset.
    unsafe {
        asm!("int 0xff", options(nomem, nostack));
    }
    halt_forever()
}

/// Read a model-specific register.
#[inline]
pub unsafe fn rdmsr(msr: u32) -> u64 {
    let low: u32;
    let high: u32;
    // SAFETY: reading an MSR is a privileged, side-effect-free operation.
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((high as u64) << 32) | low as u64
}

/// Write a model-specific register.
#[inline]
pub unsafe fn wrmsr(msr: u32, value: u64) {
    // SAFETY: the caller guarantees the MSR and value are valid.
    unsafe {
        asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") value as u32,
            in("edx") (value >> 32) as u32,
            options(nomem, nostack, preserves_flags)
        );
    }
}
