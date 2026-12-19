//! Multiboot2 information parsing.
//!
//! The parser works on a byte slice and is therefore exercised by host unit
//! tests.  A small kernel-side wrapper copies everything the bootstrap needs
//! into fixed-size storage, so later stages do not depend on GRUB's buffers.

use crate::boot::{
    phys_to_virt, BootData, BootError, FramebufferInfo, MAX_MEMORY_REGIONS, MAX_MODULES,
};
use core::ptr;

pub const BOOT_MAGIC: u32 = 0x36D7_6289;

pub const TAG_END: u32 = 0;
pub const TAG_CMDLINE: u32 = 1;
pub const TAG_BOOT_LOADER: u32 = 2;
pub const TAG_MODULE: u32 = 3;
pub const TAG_BASIC_MEMINFO: u32 = 4;
pub const TAG_MMAP: u32 = 6;
pub const TAG_FRAMEBUFFER: u32 = 8;
pub const TAG_ACPI: u32 = 14;

pub const MEMORY_AVAILABLE: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryKind {
    Available,
    Reserved,
    AcpiReclaimable,
    AcpiNvs,
    Bad,
    Unknown(u32),
}

impl MemoryKind {
    pub fn from_raw(value: u32) -> Self {
        match value {
            1 => Self::Available,
            2 => Self::Reserved,
            3 => Self::AcpiReclaimable,
            4 => Self::AcpiNvs,
            5 => Self::Bad,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryRegion {
    pub base: u64,
    pub length: u64,
    pub kind: MemoryKind,
}

impl MemoryRegion {
    pub const fn empty() -> Self {
        Self {
            base: 0,
            length: 0,
            kind: MemoryKind::Reserved,
        }
    }

    pub fn end(&self) -> u64 {
        self.base.saturating_add(self.length)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    TooShort,
    BadTotalSize(u32),
    TruncatedTag { offset: usize, size: u32 },
    BadTagSize { offset: usize, size: u32 },
    BadMmapHeader,
}

#[derive(Clone, Copy)]
pub struct Tag<'a> {
    pub typ: u32,
    pub data: &'a [u8],
}

pub struct MultibootInfo<'a> {
    bytes: &'a [u8],
    total_size: usize,
}

impl<'a> MultibootInfo<'a> {
    pub fn new(bytes: &'a [u8]) -> Result<Self, ParseError> {
        if bytes.len() < 8 {
            return Err(ParseError::TooShort);
        }
        let total = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let total_size = total as usize;
        if total_size < 8 || total_size > bytes.len() {
            return Err(ParseError::BadTotalSize(total));
        }

        // Validate every tag once.  After this point the iterator can never
        // walk out of bounds or loop forever.
        let mut offset = 8usize;
        loop {
            if offset + 8 > total_size {
                return Err(ParseError::TruncatedTag {
                    offset,
                    size: 8,
                });
            }
            let typ = read_u32(bytes, offset);
            let size = read_u32(bytes, offset + 4);
            if size < 8 {
                return Err(ParseError::BadTagSize { offset, size });
            }
            let size_usize = size as usize;
            if offset + size_usize > total_size {
                return Err(ParseError::TruncatedTag {
                    offset,
                    size,
                });
            }
            if typ == TAG_END {
                break;
            }
            offset += align_up_8(size_usize);
        }

        Ok(Self { bytes, total_size })
    }

    pub fn total_size(&self) -> usize {
        self.total_size
    }

    pub fn tags(&self) -> TagIter<'a> {
        TagIter {
            bytes: &self.bytes[..self.total_size],
            offset: 8,
        }
    }

    pub fn boot_loader_name(&self) -> Option<&'a str> {
        self.tags()
            .find(|tag| tag.typ == TAG_BOOT_LOADER)
            .and_then(|tag| cstr(tag.data))
    }

    pub fn cmdline(&self) -> Option<&'a str> {
        self.tags()
            .find(|tag| tag.typ == TAG_CMDLINE)
            .and_then(|tag| cstr(tag.data))
    }

    pub fn basic_meminfo(&self) -> Option<(u32, u32)> {
        let tag = self.tags().find(|tag| tag.typ == TAG_BASIC_MEMINFO)?;
        if tag.data.len() < 8 {
            return None;
        }
        Some((
            read_u32(tag.data, 0),
            read_u32(tag.data, 4),
        ))
    }

    /// Parse the framebuffer tag (8), if present.  Only direct-colour
    /// (type 1) framebuffers carry usable colour masks; other types are
    /// reported with zero masks and rejected by the console init.
    pub fn framebuffer(&self) -> Option<FramebufferInfo> {
        let tag = self.tags().find(|tag| tag.typ == TAG_FRAMEBUFFER)?;
        if tag.data.len() < 20 {
            return None;
        }
        let mut info = FramebufferInfo {
            addr: read_u64(tag.data, 0),
            pitch: read_u32(tag.data, 8),
            width: read_u32(tag.data, 12),
            height: read_u32(tag.data, 16),
            bpp: tag.data[20],
            fb_type: tag.data[21],
            red_pos: 0,
            red_size: 0,
            green_pos: 0,
            green_size: 0,
            blue_pos: 0,
            blue_size: 0,
        };
        if info.fb_type == 1 && tag.data.len() >= 30 {
            info.red_pos = tag.data[24];
            info.red_size = tag.data[25];
            info.green_pos = tag.data[26];
            info.green_size = tag.data[27];
            info.blue_pos = tag.data[28];
            info.blue_size = tag.data[29];
        }
        Some(info)
    }

    pub fn memory_map(&self) -> Result<MmapIter<'a>, ParseError> {
        let Some(tag) = self.tags().find(|tag| tag.typ == TAG_MMAP) else {
            return Ok(MmapIter::empty());
        };
        if tag.data.len() < 8 {
            return Err(ParseError::BadMmapHeader);
        }
        let entry_size = read_u32(tag.data, 0);
        let version = read_u32(tag.data, 4);
        if entry_size < 24 || entry_size as usize > tag.data.len() {
            return Err(ParseError::BadMmapHeader);
        }
        Ok(MmapIter {
            data: tag.data,
            offset: 8,
            entry_size: entry_size as usize,
            version,
        })
    }
}

pub struct TagIter<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Iterator for TagIter<'a> {
    type Item = Tag<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.offset + 8 > self.bytes.len() {
            return None;
        }
        let typ = read_u32(self.bytes, self.offset);
        if typ == TAG_END {
            return None;
        }
        let size = read_u32(self.bytes, self.offset + 4) as usize;
        let data_start = self.offset + 8;
        let data_end = self.offset + size;
        if size < 8 || data_end > self.bytes.len() {
            return None;
        }
        self.offset += align_up_8(size);
        Some(Tag {
            typ,
            data: &self.bytes[data_start..data_end],
        })
    }
}

pub struct MmapIter<'a> {
    data: &'a [u8],
    offset: usize,
    entry_size: usize,
    version: u32,
}

impl<'a> MmapIter<'a> {
    fn empty() -> Self {
        Self {
            data: &[],
            offset: 0,
            entry_size: 24,
            version: 0,
        }
    }
}

impl Iterator for MmapIter<'_> {
    type Item = MemoryRegion;

    fn next(&mut self) -> Option<Self::Item> {
        if self.offset + 24 > self.data.len() {
            return None;
        }
        let base = read_u64(self.data, self.offset);
        let length = read_u64(self.data, self.offset + 8);
        let kind = MemoryKind::from_raw(read_u32(self.data, self.offset + 16));
        self.offset += self.entry_size;
        Some(MemoryRegion {
            base,
            length,
            kind,
        })
    }
}

/// Copy the Multiboot2 structures into kernel-owned storage.
///
/// # Safety
/// `info_phys` must be the physical Multiboot2 information pointer supplied at
/// boot time, and the first 4 GiB must still be direct-mapped.
pub unsafe fn load(info_phys: u32) -> Result<BootData, BootError> {
    let virt = phys_to_virt(info_phys as u64) as *const u8;
    // SAFETY: GRUB guarantees at least the total_size field is readable.
    let total = unsafe { ptr::read_unaligned(virt as *const u32) } as usize;
    if total < 8 || total > 1 << 20 {
        return Err(BootError::BadInfoSize(total as u32));
    }
    // SAFETY: the Multiboot2 total_size field bounds the information buffer.
    let bytes = unsafe { core::slice::from_raw_parts(virt, total) };
    let info = MultibootInfo::new(bytes).map_err(BootError::Parse)?;

    let mut data = BootData::empty();
    data.info_start = info_phys as u64;
    data.info_end = (info_phys as u64).saturating_add(total as u64);

    if let Some(name) = info.boot_loader_name() {
        let bytes = name.as_bytes();
        let len = bytes.len().min(data.loader_name.len() - 1);
        data.loader_name[..len].copy_from_slice(&bytes[..len]);
        data.loader_len = len;
    }
    if let Some((lower, upper)) = info.basic_meminfo() {
        data.mem_lower_kib = lower;
        data.mem_upper_kib = upper;
    }
    if let Some(framebuffer) = info.framebuffer() {
        data.framebuffer = Some(framebuffer);
    }

    for region in info.memory_map().map_err(BootError::Parse)? {
        if data.region_count == MAX_MEMORY_REGIONS {
            return Err(BootError::TooManyMemoryRegions);
        }
        data.regions[data.region_count] = region;
        data.region_count += 1;
    }

    for tag in info.tags().filter(|tag| tag.typ == TAG_MODULE) {
        if tag.data.len() < 16 {
            return Err(BootError::BadModule);
        }
        if data.module_count == MAX_MODULES {
            return Err(BootError::TooManyModules);
        }
        let start = read_u32(tag.data, 0) as u64;
        let end = read_u32(tag.data, 4) as u64;
        if end < start {
            return Err(BootError::BadModule);
        }
        data.modules[data.module_count] = (start, end);
        data.module_count += 1;
    }

    // Multiboot2 ACPI tag (14): the bootloader may pass the RSDP physical
    // address directly.  Version 0 => 32-bit RSDP pointer; version 1 =>
    // 64-bit RSDP pointer.
    for tag in info.tags().filter(|tag| tag.typ == TAG_ACPI) {
        if tag.data.len() < 8 {
            continue;
        }
        let version = read_u32(tag.data, 0);
        let rsdp = if version == 1 && tag.data.len() >= 12 {
            read_u64(tag.data, 4)
        } else {
            read_u32(tag.data, 4) as u64
        };
        if rsdp != 0 {
            data.rsdp_phys = Some(rsdp);
            break;
        }
    }

    Ok(data)
}

fn align_up_8(value: usize) -> usize {
    (value + 7) & !7
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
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

fn cstr(bytes: &[u8]) -> Option<&str> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..end]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_info(tags: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut out = vec![0u8; 8];
        for (typ, data) in tags {
            let size = 8 + data.len();
            out.extend_from_slice(&typ.to_le_bytes());
            out.extend_from_slice(&(size as u32).to_le_bytes());
            out.extend_from_slice(data);
            while out.len() % 8 != 0 {
                out.push(0);
            }
        }
        // End tag.
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&8u32.to_le_bytes());
        let total = out.len() as u32;
        out[0..4].copy_from_slice(&total.to_le_bytes());
        out
    }

    fn mmap_tag(entries: &[(u64, u64, u32)]) -> (u32, Vec<u8>) {
        let entry_size = 24u32;
        let mut data = Vec::new();
        data.extend_from_slice(&entry_size.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        for (base, len, typ) in entries {
            data.extend_from_slice(&base.to_le_bytes());
            data.extend_from_slice(&len.to_le_bytes());
            data.extend_from_slice(&typ.to_le_bytes());
            data.extend_from_slice(&0u32.to_le_bytes());
        }
        (TAG_MMAP, data)
    }

    #[test]
    fn parses_memory_map() {
        let bytes = build_info(&[mmap_tag(&[
            (0, 0x9FC00, MEMORY_AVAILABLE),
            (0x100000, 0x0F000000, MEMORY_AVAILABLE),
            (0xFEE00000, 0x1000, 2),
        ])]);
        let info = MultibootInfo::new(&bytes).unwrap();
        let regions: Vec<_> = info.memory_map().unwrap().collect();
        assert_eq!(regions.len(), 3);
        assert_eq!(regions[0].kind, MemoryKind::Available);
        assert_eq!(regions[1].base, 0x100000);
        assert_eq!(regions[1].length, 0x0F000000);
        assert_eq!(regions[2].kind, MemoryKind::Reserved);
    }

    #[test]
    fn parses_loader_name_and_meminfo() {
        let mut name = b"GRUB 2.12\0".to_vec();
        name.push(0);
        let mut mem = Vec::new();
        mem.extend_from_slice(&639u32.to_le_bytes());
        mem.extend_from_slice(&130048u32.to_le_bytes());
        let bytes = build_info(&[
            (TAG_BOOT_LOADER, name),
            (TAG_BASIC_MEMINFO, mem),
        ]);
        let info = MultibootInfo::new(&bytes).unwrap();
        assert_eq!(info.boot_loader_name(), Some("GRUB 2.12"));
        assert_eq!(info.basic_meminfo(), Some((639, 130048)));
    }

    #[test]
    fn tags_are_eight_byte_aligned() {
        let bytes = build_info(&[
            (TAG_CMDLINE, b"abc".to_vec()),
            (TAG_BOOT_LOADER, b"loader\0".to_vec()),
        ]);
        let info = MultibootInfo::new(&bytes).unwrap();
        let tags: Vec<_> = info.tags().collect();
        assert_eq!(tags.len(), 2);
        assert_eq!(tags[0].data, b"abc");
        assert_eq!(tags[1].data, b"loader\0");
    }

    #[test]
    fn rejects_truncated_info() {
        let mut bytes = build_info(&[(TAG_CMDLINE, b"hello".to_vec())]);
        bytes.truncate(bytes.len() - 3);
        assert!(MultibootInfo::new(&bytes).is_err());
    }

    #[test]
    fn rejects_bad_tag_size() {
        let mut bytes = vec![0u8; 8];
        bytes.extend_from_slice(&TAG_CMDLINE.to_le_bytes());
        bytes.extend_from_slice(&4u32.to_le_bytes());
        let total = bytes.len() as u32;
        bytes[0..4].copy_from_slice(&total.to_le_bytes());
        assert_eq!(
            MultibootInfo::new(&bytes).err().unwrap(),
            ParseError::BadTagSize { offset: 8, size: 4 }
        );
    }

    #[test]
    fn rejects_bad_mmap_header() {
        let bytes = build_info(&[(TAG_MMAP, vec![0u8; 8])]);
        let info = MultibootInfo::new(&bytes).unwrap();
        assert_eq!(info.memory_map().err(), Some(ParseError::BadMmapHeader));
    }

    fn acpi_tag_v0(rsdp: u64) -> (u32, Vec<u8>) {
        let mut data = Vec::new();
        data.extend_from_slice(&0u32.to_le_bytes()); // version 0: 32-bit pointer
        data.extend_from_slice(&(rsdp as u32).to_le_bytes());
        (TAG_ACPI, data)
    }

    fn acpi_tag_v1(rsdp: u64) -> (u32, Vec<u8>) {
        let mut data = Vec::new();
        data.extend_from_slice(&1u32.to_le_bytes()); // version 1: 64-bit pointer
        data.extend_from_slice(&rsdp.to_le_bytes());
        (TAG_ACPI, data)
    }

    #[test]
    fn parses_acpi_tag_v0_32bit_pointer() {
        let bytes = build_info(&[acpi_tag_v0(0x1234_5678)]);
        let info = MultibootInfo::new(&bytes).unwrap();
        let acpi_tags: Vec<_> = info.tags().filter(|t| t.typ == TAG_ACPI).collect();
        assert_eq!(acpi_tags.len(), 1);
        assert_eq!(acpi_tags[0].data.len(), 8);
        let version = read_u32(&acpi_tags[0].data, 0);
        assert_eq!(version, 0);
        let ptr = read_u32(&acpi_tags[0].data, 4) as u64;
        assert_eq!(ptr, 0x1234_5678);
    }

    #[test]
    fn parses_acpi_tag_v1_64bit_pointer() {
        let bytes = build_info(&[acpi_tag_v1(0xDEAD_BEEF_CAFE_BABE)]);
        let info = MultibootInfo::new(&bytes).unwrap();
        let acpi_tags: Vec<_> = info.tags().filter(|t| t.typ == TAG_ACPI).collect();
        assert_eq!(acpi_tags.len(), 1);
        assert_eq!(acpi_tags[0].data.len(), 12);
        let version = read_u32(&acpi_tags[0].data, 0);
        assert_eq!(version, 1);
        let ptr = read_u64(&acpi_tags[0].data, 4);
        assert_eq!(ptr, 0xDEAD_BEEF_CAFE_BABE);
    }
}
