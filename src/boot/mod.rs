//! Architecture-independent entry glue, boot hand-off and Multiboot2 data.
//!
//! The actual 32-bit trampoline is written in `entry.S`; it is pulled into the
//! crate with `global_asm!` so the project remains a single Rust compilation
//! unit and does not need a separate assembler step.

use crate::boot::multiboot::{MemoryRegion, ParseError};
use core::arch::global_asm;

pub mod multiboot;

global_asm!(include_str!("entry.S"), options(att_syntax));

pub const MULTIBOOT2_BOOT_MAGIC: u32 = 0x36D7_6289;

/// Physical address of the higher-half direct map base.
pub const KERNEL_VMA: u64 = 0xFFFF_8000_0000_0000;

pub const MAX_MEMORY_REGIONS: usize = 64;
pub const MAX_MODULES: usize = 8;

/// Convert a physical address below 4 GiB to its direct-map alias.
#[inline]
pub const fn phys_to_virt(phys: u64) -> u64 {
    KERNEL_VMA + phys
}

#[derive(Clone, Copy, Debug)]
pub enum BootError {
    BadInfoSize(u32),
    Parse(ParseError),
    TooManyMemoryRegions,
    TooManyModules,
    BadModule,
}

/// Linear framebuffer description from Multiboot2 tag 8 (present when the
/// bootloader is `zold-loader-efi`, which passes the GOP framebuffer).
#[derive(Clone, Copy, Debug)]
pub struct FramebufferInfo {
    pub addr: u64,
    pub pitch: u32,
    pub width: u32,
    pub height: u32,
    pub bpp: u8,
    pub fb_type: u8,
    pub red_pos: u8,
    pub red_size: u8,
    pub green_pos: u8,
    pub green_size: u8,
    pub blue_pos: u8,
    pub blue_size: u8,
}

/// Everything copied out of the Multiboot2 information before the low
/// identity map is removed.
#[derive(Clone, Copy)]
pub struct BootData {
    pub loader_name: [u8; 64],
    pub loader_len: usize,
    pub mem_lower_kib: u32,
    pub mem_upper_kib: u32,
    pub regions: [MemoryRegion; MAX_MEMORY_REGIONS],
    pub region_count: usize,
    pub modules: [(u64, u64); MAX_MODULES],
    pub module_count: usize,
    pub info_start: u64,
    pub info_end: u64,
    pub framebuffer: Option<FramebufferInfo>,
    /// Physical address of the RSDP, if passed by the bootloader via the
    /// Multiboot2 ACPI tag (tag 14).  None when the bootloader does not
    /// provide it; the kernel then falls back to scanning legacy BIOS areas.
    pub rsdp_phys: Option<u64>,
}

impl BootData {
    pub const fn empty() -> Self {
        Self {
            loader_name: [0; 64],
            loader_len: 0,
            mem_lower_kib: 0,
            mem_upper_kib: 0,
            regions: [MemoryRegion::empty(); MAX_MEMORY_REGIONS],
            region_count: 0,
            modules: [(0, 0); MAX_MODULES],
            module_count: 0,
            info_start: 0,
            info_end: 0,
            framebuffer: None,
            rsdp_phys: None,
        }
    }

    pub fn loader(&self) -> &str {
        core::str::from_utf8(&self.loader_name[..self.loader_len]).unwrap_or("<invalid>")
    }

    pub fn memory_regions(&self) -> &[MemoryRegion] {
        &self.regions[..self.region_count]
    }

    pub fn module_ranges(&self) -> &[(u64, u64)] {
        &self.modules[..self.module_count]
    }
}
