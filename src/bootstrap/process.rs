//! A cooperative kernel-mode process.
//!
//! The bootstrap process is not a user-space task yet: it owns a dedicated
//! kernel stack and runs with full privileges.  The abstraction is deliberately
//! small so that a later milestone can replace the context switch with a real
//! ring-3 transition without rewriting the bootstrap logic.

use crate::arch::x86_64::switch_to_stack;

pub struct Process {
    name: &'static str,
    stack_top: u64,
    entry: extern "C" fn() -> !,
}

impl Process {
    /// Build a process from a stack region and an entry point.
    ///
    /// The stack is not copied; the region must outlive the process and must
    /// not be used by anything else.
    pub fn new(name: &'static str, stack: &mut [u8], entry: extern "C" fn() -> !) -> Self {
        let stack_top = ((stack.as_mut_ptr() as u64) + stack.len() as u64) & !0xF;
        Self {
            name,
            stack_top,
            entry,
        }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn stack_top(&self) -> u64 {
        self.stack_top
    }

    /// Transfer control to the process on its own stack.  Never returns.
    pub fn start(&self) -> ! {
        // SAFETY: the stack region is exclusively owned by this process and the
        // entry point is required to diverge.
        unsafe { switch_to_stack(self.stack_top, self.entry) }
    }
}
