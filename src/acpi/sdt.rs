//! Generic ACPI System Description Table (SDT) helpers.
//!
//! Walks the XSDT (revision 2+) or RSDT (revision 1) pointed to by the RSDP,
//! validates each table's checksum, and locates tables by their 4-byte
//! signature (e.g. b"FACP" for the Fixed ACPI Description Table).

use crate::acpi::Rsdp;
use crate::boot::phys_to_virt;

const XSDT_SIGNATURE: &[u8; 4] = b"XSDT";
const RSDT_SIGNATURE: &[u8; 4] = b"RSDT";

/// The header shared by every ACPI table (SDT, FADT, DSDT, ...).
#[derive(Clone, Copy, Debug)]
pub struct SdtHeader {
    /// 4-byte ASCII signature (e.g. *FACP*).
    pub signature: [u8; 4],
    /// Total table length in bytes (including this header).
    pub length: u32,
    /// ACPI revision of the table.
    pub revision: u8,
    /// Checksum: sum of all `length` bytes must be zero.
    pub checksum: u8,
    /// OEM ID (6 bytes).
    pub oem_id: [u8; 6],
    /// OEM table ID (8 bytes).
    pub oem_table_id: [u8; 8],
    /// OEM revision.
    pub oem_revision: u32,
}

/// The descriptor table (XSDT or RSDT) referenced by the RSDP.
#[derive(Clone, Copy, Debug)]
pub enum DescriptorTable {
    /// Revision 2+: 64-bit physical addresses of tables.
    Xsdt(u64, usize),
    /// Revision 1: 32-bit physical addresses of tables.
    Rsdt(u64, usize),
}

impl DescriptorTable {
    /// Number of table pointers in this descriptor table.
    pub fn count(self) -> usize {
        match self {
            DescriptorTable::Xsdt(_, n) => n,
            DescriptorTable::Rsdt(_, n) => n,
        }
    }

    /// Physical address of the table at `index`.
    pub fn table_phys(self, index: usize) -> Option<u64> {
        match self {
            DescriptorTable::Xsdt(base, _) => {
                let virt = phys_to_virt(base) as *const u64;
                // SAFETY: descriptor tables are direct-mapped below 4 GiB.
                let value = unsafe { core::ptr::read_volatile(virt.add(index)) };
                Some(value)
            }
            DescriptorTable::Rsdt(base, _) => {
                let virt = phys_to_virt(base) as *const u32;
                // SAFETY: descriptor tables are direct-mapped below 4 GiB.
                let value = unsafe { core::ptr::read_volatile(virt.add(index)) } as u64;
                Some(value)
            }
        }
    }
}

/// Parse the descriptor table (XSDT or RSDT) pointed to by the RSDP.
pub fn descriptor_table(rsdp: Rsdp) -> Result<DescriptorTable, AcpiError> {
    if rsdp.is_v2() && rsdp.xsdt_phys != 0 {
        let hdr = read_header(rsdp.xsdt_phys)?;
        if &hdr.signature != XSDT_SIGNATURE {
            return Err(AcpiError::BadSignature);
        }
        let count = ((hdr.length as usize) - 36) / 8;
        Ok(DescriptorTable::Xsdt(rsdp.xsdt_phys, count))
    } else if rsdp.rsdt_phys != 0 {
        let hdr = read_header(rsdp.rsdt_phys)?;
        if &hdr.signature != RSDT_SIGNATURE {
            return Err(AcpiError::BadSignature);
        }
        let count = ((hdr.length as usize) - 36) / 4;
        Ok(DescriptorTable::Rsdt(rsdp.rsdt_phys, count))
    } else {
        Err(AcpiError::NotFound)
    }
}

/// Sum the bytes of `slice`; ACPI checksums are valid when the total is 0.
pub(in crate::acpi) fn checksum_bytes_ok(bytes: &[u8]) -> bool {
    let mut sum: u8 = 0;
    for &b in bytes {
        sum = sum.wrapping_add(b);
    }
    sum == 0
}

/// Validate an ACPI table's checksum: sum of all `length` bytes must be 0.
pub fn checksum_ok(phys: u64, length: usize) -> bool {
    let virt = phys_to_virt(phys) as *const u8;
    // SAFETY: ACPI tables are direct-mapped below 4 GiB and `length` comes
    // from a previously validated header.
    let bytes = unsafe { core::slice::from_raw_parts(virt, length) };
    checksum_bytes_ok(bytes)
}

/// Read the fixed part of an ACPI table header.
pub(super) fn read_header(phys: u64) -> Result<SdtHeader, AcpiError> {
    let virt = phys_to_virt(phys) as *const u8;
    // SAFETY: the RSDP has been validated and its descriptor table address
    // points into direct-mapped memory below 4 GiB.
    let bytes = unsafe { core::slice::from_raw_parts(virt, 36) };
    if bytes.len() < 36 {
        return Err(AcpiError::NotFound);
    }
    let signature = [bytes[0], bytes[1], bytes[2], bytes[3]];
    let length = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if length < 36 {
        return Err(AcpiError::NotFound);
    }
    Ok(SdtHeader {
        signature,
        length,
        revision: bytes[8],
        checksum: bytes[9],
        oem_id: [bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]],
        oem_table_id: [
            bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21],
            bytes[22], bytes[23],
        ],
        oem_revision: u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]),
    })
}

/// Find a table by its 4-byte signature within the descriptor table.
pub fn find_table(
    rsdp: Rsdp,
    signature: &[u8; 4],
) -> Result<(SdtHeader, u64), AcpiError> {
    let desc = descriptor_table(rsdp)?;
    for index in 0..desc.count() {
        let table_phys = match desc.table_phys(index) {
            Some(addr) => addr,
            None => continue,
        };
        if table_phys == 0 {
            continue;
        }
        let hdr = match read_header(table_phys) {
            Ok(h) => h,
            Err(_) => continue,
        };
        if hdr.signature != *signature {
            continue;
        }
        if !checksum_ok(table_phys, hdr.length as usize) {
            continue;
        }
        return Ok((hdr, table_phys));
    }
    Err(AcpiError::NotFound)
}

/// Error while walking or validating ACPI tables.
#[derive(Debug, PartialEq, Eq)]
pub enum AcpiError {
    NotFound,
    BadSignature,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal valid XSDT header with one entry pointing to `entry`.
    fn build_xsdt_header(entry: u64) -> Vec<u8> {
        let mut bytes = vec![0u8; 44]; // 36 header + 8 entry
        bytes[0..4].copy_from_slice(XSDT_SIGNATURE);
        bytes[4..8].copy_from_slice(&44u32.to_le_bytes());
        bytes[8] = 1; // revision
        bytes[36..44].copy_from_slice(&entry.to_le_bytes());
        // checksum: byte 9 makes all 44 bytes sum to zero
        let sum: u8 = bytes[..9]
            .iter()
            .chain(bytes[10..].iter())
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        bytes[9] = (!sum).wrapping_add(1);
        bytes
    }

    #[test]
    fn xsdt_checksum_roundtrip() {
        let bytes = build_xsdt_header(0x1234);
        assert!(checksum_bytes_ok(&bytes));
    }
}
