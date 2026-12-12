//! Userspace-facing compatibility layers.
//!
//! The Zold core (`kernel/`, `memory/`, `drivers/`) does not depend on any
//! Linux source code.  `compat::linux` reimplements the public x86_64 Linux
//! system-call ABI in Rust so that native Zold programs and, in the future,
//! unported Linux programs can run against the same kernel.

pub mod linux;
