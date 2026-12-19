//! Zold-Kernel — freestanding x86_64 bootstrap kernel for ZoldOS.

#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), no_main)]
#![deny(unsafe_op_in_unsafe_fn)]
// The bootstrap kernel intentionally defines staged APIs (user segments, extra
// page-table bits, future syscall plumbing) that later milestones consume.
#![allow(dead_code)]

extern crate alloc;

mod acpi;
mod arch;
mod boot;
mod bootstrap;
mod compat;
mod console;
mod cpu;
mod drivers;
mod fs;
mod interrupts;
mod kernel;
mod memory;
mod panic;
mod sync;

/// 64-bit Rust entry point.  Called by the assembly trampoline with the
/// Multiboot2 magic in the first argument and the physical info pointer in the
/// second argument.
#[cfg(not(test))]
#[no_mangle]
pub extern "C" fn _start64(magic: u32, info_ptr: u32) -> ! {
    kernel::boot(magic, info_ptr)
}
