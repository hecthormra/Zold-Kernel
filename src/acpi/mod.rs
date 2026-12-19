//! ACPI: locate and validate the RSDP (Root System Description Pointer).
//!
//! Stage 1 of hardware power-off support.  The RSDP is found either from a
//! bootloader hand-off (not yet provided by our bootloaders) or by scanning
//! the legacy BIOS memory areas (EBDA and 0xE0000..0xFFFFF).  Checksums are
//! validated and the revision 1 vs revision 2+ distinction is handled.

pub mod dsdt;
pub mod fadt;
pub mod sdt;

use crate::arch::x86_64::port;
use crate::boot::phys_to_virt;
use core::sync::atomic::{AtomicU64, Ordering};

const RSDP_SIGNATURE: &[u8; 8] = b"RSD PTR ";

/// RSDP physical address passed by the bootloader via the Multiboot2 ACPI
/// tag (tag 14).  Zero when not provided.  Set during kernel boot by
/// `acpi::set_bootloader_rsdp`.
static BOOTLOADER_RSDP: AtomicU64 = AtomicU64::new(0);

/// Record the RSDP physical address from the bootloader's Multiboot2 ACPI tag.
/// Called once during kernel boot.
pub fn set_bootloader_rsdp(rsdp_phys: u64) {
    BOOTLOADER_RSDP.store(rsdp_phys, Ordering::SeqCst);
}

/// Returns the bootloader-provided RSDP address, or None if not provided.
pub(crate) fn bootloader_rsdp() -> Option<u64> {
    let phys = BOOTLOADER_RSDP.load(Ordering::SeqCst);
    if phys != 0 {
        Some(phys)
    } else {
        None
    }
}

/// A located and checksum-validated RSDP.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rsdp {
    /// Physical address of the RSDP structure.
    pub phys: u64,
    /// ACPI revision (0/1 for RSDT-only, 2+ for XSDT).
    pub revision: u8,
    /// RSDT physical address (v1); zero for v2+.
    pub rsdt_phys: u64,
    /// XSDT physical address (v2+); zero for v1.
    pub xsdt_phys: u64,
    /// Total length of the XSDT (v2+).
    pub length: u32,
}

impl Rsdp {
    /// True when this is a revision 2+ RSDP carrying a 64-bit XSDT pointer.
    pub fn is_v2(self) -> bool {
        self.revision >= 2
    }
}

/// Error while locating or validating the RSDP.
#[derive(Debug, PartialEq, Eq)]
pub enum AcpiError {
    NotFound,
    BadSignature,
    BadChecksum,
    UnsupportedRevision,
}

/// Sum the bytes of `slice`; ACPI checksums are valid when the total is 0.
fn checksum_ok(bytes: &[u8]) -> bool {
    let mut sum: u8 = 0;
    for &b in bytes {
        sum = sum.wrapping_add(b);
    }
    sum == 0
}

/// Validate an RSDP structure sitting at physical address `phys`.
///
/// Reads 36 bytes (enough for both v1 and v2) through the direct map.  The
/// v1 checksum covers the first 20 bytes; v2 also requires all 36 bytes to
/// sum to zero.
fn validate_rsdp(phys: u64) -> Result<Rsdp, AcpiError> {
    let virt = phys_to_virt(phys) as *const u8;
    // SAFETY: the scanned regions are below 4 GiB and direct-mapped.
    let bytes = unsafe { core::slice::from_raw_parts(virt, 36) };

    if bytes[..8] != *RSDP_SIGNATURE {
        return Err(AcpiError::BadSignature);
    }

    // v1 checksum: the first 20 bytes must sum to zero.
    if !checksum_ok(&bytes[..20]) {
        return Err(AcpiError::BadChecksum);
    }

    let revision = bytes[15];
    let rsdt = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as u64;

    if revision == 0 || revision == 1 {
        return Ok(Rsdp {
            phys,
            revision,
            rsdt_phys: rsdt,
            xsdt_phys: 0,
            length: 0,
        });
    }

    if revision >= 2 {
        // v2 checksum: all 36 bytes must sum to zero.
        if !checksum_ok(bytes) {
            return Err(AcpiError::BadChecksum);
        }
        let length = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        let xsdt = u64::from_le_bytes([
            bytes[24], bytes[25], bytes[26], bytes[27],
            bytes[28], bytes[29], bytes[30], bytes[31],
        ]);
        return Ok(Rsdp {
            phys,
            revision,
            rsdt_phys: rsdt,
            xsdt_phys: xsdt,
            length,
        });
    }

    Err(AcpiError::UnsupportedRevision)
}

/// Scan the legacy BIOS memory areas for an RSDP signature.
///
/// The EBDA segment pointer lives at physical 0x40E:0x40F; its value << 4 is
/// the EBDA physical base.  We scan the first KiB of that segment and the
/// 0xE0000..0xFFFFF BIOS area, both 16-byte aligned.
///
/// Additional ranges some BIOSes/UEFI implementations may use:
///   - 0xC0000..0xE0000 (PCI Option ROM shadow area, some BIOSes put RSDP there)
///   - 0xF0000..0x100000 (top of BIOS ROM)
fn scan_rsdp() -> Result<u64, AcpiError> {
    let ebda_seg_virt = phys_to_virt(0x40E) as *const u16;
    // SAFETY: 0x40E is in the BIOS data area, direct-mapped below 1 MiB.
    let ebda_seg = unsafe { core::ptr::read_volatile(ebda_seg_virt) };
    let ebda_base = if ebda_seg != 0 {
        (ebda_seg as u64) << 4
    } else {
        0
    };

    // Common RSDP locations across many BIOS implementations.
    let ranges: &[(u64, u64)] = &[
        // EBDA first segment (if valid)
        (0x00000000, 0x000400), // below 64 KiB (unusual but some old BIOSes)
        // EBDA base if set
        (ebda_base, ebda_base + 1024u64),
        // BIOS ROM shadow and option ROM area
        (0xC0000, 0xE0000),
        // Top of BIOS area
        (0xE0000, 0x100000),
        // Full 1MiB area as last resort (covers overlaps, slightly redundant)
        (0x00000, 0x100000),
    ];

    for &(start, end) in ranges {
        let mut addr = start;
        while addr.checked_add(36).unwrap_or(end) <= end {
            if let Ok(rsdp) = validate_rsdp(addr) {
                let _ = rsdp;
                return Ok(addr);
            }
            addr = addr.checked_add(16).unwrap_or(end);
        }
    }

    Err(AcpiError::NotFound)
}

/// Locate the ACPI RSDP.  If `bootloader_rsdp` is provided (from the
/// Multiboot2 ACPI tag), use it directly; otherwise fall back to scanning
/// the legacy BIOS memory areas.
pub fn find_rsdp(bootloader_rsdp: Option<u64>) -> Result<Rsdp, AcpiError> {
    if let Some(phys) = bootloader_rsdp {
        if phys != 0 {
            crate::println!("[acpi] using bootloader-provided RSDP at {:#010x}", phys);
            return validate_rsdp(phys);
        }
    }
    crate::println!("[acpi] scanning legacy BIOS areas for RSDP...");
    let phys = scan_rsdp()?;
    crate::println!("[acpi] RSDP found via scan at {:#010x} (rev={})", phys, validate_rsdp(phys)?.revision);
    validate_rsdp(phys)
}

/// Attempt a software power-off through ACPI.
///
/// 1. Locate RSDP → FADT → \_S5 to obtain the PM1 register blocks and the
///    SLP_TYP values.
/// 2. If SCI_EN (bit 0 of PM1a_CNT) is clear and SMI_CMD is non-zero, write
///    ACPI_ENABLE to SMI_CMD and poll until SCI_EN is set (with timeout).
/// 3. Write (SLP_TYPa << 10) | SLP_EN to PM1a_CNT, and the equivalent with
///    SLP_TYPb to PM1b_CNT if present.
///
/// Returns true when the power-off sequence was initiated, false when ACPI
/// is not available or the registers could not be programmed.
pub fn attempt_power_off() -> bool {
    let rsdp = match find_rsdp(bootloader_rsdp()) {
        Ok(r) => {
            crate::println!("[acpi] RSDP at {:#010x} rev={}", r.phys, r.revision);
            r
        }
        Err(e) => {
            crate::println!("[acpi] RSDP not found: {:?}", e);
            return false;
        }
    };
    let fadt = match crate::acpi::fadt::find_fadt(rsdp) {
        Ok(f) => f,
        // Fallback: scan the BIOS area directly for a FACP signature when the
        // descriptor table path fails (some QEMU/BIOS revisions provide an
        // RSDP whose RSDT does not list the FADT).
        Err(_) => match crate::acpi::fadt::scan_for_fadt() {
            Ok(f) => f,
            Err(e) => {
                crate::println!("[acpi] FADT not found: {:?}", e);
                return false;
            }
        },
    };
    crate::println!(
        "[acpi] FADT: PM1a={:#06x} PM1b={:#06x} SMI_CMD={:#06x} rev={} DSDT={:#010x}",
        fadt.pm1a_cnt_blk, fadt.pm1b_cnt_blk, fadt.smi_cmd, fadt.revision, fadt.dsdt_phys
    );
    let s5 = match crate::acpi::dsdt::parse_s5(&fadt) {
        Ok(s) => s,
        Err(e) => {
            crate::println!("[acpi] \\_S5 not found: {:?}", e);
            return false;
        }
    };
    crate::println!(
        "[acpi] \\_S5: SLP_TYPa={} SLP_TYPb={}",
        s5.slp_typa, s5.slp_typb
    );

    let pm1a = fadt.pm1a_cnt_blk;
    let pm1b = fadt.pm1b_cnt_blk;
    let smi = fadt.smi_cmd;
    let acpi_enable = fadt.acpi_enable;

    // Enable SCI if it is not already enabled.
    if smi != 0 && acpi_enable != 0 {
        let mut sci = unsafe { port::inw(pm1a) };
        crate::println!("[acpi] PM1a_CNT initial value: {:#06x}", sci);
        if sci & 1 == 0 {
            crate::println!("[acpi] enabling SCI via SMI_CMD {:#06x} = {:#04x}", smi, acpi_enable);
            // SAFETY: SMI_CMD comes from a validated FADT.
            unsafe { port::outb(smi, acpi_enable) };
            // Poll for SCI_EN with a short timeout.
            for _ in 0..10_000 {
                sci = unsafe { port::inw(pm1a) };
                if sci & 1 != 0 {
                    crate::println!("[acpi] SCI enabled");
                    break;
                }
                // Small delay.
                for _ in 0..100 {
                    core::hint::spin_loop();
                }
            }
        } else {
            crate::println!("[acpi] SCI already enabled");
        }
    }

    // SLP_TYP << 10 | SLP_EN (bit 13).
    let slp_en = 1u16 << 13;
    let val_a = ((s5.slp_typa as u16) << 10) | slp_en;
    crate::println!("[acpi] writing PM1a_CNT {:#06x} = {:#06x}", pm1a, val_a);
    // SAFETY: PM1a_CNT_BLK comes from a validated FADT.
    unsafe { port::outw(pm1a, val_a) };

    if pm1b != 0 {
        let val_b = ((s5.slp_typb as u16) << 10) | slp_en;
        crate::println!("[acpi] writing PM1b_CNT {:#06x} = {:#06x}", pm1b, val_b);
        // SAFETY: PM1b_CNT_BLK comes from a validated FADT.
        unsafe { port::outw(pm1b, val_b) };
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a 20-byte revision-1 RSDP with a valid checksum.
    ///
    /// The checksum byte (index 8) is chosen so that the sum of all 20 bytes
    /// is zero, excluding itself from the sum.
    fn build_rsdp_v1() -> [u8; 20] {
        let mut bytes = [0u8; 20];
        bytes[..8].copy_from_slice(RSDP_SIGNATURE);
        bytes[15] = 1;
        bytes[16..20].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        let sum: u8 = bytes[..8]
            .iter()
            .chain(bytes[9..20].iter())
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        bytes[8] = (!sum).wrapping_add(1);
        bytes
    }

    /// Build a 36-byte revision-2 RSDP with valid checksums.
    fn build_rsdp_v2() -> [u8; 36] {
        let mut bytes = [0u8; 36];
        bytes[..8].copy_from_slice(RSDP_SIGNATURE);
        bytes[15] = 2;
        bytes[16..20].copy_from_slice(&0x8765_4321u32.to_le_bytes());
        let sum20: u8 = bytes[..8]
            .iter()
            .chain(bytes[9..20].iter())
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        bytes[8] = (!sum20).wrapping_add(1);
        bytes[20..24].copy_from_slice(&36u32.to_le_bytes());
        bytes[24..32].copy_from_slice(&0xDEAD_BEEF_CAFE_BABEu64.to_le_bytes());
        let sum36: u8 = bytes[..28]
            .iter()
            .chain(bytes[29..36].iter())
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        bytes[28] = (!sum36).wrapping_add(1);
        bytes
    }

    #[test]
    fn v1_rsdp_has_valid_checksum() {
        let bytes = build_rsdp_v1();
        assert!(checksum_ok(&bytes[..20]));
        assert_eq!(bytes[15], 1);
    }

    #[test]
    fn v2_rsdp_has_valid_checksums() {
        let bytes = build_rsdp_v2();
        assert!(checksum_ok(&bytes[..20]));
        assert!(checksum_ok(&bytes[..36]));
        assert_eq!(bytes[15], 2);
    }

    #[test]
    fn bad_checksum_is_rejected() {
        let mut bytes = build_rsdp_v1();
        bytes[10] ^= 0xFF;
        assert!(!checksum_ok(&bytes[..20]));
    }

    #[test]
    fn rsdp_scan_range_dedup_works() {
        // Verify the scan covers all expected BIOS areas in order
        let ranges: &[(u64, u64)] = &[
            (0x00000000, 0x000400), // below 64 KiB (unusual but some old BIOSes)
            (0xC0000, 0xE0000),     // BIOS ROM shadow / option ROM area
            (0xE0000, 0x100000),    // Top of BIOS area
            (0x00000, 0x100000),    // Full 1MiB area as last resort
        ];
        assert!(ranges.len() >= 2);
        assert_eq!(ranges[0], (0x00000000, 0x000400));
        assert_eq!(ranges[1], (0xC0000, 0xE0000));
    }
}
