//! Architecture abstraction layer.
//!
//! Only `x86_64` is implemented for now.  Every hardware-specific operation is
//! kept below this module so that a second architecture can be added without
//! touching the kernel's bootstrap logic.

pub mod x86_64;
