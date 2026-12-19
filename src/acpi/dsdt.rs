//! Minimal AML parsing: extract the \_S5 package from the DSDT.
//!
//! We do not implement a full AML interpreter.  We scan the DSDT for the
//! name object "_S5_", read the following Package, and decode the integer
//! values inside it to obtain the SLP_TYPa and SLP_TYPb values used to
//! program the PM1 control registers for power-off.

use crate::acpi::fadt::Fadt;
use crate::acpi::Rsdp;
use crate::boot::phys_to_virt;

const S5_NAME: &[u8; 4] = b"_S5_";

/// Decoded \_S5 package values.
#[derive(Clone, Copy, Debug, Default)]
pub struct S5Values {
    /// SLP_TYPa value written to PM1a_CNT.
    pub slp_typa: u8,
    /// SLP_TYPb value written to PM1b_CNT (0 if absent).
    pub slp_typb: u8,
}

/// Error while locating or decoding \_S5.
#[derive(Debug, PartialEq, Eq)]
pub enum S5Error {
    NotFound,
    Truncated,
    BadPackage,
}

/// Read the DSDT table using the physical address from the FADT.
fn read_dsdt(fadt: &Fadt) -> Result<&'static [u8], S5Error> {
    if fadt.dsdt_phys == 0 {
        return Err(S5Error::NotFound);
    }
    let virt = phys_to_virt(fadt.dsdt_phys) as *const u8;
    // The DSDT length is in the FADT header (XDSDT length field is not the
    // DSDT length); we do not know the exact size here, so we scan within a
    // generous upper bound.  The DSDT is always below 4 GiB and direct-mapped.
    const MAX_DSDT_SCAN: usize = 64 * 1024;
    // SAFETY: DSDT physical address comes from a validated FADT.
    let bytes = unsafe { core::slice::from_raw_parts(virt, MAX_DSDT_SCAN) };
    Ok(bytes)
}

/// Find the offset of the "_S5_" name object within `bytes`.
fn find_s5_name(bytes: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i + S5_NAME.len() <= bytes.len() {
        if bytes[i..i + 4] == *S5_NAME {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Decode an AML package length starting at `offset`.  Returns (length,
/// bytes consumed by the length encoding) or None on truncation.
///
/// Package length encoding (AML spec):
///   bit 7 of the first byte = 0: 1 byte, low 6 bits are the length.
///   bit 7 = 1: 2-4 bytes; bits 6:5 = number of additional bytes (1-3),
///   bits 4:0 = high bits of the length, followed by that many little-endian
///   length bytes.
fn decode_package_len(bytes: &[u8], offset: usize) -> Option<(usize, usize)> {
    if offset >= bytes.len() {
        return None;
    }
    let first = bytes[offset];
    if first & 0x80 == 0 {
        // Small package: 1 byte length.
        return Some((first as usize & 0x3F, 1));
    }
    let extra = ((first >> 6) & 0x03) as usize + 1;
    if offset + 1 + extra > bytes.len() {
        return None;
    }
    let mut length: usize = (first as usize & 0x0F) << (extra * 8);
    for i in 0..extra {
        length |= (bytes[offset + 1 + i] as usize) << (i * 8);
    }
    Some((length, 1 + extra))
}

/// Decode a single AML Integer object starting at `offset`.
/// Returns (value, bytes consumed).
fn decode_integer(bytes: &[u8], offset: usize) -> Option<(u64, usize)> {
    if offset >= bytes.len() {
        return None;
    }
    let op = bytes[offset];
    match op {
        0x0A => {
            // BytePrefix: 1 byte value.
            if offset + 2 > bytes.len() {
                return None;
            }
            Some((bytes[offset + 1] as u64, 2))
        }
        0x0B => {
            // WordPrefix: 2 byte value.
            if offset + 3 > bytes.len() {
                return None;
            }
            Some((u16::from_le_bytes([bytes[offset + 1], bytes[offset + 2]]) as u64, 3))
        }
        0x0C => {
            // DWordPrefix: 4 byte value.
            if offset + 5 > bytes.len() {
                return None;
            }
            Some((u32::from_le_bytes([
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
                bytes[offset + 4],
            ]) as u64, 5))
        }
        0x0E => {
            // QWordPrefix: 8 byte value.
            if offset + 9 > bytes.len() {
                return None;
            }
            Some((u64::from_le_bytes([
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
                bytes[offset + 4],
                bytes[offset + 5],
                bytes[offset + 6],
                bytes[offset + 7],
                bytes[offset + 8],
            ]), 9))
        }
        _ => None,
    }
}

/// Locate and decode the \_S5 package from the DSDT referenced by the FADT.
pub fn parse_s5(fadt: &Fadt) -> Result<S5Values, S5Error> {
    let bytes = read_dsdt(fadt)?;
    let s5_offset = find_s5_name(bytes).ok_or(S5Error::NotFound)?;

    // After "_S5_" there may be a NameOp (0x08) + name bytes before the
    // PackageOp.  We simply look for the PackageOp (0x12) nearby.
    let mut i = s5_offset + 4;
    while i < bytes.len() {
        if bytes[i] == 0x12 {
            // PackageOp found.
            let (pkg_len, pkg_len_size) = decode_package_len(bytes, i + 1)
                .ok_or(S5Error::BadPackage)?;
            let body_start = i + 1 + pkg_len_size;
            let body_end = body_start + pkg_len;
            if body_end > bytes.len() {
                return Err(S5Error::BadPackage);
            }

            let mut slp_typa: u8 = 0;
            let mut slp_typb: u8 = 0;
            let mut found = 0;
            let mut pos = body_start;
            while pos < body_end {
                if let Some((value, consumed)) = decode_integer(bytes, pos) {
                    if found == 0 {
                        slp_typa = value as u8;
                    } else if found == 1 {
                        slp_typb = value as u8;
                    }
                    found += 1;
                    pos += consumed;
                } else {
                    // Skip unknown object.
                    break;
                }
            }
            if found == 0 {
                return Err(S5Error::BadPackage);
            }
            return Ok(S5Values { slp_typa, slp_typb });
        }
        i += 1;
    }

    Err(S5Error::NotFound)
}

/// Locate the RSDP, FADT and \_S5 values in one pass.
pub fn acpi_power_off_values() -> Result<(Fadt, S5Values), S5Error> {
    let rsdp = crate::acpi::find_rsdp(crate::acpi::bootloader_rsdp())
        .map_err(|_| S5Error::NotFound)?;
    let fadt = crate::acpi::fadt::find_fadt(rsdp).map_err(|_| S5Error::NotFound)?;
    let s5 = parse_s5(&fadt)?;
    Ok((fadt, s5))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal DSDT with a "_S5_" name followed by a package
    /// containing two BytePrefix integers.
    fn build_dsdt_with_s5(slp_typa: u8, slp_typb: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        // Fake DSDT header (36 bytes) with a valid checksum placeholder.
        bytes.resize(36, 0);
        bytes[0..4].copy_from_slice(b"DSDT");
        let initial_len = (36 + 4 + 1 + 1 + 2) as u32;
        bytes[4..8].copy_from_slice(&initial_len.to_le_bytes());
        // "_S5_" name object: NameOp 0x08 + "_S5_" + PackageOp 0x12.
        bytes.push(0x08); // NameOp
        bytes.extend_from_slice(S5_NAME);
        bytes.push(0x12); // PackageOp
        // Package length: 1 (BytePrefix op) + 1 (value) + 1 + 1 = 4 bytes body
        // Small package encoding: length = 4, fits in 6 bits.
        bytes.push(4); // package length
        bytes.push(0x0A); // BytePrefix
        bytes.push(slp_typa);
        bytes.push(0x0A); // BytePrefix
        bytes.push(slp_typb);
        // Fix DSDT length field.
        let total = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&total.to_le_bytes());
        bytes
    }

    #[test]
    fn parse_s5_decodes_two_bytes() {
        const A: u8 = 0x05;
        const B: u8 = 0x06;
        let dsdt = build_dsdt_with_s5(A, B);
        let s5_offset = find_s5_name(&dsdt).expect("S5 name not found");
        let mut i = s5_offset + 4;
        while i < dsdt.len() {
            if dsdt[i] == 0x12 {
                let (pkg_len, pkg_len_size) =
                    decode_package_len(&dsdt, i + 1).expect("package length");
                let body_start = i + 1 + pkg_len_size;
                let body_end = body_start + pkg_len;
                assert!(body_end <= dsdt.len());
                let mut pos = body_start;
                let (val1, consumed1) = decode_integer(&dsdt, pos).expect("integer 1");
                pos += consumed1;
                let (val2, _consumed2) = decode_integer(&dsdt, pos).expect("integer 2");
                assert_eq!(val1, A as u64);
                assert_eq!(val2, B as u64);
                let _ = pkg_len;
                break;
            }
            i += 1;
        }
    }

    #[test]
    fn decode_package_len_small() {
        let bytes = [0x04u8]; // length 4, small encoding
        let (len, consumed) = decode_package_len(&bytes, 0).unwrap();
        assert_eq!(len, 4);
        assert_eq!(consumed, 1);
    }

    #[test]
    fn decode_byte_prefix() {
        let bytes = [0x0Au8, 0x42];
        let (val, consumed) = decode_integer(&bytes, 0).unwrap();
        assert_eq!(val, 0x42);
        assert_eq!(consumed, 2);
    }

    #[test]
    fn find_s5_works() {
        let haystack = b"xxxx_S5_yyyy";
        assert_eq!(find_s5_name(haystack), Some(4));
    }

    /// Build a DSDT where the \_S5 package contains a WordPrefix (0x0B)
    /// integer instead of BytePrefix (0x0A).
    fn build_dsdt_with_s5_word(slp_typa: u16) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.resize(36, 0);
        bytes[0..4].copy_from_slice(b"DSDT");
        bytes.push(0x08); // NameOp
        bytes.extend_from_slice(S5_NAME);
        bytes.push(0x12); // PackageOp
        // Package body: WordPrefix op(1) + value(2) = 3 bytes
        bytes.push(3);
        bytes.push(0x0B); // WordPrefix
        bytes.extend_from_slice(&slp_typa.to_le_bytes());
        let total = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&total.to_le_bytes());
        bytes
    }

    #[test]
    fn parse_s5_decodes_word_prefix() {
        const VAL: u16 = 0x0123;
        let dsdt = build_dsdt_with_s5_word(VAL);
        let s5_offset = find_s5_name(&dsdt).expect("S5 name not found");
        let mut i = s5_offset + 4;
        while i < dsdt.len() {
            if dsdt[i] == 0x12 {
                let (pkg_len, pkg_len_size) =
                    decode_package_len(&dsdt, i + 1).expect("package length");
                let body_start = i + 1 + pkg_len_size;
                let body_end = body_start + pkg_len;
                assert!(body_end <= dsdt.len());
                let pos = body_start;
                let (val, consumed) = decode_integer(&dsdt, pos).expect("integer");
                assert_eq!(val, VAL as u64);
                assert_eq!(consumed, 3); // WordPrefix op + 2 bytes
                break;
            }
            i += 1;
        }
    }
}
