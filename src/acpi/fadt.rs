//! Fixed ACPI Description Table (FADT, signature "FACP").
//!
//! Reads the power-management register blocks: PM1a/PM1b control registers,
//! SMI command, ACPI enable/disable bytes, and the DSDT pointer.

use crate::acpi::sdt::{self, find_table, SdtHeader};
use crate::acpi::Rsdp;

/// The FADT fields we need for software power-off and reboot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fadt {
    /// Physical address of the PM1a control register block.
    pub pm1a_cnt_blk: u16,
    /// Physical address of the PM1b control register block (0 if absent).
    pub pm1b_cnt_blk: u16,
    /// Length of the PM1 control register blocks (in bytes).
    pub pm1_cnt_len: u8,
    /// SMI command port (writes ACPI_ENABLE here to enable SCI).
    pub smi_cmd: u16,
    /// Value written to SMI_CMD to enable SCI (ACPI_ENABLE).
    pub acpi_enable: u8,
    /// Value written to SMI_CMD to disable SCI (ACPI_DISABLE).
    pub acpi_disable: u8,
    /// Physical address of the DSDT (64-bit X_DSDT preferred, falls back to
    /// the 32-bit DSDT pointer).
    pub dsdt_phys: u64,
    /// FADT revision.
    pub revision: u8,
    /// Reset register address (low 16 bits, from X_RESET_REG).
    pub reset_reg: u16,
    /// Reset register address space: 0 = system I/O, 1 = system memory.
    pub reset_reg_space: u8,
    /// Value to write to the reset register.
    pub reset_value: u8,
    /// True when the reset register is supported (FLAGS bit RESET_REG_SUP).
    pub reset_reg_supported: bool,
}

/// Error while locating or parsing the FADT.
#[derive(Debug, PartialEq, Eq)]
pub enum FadtError {
    NotFound,
    BadSignature,
    Truncated,
}

/// Scan the BIOS memory area (0xE0000..0xFFFFF) directly for a FACP
/// signature, 16-byte aligned, with a valid checksum.  Used as a fallback
/// when the RSDP's descriptor table does not list the FADT.
pub fn scan_for_fadt() -> Result<Fadt, FadtError> {
    let mut addr: u64 = 0xE0000;
    while addr.checked_add(36).unwrap_or(0x100000) <= 0x100000u64 {
        if let Ok(fadt) = try_fadt_at(addr) {
            return Ok(fadt);
        }
        addr += 16;
    }
    Err(FadtError::NotFound)
}

/// Try to parse a FADT at physical address `addr`.
fn try_fadt_at(addr: u64) -> Result<Fadt, FadtError> {
    let virt = crate::boot::phys_to_virt(addr) as *const u8;
    // SAFETY: BIOS area is direct-mapped below 1 MiB.
    let bytes = unsafe { core::slice::from_raw_parts(virt, 36) };
    if bytes[..4] != *b"FACP" {
        return Err(FadtError::NotFound);
    }
    let length = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if length < 24 || length > 36 {
        return Err(FadtError::NotFound);
    }
    let full = unsafe { core::slice::from_raw_parts(virt, length) };
    // Checksum: sum of all `length` bytes must be zero.
    let mut sum: u8 = 0;
    for &b in full {
        sum = sum.wrapping_add(b);
    }
    if sum != 0 {
        return Err(FadtError::BadSignature);
    }
    parse_fadt_bytes(full)
}

/// Locate the FADT via the RSDP's descriptor table and parse the fields we
/// need.  Revision 2+ tables use the 64-bit X_* fields; older tables fall
/// back to the 32-bit ones.
pub fn find_fadt(rsdp: Rsdp) -> Result<Fadt, FadtError> {
    let (_hdr, phys) = match find_table(rsdp, &*b"FACP") {
        Ok(v) => v,
        Err(_) => return Err(FadtError::NotFound),
    };
    let len = match fadt_header(phys) {
        Ok(h) => h.length as usize,
        Err(_) => return Err(FadtError::NotFound),
    };
    if len < 24 {
        return Err(FadtError::Truncated);
    }
    let virt = crate::boot::phys_to_virt(phys) as *const u8;
    // SAFETY: FADT was found through validated ACPI tables, direct-mapped.
    let bytes = unsafe { core::slice::from_raw_parts(virt, len) };
    parse_fadt_bytes(bytes)
}

/// Parse a FADT from a byte slice (host-testable; does not touch physical
/// memory).  Revision 2+ tables use the 64-bit X_* fields; older tables fall
/// back to the 32-bit ones.
pub fn parse_fadt_bytes(bytes: &[u8]) -> Result<Fadt, FadtError> {
    if bytes.len() < 24 {
        return Err(FadtError::Truncated);
    }
    let revision = bytes[8];

    let fadt = if revision >= 2 && bytes.len() >= 244 {
        // Revision 2+: 64-bit X_* fields (offsets per ACPI spec).
        // X_PM1a_CNT_BLK at 0x24 (GAS), address at 0x24+9=0x2D.
        let pm1a = read_generic_address(bytes, 0x24);
        // X_PM1b_CNT_BLK at 0x30 (GAS).
        let pm1b = read_generic_address(bytes, 0x30);
        let pm1_len = bytes[0x3C];
        // X_SMI_CMD at 0x40 (GAS), address at 0x40+9=0x49.
        let smi = read_generic_address(bytes, 0x40);
        let acpi_enable = bytes[0x4C];
        let acpi_disable = bytes[0x4D];
        let dsdt = read_u64(bytes, 0x54);
        // X_RESET_REG at 0x68 (GAS): byte 0 = address space, address at 0x71.
        let reset_reg_space = bytes[0x68];
        let reset_reg = read_generic_address(bytes, 0x68) as u16;
        let flags = read_u32(bytes, 0x6C);
        let reset_reg_supported = flags & 1 != 0;
        let reset_value = bytes[0x74];
        Fadt {
            pm1a_cnt_blk: pm1a as u16,
            pm1b_cnt_blk: pm1b as u16,
            pm1_cnt_len: pm1_len,
            smi_cmd: smi as u16,
            acpi_enable,
            acpi_disable,
            dsdt_phys: dsdt,
            revision,
            reset_reg,
            reset_reg_space,
            reset_value,
            reset_reg_supported,
        }
    } else {
        // Revision 1: 32-bit fields.
        let pm1a = read_u32(bytes, 0x1C) as u16;
        let pm1b = read_u32(bytes, 0x20) as u16;
        let pm1_len = bytes[0x22];
        let smi = bytes[0x2E] as u16;
        let acpi_enable = bytes[0x2F];
        let acpi_disable = bytes[0x30];
        let dsdt = read_u32(bytes, 0x34) as u64;
        Fadt {
            pm1a_cnt_blk: pm1a,
            pm1b_cnt_blk: pm1b,
            pm1_cnt_len: pm1_len,
            smi_cmd: smi,
            acpi_enable,
            acpi_disable,
            dsdt_phys: dsdt,
            revision,
            reset_reg: 0,
            reset_reg_space: 0,
            reset_value: 0,
            reset_reg_supported: false,
        }
    };

    if fadt.pm1a_cnt_blk == 0 {
        return Err(FadtError::NotFound);
    }
    Ok(fadt)
}

/// Read the FADT header (enough to get the length).
fn fadt_header(phys: u64) -> Result<SdtHeader, sdt::AcpiError> {
    sdt::read_header(phys)
}

/// Generic Address Structure: address space (1 byte), bit width/offset/
/// access width/reserved (8 bytes), then the 64-bit address at byte 9 of a
/// 12-byte structure.  We only need the address itself (low 16 bits for I/O
/// space).
fn read_generic_address(bytes: &[u8], offset: usize) -> u64 {
    if offset + 17 > bytes.len() {
        return 0;
    }
    // Bytes 9..17: 64-bit address.
    read_u64(bytes, offset + 9)
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal revision-2 FADT with valid checksum and known fields.
    fn build_fadt_v2() -> Vec<u8> {
        let mut bytes = vec![0u8; 244];
        bytes[0..4].copy_from_slice(&*b"FACP");
        bytes[4..8].copy_from_slice(&244u32.to_le_bytes());
        bytes[8] = 2; // revision
        // X_PM1a_CNT_BLK GAS at 0x24: address space 0 (I/O), address 0x400 at 0x2D.
        bytes[0x24] = 0; // address space: system I/O
        bytes[0x2D..0x35].copy_from_slice(&0x400u64.to_le_bytes());
        // X_PM1b_CNT_BLK GAS at 0x30: absent (address 0).
        bytes[0x3C] = 4; // PM1_CNT_LEN
        // X_SMI_CMD GAS at 0x40: address space 0, address 0xB2 at 0x49.
        bytes[0x40] = 0;
        bytes[0x49..0x51].copy_from_slice(&0xB2u64.to_le_bytes());
        bytes[0x4C] = 0x01; // ACPI_ENABLE
        bytes[0x4D] = 0x02; // ACPI_DISABLE
        bytes[0x54..0x5C].copy_from_slice(&0x1234_5678u64.to_le_bytes()); // X_DSDT
        // X_RESET_REG GAS at 0x68: address 0xCF9 at 0x71.
        bytes[0x68] = 0; // address space: system I/O
        bytes[0x71..0x79].copy_from_slice(&0xCF9u64.to_le_bytes());
        bytes[0x6C..0x70].copy_from_slice(&1u32.to_le_bytes()); // FLAGS: RESET_REG_SUP
        bytes[0x74] = 0x06; // RESET_VALUE: hard reset
        // checksum: byte 9 makes all 244 bytes sum to zero.
        let sum: u8 = bytes[..9]
            .iter()
            .chain(bytes[10..].iter())
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        bytes[9] = (!sum).wrapping_add(1);
        bytes
    }

    #[test]
    fn fadt_v2_fields_parsed() {
        let bytes = build_fadt_v2();
        // Revision byte.
        assert!(bytes[8] == 2, "revision = {}", bytes[8]);

        // Manually parse like find_fadt does.
        let pm1a = read_generic_address(&bytes, 0x24) as u16;
        assert_eq!(pm1a, 0x400);
        let pm1b = read_generic_address(&bytes, 0x30) as u16;
        assert_eq!(pm1b, 0);
        let pm1_len = bytes[0x3C];
        assert_eq!(pm1_len, 4);
        let smi = read_generic_address(&bytes, 0x40) as u16;
        assert_eq!(smi, 0xB2);
        assert_eq!(bytes[0x4C], 0x01);
        assert_eq!(bytes[0x4D], 0x02);
        let dsdt = read_u64(&bytes, 0x54);
        assert_eq!(dsdt, 0x1234_5678);
        let reset_reg = read_generic_address(&bytes, 0x68) as u16;
        assert_eq!(reset_reg, 0xCF9);
        assert_eq!(read_u32(&bytes, 0x6C) & 1, 1);
        assert_eq!(bytes[0x74], 0x06);
    }

    #[test]
    fn fadt_checksum_ok() {
        let bytes = build_fadt_v2();
        assert!(sdt::checksum_bytes_ok(&bytes));
    }

    #[test]
    fn fadt_truncated_is_rejected() {
        let bytes = vec![0u8; 10];
        assert_eq!(
            parse_fadt_bytes(&bytes),
            Err(FadtError::Truncated)
        );
    }

    #[test]
    fn fadt_v1_uses_legacy_fields() {
        let mut bytes = vec![0u8; 64];
        bytes[0..4].copy_from_slice(&*b"FACP");
        bytes[4..8].copy_from_slice(&64u32.to_le_bytes());
        bytes[8] = 1; // revision 1
        bytes[0x1C..0x20].copy_from_slice(&0x400u32.to_le_bytes()); // PM1a_CNT_BLK
        bytes[0x22] = 4; // PM1_CNT_LEN
        bytes[0x2E] = 0xB2; // SMI_CMD
        bytes[0x2F] = 0x01; // ACPI_ENABLE
        bytes[0x34..0x38].copy_from_slice(&0x1234u32.to_le_bytes()); // DSDT
        let sum: u8 = bytes.iter().take(63).fold(0u8, |acc, &b| acc.wrapping_add(b));
        bytes[9] = (!sum).wrapping_add(1);

        let fadt = parse_fadt_bytes(&bytes).unwrap();
        assert_eq!(fadt.pm1a_cnt_blk, 0x400);
        assert_eq!(fadt.pm1_cnt_len, 4);
        assert_eq!(fadt.smi_cmd, 0xB2);
        assert_eq!(fadt.acpi_enable, 0x01);
        assert_eq!(fadt.dsdt_phys, 0x1234);
        assert_eq!(fadt.revision, 1);
        assert!(!fadt.reset_reg_supported);
    }
}
