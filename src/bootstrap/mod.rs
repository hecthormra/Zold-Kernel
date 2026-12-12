//! Bootstrap sequence and the first kernel process.
//!
//! After the architecture, memory manager and interrupt controller are ready,
//! the kernel starts a single cooperative process on a dedicated stack.  That
//! process runs integrated self-tests and then the diagnostic shell.  Moving to
//! ring 3 later will replace only the context switch, not the bootstrap logic.

pub mod process;
pub mod selftest;
pub mod shell;

use crate::println;

/// Dedicated stack for the first process.  It is part of the kernel image and
/// therefore already mapped.
const PROCESS_STACK_SIZE: usize = 64 * 1024;

#[repr(align(16))]
struct ProcessStack([u8; PROCESS_STACK_SIZE]);

static mut PROCESS_STACK: ProcessStack = ProcessStack([0; PROCESS_STACK_SIZE]);

/// Enter the bootstrap process.  Never returns.
pub fn run() -> ! {
    println!();
    println!("[init] preparing first kernel process");

    // SAFETY: the stack is static storage owned exclusively by this process and
    // is never used again by the boot path.
    let stack = unsafe { &mut *core::ptr::addr_of_mut!(PROCESS_STACK) };
    let process = process::Process::new("bootstrap", &mut stack.0, process_main);

    println!(
        "[init] process '{}' stack top={:#018x} size={} KiB",
        process.name(),
        process.stack_top(),
        PROCESS_STACK_SIZE / 1024
    );
    process.start()
}

/// Entry point of the first process.
extern "C" fn process_main() -> ! {
    println!("[init] process 'bootstrap' is executing on its own stack");

    let report = selftest::run();
    if report.failed != 0 {
        panic!("{} integrated self-test(s) failed", report.failed);
    }

    println!("[boot] stage 4 alive: bootstrap process + shell ready");
    shell::run(&[
        "version",
        "mem",
        "uptime",
        "ufsinfo",
        "ufstest",
        "run /bin/kinit",
        "run /bin/hello",
    ])
}
