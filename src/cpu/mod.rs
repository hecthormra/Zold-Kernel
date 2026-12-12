//! Processor identification and early CPU feature setup.

use crate::arch::x86_64::{rdmsr, wrmsr};
use core::arch::x86_64::__cpuid;
use core::sync::atomic::{AtomicBool, Ordering};

const IA32_EFER: u32 = 0xC000_0080;
const EFER_NXE: u64 = 1 << 11;
const CR0_WP: u64 = 1 << 16;
const CR0_EM: u64 = 1 << 2;
const CR0_MP: u64 = 1 << 1;
const CR4_OSFXSR: u64 = 1 << 9;
const CR4_OSXMMEXCPT: u64 = 1 << 10;

static NX_ENABLED: AtomicBool = AtomicBool::new(false);
static SYSCALL_ENABLED: AtomicBool = AtomicBool::new(false);

fn cpuid(leaf: u32) -> core::arch::x86_64::CpuidResult {
    __cpuid(leaf)
}

pub fn nx_enabled() -> bool {
    NX_ENABLED.load(Ordering::Relaxed)
}

/// True when the CPU implements the `syscall`/`sysret` instruction pair.
pub fn syscall_enabled() -> bool {
    SYSCALL_ENABLED.load(Ordering::Relaxed)
}

fn vendor_string() -> [u8; 12] {
    let r = cpuid(0);
    let mut out = [0u8; 12];
    out[0..4].copy_from_slice(&r.ebx.to_le_bytes());
    out[4..8].copy_from_slice(&r.edx.to_le_bytes());
    out[8..12].copy_from_slice(&r.ecx.to_le_bytes());
    out
}

fn brand_string() -> [u8; 48] {
    let mut out = [0u8; 48];
    let mut leaf = 0x8000_0002u32;
    for chunk in out.chunks_mut(16) {
        let r = cpuid(leaf);
        chunk[0..4].copy_from_slice(&r.eax.to_le_bytes());
        chunk[4..8].copy_from_slice(&r.ebx.to_le_bytes());
        chunk[8..12].copy_from_slice(&r.ecx.to_le_bytes());
        chunk[12..16].copy_from_slice(&r.edx.to_le_bytes());
        leaf += 1;
    }
    out
}

fn trim_ascii(bytes: &[u8]) -> &str {
    let start = bytes.iter().position(|&b| b != 0 && b != b' ').unwrap_or(bytes.len());
    let end = bytes.iter().rposition(|&b| b != 0 && b != b' ').map_or(start, |i| i + 1);
    core::str::from_utf8(&bytes[start..end]).unwrap_or("<invalid>")
}

/// Enable features the rest of the kernel relies on, then report the CPU.
pub fn init() {
    let ext = cpuid(0x8000_0001);
    let has_nx = ext.edx & (1 << 20) != 0;

    unsafe {
        // Turn on supervisor write protection: read-only kernel pages must stay
        // read-only even while CPL=0.
        let cr0: u64;
        core::arch::asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        let cr0 = (cr0 | CR0_WP | CR0_MP) & !CR0_EM;
        core::arch::asm!("mov cr0, {}", in(reg) cr0, options(nomem, nostack, preserves_flags));

        // Allow SSE state to be saved/restored by the interrupt stubs and make
        // sure FPU instructions are enabled before any Rust code uses them.
        let cr4: u64;
        core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        core::arch::asm!(
            "mov cr4, {}",
            in(reg) cr4 | CR4_OSFXSR | CR4_OSXMMEXCPT,
            options(nomem, nostack, preserves_flags)
        );

        if has_nx {
            wrmsr(IA32_EFER, rdmsr(IA32_EFER) | EFER_NXE);
        }
    }
    NX_ENABLED.store(has_nx, Ordering::Relaxed);

    let leaf1 = cpuid(1);
    let ext = cpuid(0x8000_0001);
    let has_syscall = ext.edx & (1 << 11) != 0;
    SYSCALL_ENABLED.store(has_syscall, Ordering::Relaxed);

    crate::println!(
        "[cpu] vendor: {}",
        trim_ascii(&vendor_string())
    );
    crate::println!(
        "[cpu] model:  {}",
        trim_ascii(&brand_string())
    );
    crate::println!(
        "[cpu] features: long_mode=yes sse={} sse2={} apic={} tsc={} nx={} syscall={}",
        bit(leaf1.edx, 25),
        bit(leaf1.edx, 26),
        bit(leaf1.edx, 9),
        bit(leaf1.edx, 4),
        has_nx,
        has_syscall,
    );

    if has_nx {
        crate::println!("[cpu] NX (no-execute) enabled");
    } else {
        crate::println!("[cpu] NX not available: page permissions will be weaker");
    }

    // APIC is reported but intentionally unused: the bootstrap uses the legacy
    // 8259 PIC, which is simpler on the reference QEMU machine.
    let _ = ext;
}

fn bit(value: u32, index: u32) -> &'static str {
    if value & (1 << index) != 0 {
        "yes"
    } else {
        "no"
    }
}
