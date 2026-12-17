//! GUID Partition Table (GPT) parser.
//!
//! Reads the protective MBR (LBA 0), the GPT header (LBA 1) and the
//! partition entry array, and exposes the on-disk partitions so the boot
//! sequence can locate the root UFS2 partition on a real AHCI/ATA disk.
//!
//! Only the primary GPT is used; the backup header at the end of the disk is
//! not consulted.  This keeps the bootstrap code simple: a freshly installed
//! disk has a valid primary table.

use alloc::string::String;
use alloc::vec::Vec;

use crate::fs::block::{BlockDevice, SECTOR_SIZE};

/// Offset in bytes of the GPT header signature field.
const GPT_SIGNATURE_OFF: usize = 0;
/// GPT header signature: "EFI PART".
const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";

/// LBA of the protective MBR.
const MBR_LBA: u64 = 0;
/// LBA of the primary GPT header.
const GPT_HEADER_LBA: u64 = 1;
/// First LBA that may hold partition entries.
const GPT_ENTRIES_START_LBA: u64 = 2;

/// Size of one partition entry, in bytes.
const PART_ENTRY_SIZE: usize = 128;

/// Offset of the partition type GUID inside a 128-byte entry.
const PART_TYPE_GUID_OFF: usize = 0;
/// Offset of the unique partition GUID inside a 128-byte entry.
const PART_UNIQUE_GUID_OFF: usize = 16;
/// Offset of the starting LBA inside a 128-byte entry.
const PART_FIRST_LBA_OFF: usize = 32;
/// Offset of the ending LBA inside a 128-byte entry.
const PART_LAST_LBA_OFF: usize = 40;
/// Offset of the attributes inside a 128-byte entry.
const PART_ATTRS_OFF: usize = 48;
/// Offset of the partition name inside a 128-byte entry (UTF-16LE).
const PART_NAME_OFF: usize = 56;

/// GUID type for the Zold root partition.
///
/// {c2a1b3d4-e5f6-7890-abcd-ef1234567890}
pub const ZOLD_ROOT_TYPE_GUID: [u8; 16] = [
    0xd4, 0xb3, 0xa1, 0xc2, // time_low (little-endian)
    0xf6, 0xe5,              // time_mid
    0x90, 0x78,              // time_hi_and_version
    0xab, 0xcd,              // clock_seq
    0xef, 0x12, 0x34, 0x56, 0x78, 0x90, // node
];

/// One partition entry from the GPT array.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Partition {
    /// Partition type GUID.
    pub type_guid: [u8; 16],
    /// Unique partition GUID.
    pub unique_guid: [u8; 16],
    /// First LBA of the partition (inclusive).
    pub first_lba: u64,
    /// Last LBA of the partition (inclusive).
    pub last_lba: u64,
    /// Partition attributes.
    pub attributes: u64,
    /// Human-readable partition name (UTF-16LE decoded, NUL trimmed).
    pub name: String,
}

impl Partition {
    /// True when this entry is unused (all-zero type GUID).
    pub fn is_empty(&self) -> bool {
        self.type_guid == [0u8; 16]
    }

    /// True when this looks like the Zold root filesystem partition.
    pub fn is_zold_root(&self) -> bool {
        self.type_guid == ZOLD_ROOT_TYPE_GUID
    }
}

/// Parsed GPT layout.
pub struct Gpt {
    /// The disk device used to read the table (kept so callers can re-read
    /// partition contents later).
    partitions: Vec<Partition>,
}

impl Gpt {
    /// Parse the primary GPT from `device`.  Returns `None` when the disk
    /// has no valid GPT (e.g. a plain MBR disk or an empty RamDisk).
    pub fn parse(device: &mut dyn BlockDevice) -> Option<Self> {
        // Sanity-check the protective MBR at LBA 0: byte offset 450 holds
        // the MBR signature 0xAA55, and the first partition entry type 0xEE
        // marks a GPT disk.
        let mut mbr = [0u8; SECTOR_SIZE];
        if !device.read_sector(MBR_LBA, &mut mbr) {
            return None;
        }
        if mbr[510] != 0x55 || mbr[511] != 0xAA {
            return None;
        }
        let mbr_type = mbr[450];
        if mbr_type != 0xEE {
            return None;
        }

        // Read the GPT header at LBA 1.
        let mut header = [0u8; SECTOR_SIZE];
        if !device.read_sector(GPT_HEADER_LBA, &mut header) {
            return None;
        }
        if header[GPT_SIGNATURE_OFF..GPT_SIGNATURE_OFF + 8] != *GPT_SIGNATURE {
            return None;
        }

        let header_lba = u64::from_le_bytes([
            header[24], header[25], header[26], header[27],
            header[28], header[29], header[30], header[31],
        ]);
        if header_lba != GPT_HEADER_LBA {
            return None;
        }

        let entries_lba = u64::from_le_bytes([
            header[72], header[73], header[74], header[75],
            header[76], header[77], header[78], header[79],
        ]);
        let num_entries =
            u32::from_le_bytes([header[80], header[81], header[82], header[83]]) as usize;
        let entry_size =
            u32::from_le_bytes([header[84], header[85], header[86], header[87]]) as usize;
        if entry_size < PART_ENTRY_SIZE || num_entries == 0 {
            return None;
        }

        // Read the partition entry array, one sector at a time.
        let mut partitions = Vec::new();
        let mut lba = entries_lba;
        let mut remaining = num_entries;
        while remaining > 0 {
            let mut sector = [0u8; SECTOR_SIZE];
            if !device.read_sector(lba, &mut sector) {
                return None;
            }
            let per_sector = SECTOR_SIZE / entry_size;
            let take = remaining.min(per_sector);
            for index in 0..take {
                let off = index * entry_size;
                let entry = PartitionEntry::from_bytes(&sector[off..off + entry_size])?;
                if entry.is_empty() {
                    remaining -= 1;
                    continue;
                }
                partitions.push(entry.into_partition());
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
            lba += 1;
        }

        Some(Self { partitions })
    }

    /// All parsed partitions, in array order.
    pub fn partitions(&self) -> &[Partition] {
        &self.partitions
    }

    /// First partition whose type GUID is [`ZOLD_ROOT_TYPE_GUID`].
    pub fn find_zold_root(&self) -> Option<&Partition> {
        self.partitions.iter().find(|p| p.is_zold_root())
    }

    /// First non-empty partition (fallback when there is no typed Zold
    /// root partition yet).
    pub fn first(&self) -> Option<&Partition> {
        self.partitions.iter().find(|p| !p.is_empty())
    }
}

/// One 128-byte GPT partition entry.
struct PartitionEntry {
    type_guid: [u8; 16],
    unique_guid: [u8; 16],
    first_lba: u64,
    last_lba: u64,
    attributes: u64,
    name: [u16; 36],
}

impl PartitionEntry {
    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < PART_ENTRY_SIZE {
            return None;
        }
        let mut type_guid = [0u8; 16];
        type_guid.copy_from_slice(&bytes[PART_TYPE_GUID_OFF..PART_TYPE_GUID_OFF + 16]);
        let mut unique_guid = [0u8; 16];
        unique_guid.copy_from_slice(&bytes[PART_UNIQUE_GUID_OFF..PART_UNIQUE_GUID_OFF + 16]);
        let first_lba = u64::from_le_bytes([
            bytes[PART_FIRST_LBA_OFF], bytes[PART_FIRST_LBA_OFF + 1],
            bytes[PART_FIRST_LBA_OFF + 2], bytes[PART_FIRST_LBA_OFF + 3],
            bytes[PART_FIRST_LBA_OFF + 4], bytes[PART_FIRST_LBA_OFF + 5],
            bytes[PART_FIRST_LBA_OFF + 6], bytes[PART_FIRST_LBA_OFF + 7],
        ]);
        let last_lba = u64::from_le_bytes([
            bytes[PART_LAST_LBA_OFF], bytes[PART_LAST_LBA_OFF + 1],
            bytes[PART_LAST_LBA_OFF + 2], bytes[PART_LAST_LBA_OFF + 3],
            bytes[PART_LAST_LBA_OFF + 4], bytes[PART_LAST_LBA_OFF + 5],
            bytes[PART_LAST_LBA_OFF + 6], bytes[PART_LAST_LBA_OFF + 7],
        ]);
        let attributes = u64::from_le_bytes([
            bytes[PART_ATTRS_OFF], bytes[PART_ATTRS_OFF + 1],
            bytes[PART_ATTRS_OFF + 2], bytes[PART_ATTRS_OFF + 3],
            bytes[PART_ATTRS_OFF + 4], bytes[PART_ATTRS_OFF + 5],
            bytes[PART_ATTRS_OFF + 6], bytes[PART_ATTRS_OFF + 7],
        ]);
        let mut name = [0u16; 36];
        for index in 0..36 {
            let base = PART_NAME_OFF + index * 2;
            name[index] = u16::from_le_bytes([bytes[base], bytes[base + 1]]);
        }
        Some(Self {
            type_guid,
            unique_guid,
            first_lba,
            last_lba,
            attributes,
            name,
        })
    }

    fn is_empty(&self) -> bool {
        self.type_guid == [0u8; 16]
    }

    fn into_partition(self) -> Partition {
        let mut name_chars = Vec::new();
        for ch in self.name {
            if ch == 0 {
                break;
            }
            name_chars.push(ch);
        }
        let name = String::from_utf16_lossy(&name_chars);
        Partition {
            type_guid: self.type_guid,
            unique_guid: self.unique_guid,
            first_lba: self.first_lba,
            last_lba: self.last_lba,
            attributes: self.attributes,
            name,
        }
    }
}

// -----------------------------------------------------------------------
// Unit tests: build a synthetic GPT image in RAM and parse it.
// -----------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a 64 MB disk image with a protective MBR, a GPT header and a
    /// single Zold root partition spanning LBAs 2048..=4095.
    fn gpt_image() -> Vec<u8> {
        let size = 64 * 1024 * 1024;
        let mut img = vec![0u8; size];

        // Protective MBR at LBA 0.
        img[510] = 0x55;
        img[511] = 0xAA;
        img[450] = 0xEE; // GPT protective partition type

        // GPT header at LBA 1.
        let h = 512;
        img[h..h + 8].copy_from_slice(GPT_SIGNATURE);
        img[h + 24..h + 32].copy_from_slice(&1u64.to_le_bytes()); // header LBA = 1
        img[h + 72..h + 80].copy_from_slice(&2u64.to_le_bytes()); // entries LBA = 2
        img[h + 80..h + 84].copy_from_slice(&1u32.to_le_bytes()); // 1 entry
        img[h + 84..h + 88].copy_from_slice(&(PART_ENTRY_SIZE as u32).to_le_bytes());

        // Partition entry at LBA 2, offset 0.
        let e = 2 * 512;
        img[e..e + 16].copy_from_slice(&ZOLD_ROOT_TYPE_GUID);
        // unique GUID (all zeros is fine for tests)
        img[e + 32..e + 40].copy_from_slice(&2048u64.to_le_bytes()); // first LBA
        img[e + 40..e + 48].copy_from_slice(&4095u64.to_le_bytes()); // last LBA
        // name "Zold Root" in UTF-16LE
        let name = b"Zold Root";
        for (i, &b) in name.iter().enumerate() {
            img[e + 56 + i * 2] = b;
        }

        img
    }

    #[test]
    fn parses_gpt_and_finds_root() {
        let mut disk = crate::fs::block::RamDisk::new(gpt_image());
        let gpt = Gpt::parse(&mut disk).expect("valid GPT");
        let root = gpt.find_zold_root().expect("Zold root partition");
        assert_eq!(root.first_lba, 2048);
        assert_eq!(root.last_lba, 4095);
        assert!(root.name.contains("Zold Root"));
    }

    #[test]
    fn rejects_disk_without_gpt() {
        let mut disk = crate::fs::block::RamDisk::new(vec![0u8; 4096]);
        assert!(Gpt::parse(&mut disk).is_none());
    }

    #[test]
    fn first_partition_fallback() {
        let mut disk = crate::fs::block::RamDisk::new(gpt_image());
        let gpt = Gpt::parse(&mut disk).expect("valid GPT");
        let first = gpt.first().expect("one partition");
        assert_eq!(first.first_lba, 2048);
    }
}
