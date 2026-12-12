//! Panic handling: report and stop.  There is no recovery path yet.

#[cfg(not(test))]
use core::panic::PanicInfo;

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    unsafe { crate::arch::x86_64::disable_interrupts() };
    crate::console::panic_print(format_args!("\n*** ZOLD-KERNEL PANIC ***\n{}\n", info));
    crate::console::panic_print(format_args!("system halted\n"));
    crate::arch::x86_64::halt_forever()
}
