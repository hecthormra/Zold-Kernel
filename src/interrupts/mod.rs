//! Interrupt and exception handling.
//!
//! Assembly stubs normalize every entry into an `InterruptFrame`; this module
//! dispatches CPU exceptions, hardware IRQs and the reserved syscall gate.

use crate::arch::x86_64::{disable_interrupts, enable_interrupts, gdt, idt, paging};
use crate::console;
use crate::drivers::{keyboard, pit};
use core::arch::{asm, global_asm};

global_asm!(include_str!("stubs.S"), options(att_syntax));

pub mod pic;

#[repr(C)]
pub struct InterruptFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error_code: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    /// User RSP/SS saved by `syscall`/`int` entry.  Only meaningful for
    /// ring-3 entries (vectors 0x80/0x81 and user exceptions); ring-0 entries
    /// do not push them.
    pub rsp: u64,
    pub ss: u64,
}

/// Install GDT/TSS, IDT and the devices that generate interrupts.
pub fn init() {
    gdt::init();
    idt::init();
    pic::init();
    pit::init();

    pic::unmask(0); // PIT
    pic::unmask(1); // keyboard

    crate::compat::linux::init();

    crate::println!("[irq] GDT/TSS loaded (kernel + user segments, IST1 for #DF)");
    crate::println!("[irq] IDT loaded: 32 exceptions, 16 IRQs, int 0x80 gate");
    crate::println!("[irq] PIC remapped to 0x20/0x28; PIT {} Hz; IRQ0/IRQ1 unmasked", pit::TICK_HZ);

    // SAFETY: all handlers and the PIC are ready.
    unsafe { crate::arch::x86_64::enable_interrupts() };
}

#[no_mangle]
pub extern "C" fn interrupt_dispatch(frame: *mut InterruptFrame) {
    // SAFETY: the assembly stubs pass a pointer to a complete frame on the
    // current stack; it lives until `iretq`.
    let frame = unsafe { &mut *frame };
    match frame.vector {
        0..=31 => handle_exception(frame),
        32..=47 => handle_irq((frame.vector - 32) as u8),
        vector if vector == idt::VECTOR_SYSCALL as u64 => {
            // int 0x80 carries the Zold-native ABI owned by the core kernel.
            crate::compat::linux::handle_native(frame);
        }
        vector if vector == crate::compat::linux::abi::VECTOR_LINUX_SYSCALL => {
            crate::compat::linux::handle(frame);
        }
        _ => handle_unknown(frame),
    }
}

fn handle_irq(irq: u8) {
    match irq {
        0 => pit::on_irq(),
        1 => keyboard::on_irq(),
        _ => {}
    }
    pic::eoi(irq);
}

fn handle_exception(frame: &InterruptFrame) {
    unsafe { disable_interrupts() };

    let vector = frame.vector as usize;

    // A fault raised at CPL3 belongs to the user program.  Terminate it instead
    // of taking down the kernel, mirroring the way Linux delivers SIGSEGV.
    if frame.cs & 3 == 3 {
        console::panic_print(format_args!(
            "\n[user] fatal {} at rip={:#018x} error={:#018x}\n",
            exception_name(vector),
            frame.rip,
            frame.error_code
        ));
        // SAFETY: the interrupted context is an active ring-3 process.
        unsafe { crate::arch::x86_64::exit_user_mode(128 + vector as i32) }
    }

    // Ring-0 page faults that are recoverable: a not-present direct-map
    // page is demand-mapped and execution resumes, while a registered
    // guard page (kernel stack or section boundary) is reported by name
    // before halting — neither can be recovered by mapping.
    if vector == 14 {
        let cr2: u64;
        // SAFETY: reading CR2 is side-effect free.
        unsafe { asm!("mov {}, cr2", out(reg) cr2, options(nomem, nostack, preserves_flags)) };
        match paging::guard_kind(cr2) {
            paging::GUARD_KIND_STACK => {
                console::panic_print(format_args!(
                    "\n[exception] kernel stack guard page hit at {:#018x} (stack overflow)\n",
                    cr2
                ));
                dump_frame(frame);
                crate::arch::x86_64::halt_forever()
            }
            paging::GUARD_KIND_SECTION => {
                console::panic_print(format_args!(
                    "\n[exception] kernel section guard page hit at {:#018x}\n",
                    cr2
                ));
                dump_frame(frame);
                crate::arch::x86_64::halt_forever()
            }
            _ => {}
        }
        if paging::try_demand_map_direct(cr2, crate::cpu::nx_enabled()) {
            // Restore the interrupt flag the faulting context had; the
            // stubs resume it with `iretq` once we return.
            if frame.rflags & 0x200 != 0 {
                // SAFETY: the interrupted context ran with interrupts on.
                unsafe { enable_interrupts() };
            }
            return;
        }
    }

    dump_frame(frame);
    console::panic_print(format_args!("            system halted\n"));
    crate::arch::x86_64::halt_forever()
}

fn dump_frame(frame: &InterruptFrame) {
    let vector = frame.vector as usize;
    console::panic_print(format_args!(
        "\n[exception] {} (vector {}) error={:#018x} rip={:#018x} cs={:#x} rflags={:#018x}\n",
        exception_name(vector),
        vector,
        frame.error_code,
        frame.rip,
        frame.cs,
        frame.rflags
    ));
    console::panic_print(format_args!(
        "            rax={:#018x} rbx={:#018x} rcx={:#018x} rdx={:#018x}\n",
        frame.rax, frame.rbx, frame.rcx, frame.rdx
    ));
    if vector == 14 {
        let cr2: u64;
        // SAFETY: reading CR2 is side-effect free.
        unsafe { asm!("mov {}, cr2", out(reg) cr2, options(nomem, nostack, preserves_flags)) };
        console::panic_print(format_args!(
            "            page fault address={:#018x} present={} write={} user={} reserved={} fetch={}\n",
            cr2,
            frame.error_code & 1 != 0,
            frame.error_code & 2 != 0,
            frame.error_code & 4 != 0,
            frame.error_code & 8 != 0,
            frame.error_code & 16 != 0
        ));
        let _ = paging::translate(cr2);
    }
}

fn handle_unknown(frame: &InterruptFrame) -> ! {
    console::panic_print(format_args!(
        "\n[interrupt] unknown vector {:#x} rip={:#018x}\n",
        frame.vector, frame.rip
    ));
    crate::arch::x86_64::halt_forever()
}

fn exception_name(vector: usize) -> &'static str {
    const NAMES: [&str; 32] = [
        "divide error",
        "debug",
        "non-maskable interrupt",
        "breakpoint",
        "overflow",
        "bound range exceeded",
        "invalid opcode",
        "device not available",
        "double fault",
        "coprocessor segment overrun",
        "invalid TSS",
        "segment not present",
        "stack-segment fault",
        "general protection fault",
        "page fault",
        "reserved",
        "x87 floating-point exception",
        "alignment check",
        "machine check",
        "SIMD floating-point exception",
        "virtualization exception",
        "control protection exception",
        "reserved",
        "reserved",
        "reserved",
        "reserved",
        "reserved",
        "reserved",
        "hypervisor injection exception",
        "VMM communication exception",
        "security exception",
        "reserved",
    ];
    NAMES.get(vector).copied().unwrap_or("unknown")
}
