//! ELF64 parser for static user executables.

use super::abi::USER_TOP;
use alloc::vec::Vec;

pub const EHDR_SIZE: usize = 64;
pub const PHDR_SIZE: usize = 56;

const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;
const PF_W: u32 = 2;

const ET_EXEC: u16 = 2;
const EM_X86_64: u16 = 62;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElfError {
    TooSmall,
    BadMagic,
    Not64Bit,
    NotLittleEndian,
    NotX86_64,
    NotExecutable,
    BadHeader,
    BadProgramHeader,
    BadSegment,
    TooManySegments,
    NoLoadSegment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub offset: u64,
    pub vaddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub flags: u32,
    pub align: u64,
}

impl Segment {
    pub fn executable(&self) -> bool {
        self.flags & PF_X != 0
    }

    pub fn writable(&self) -> bool {
        self.flags & PF_W != 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElfImage {
    pub entry: u64,
    pub phoff: u64,
    pub phentsize: u16,
    pub phnum: u16,
    pub segments: Vec<Segment>,
}

impl ElfImage {
    /// Copy of the program headers, used to build `AT_PHDR`.
    pub fn program_header_bytes<'a>(&self, file: &'a [u8]) -> Option<&'a [u8]> {
        let offset = self.phoff as usize;
        let length = self.phnum as usize * self.phentsize as usize;
        file.get(offset..offset.checked_add(length)?)
    }
}

pub fn parse(data: &[u8]) -> Result<ElfImage, ElfError> {
    if data.len() < EHDR_SIZE {
        return Err(ElfError::TooSmall);
    }
    if &data[0..4] != b"\x7fELF" {
        return Err(ElfError::BadMagic);
    }
    if data[4] != 2 {
        return Err(ElfError::Not64Bit);
    }
    if data[5] != 1 {
        return Err(ElfError::NotLittleEndian);
    }
    if read_u16(data, 16)? != ET_EXEC {
        return Err(ElfError::NotExecutable);
    }
    if read_u16(data, 18)? != EM_X86_64 {
        return Err(ElfError::NotX86_64);
    }

    let entry = read_u64(data, 24)?;
    let phoff = read_u64(data, 32)?;
    let phentsize = read_u16(data, 54)?;
    let phnum = read_u16(data, 56)?;

    if phentsize as usize != PHDR_SIZE {
        return Err(ElfError::BadHeader);
    }
    if phnum == 0 || phnum as usize > 128 {
        return Err(ElfError::TooManySegments);
    }
    let table_size = (phnum as u64)
        .checked_mul(phentsize as u64)
        .ok_or(ElfError::BadProgramHeader)?;
    let table_end = phoff.checked_add(table_size).ok_or(ElfError::BadProgramHeader)?;
    if table_end > data.len() as u64 {
        return Err(ElfError::BadProgramHeader);
    }

    let mut segments = Vec::new();
    for index in 0..phnum as usize {
        let base = phoff as usize + index * phentsize as usize;
        let kind = read_u32(data, base)?;
        if kind != PT_LOAD {
            continue;
        }
        let flags = read_u32(data, base + 4)?;
        let offset = read_u64(data, base + 8)?;
        let vaddr = read_u64(data, base + 16)?;
        let filesz = read_u64(data, base + 32)?;
        let memsz = read_u64(data, base + 40)?;
        let align = read_u64(data, base + 48)?;

        if memsz < filesz {
            return Err(ElfError::BadSegment);
        }
        if offset.checked_add(filesz).ok_or(ElfError::BadSegment)? > data.len() as u64 {
            return Err(ElfError::BadSegment);
        }
        if vaddr.checked_add(memsz).ok_or(ElfError::BadSegment)? > USER_TOP {
            return Err(ElfError::BadSegment);
        }
        if vaddr < 0x10000 {
            return Err(ElfError::BadSegment);
        }
        if align > 1 && align & (align - 1) != 0 {
            return Err(ElfError::BadSegment);
        }

        segments.push(Segment {
            offset,
            vaddr,
            filesz,
            memsz,
            flags,
            align,
        });
    }

    if segments.is_empty() {
        return Err(ElfError::NoLoadSegment);
    }
    if !segments.iter().any(|segment| {
        entry >= segment.vaddr && entry < segment.vaddr.saturating_add(segment.memsz)
    }) {
        return Err(ElfError::BadHeader);
    }

    Ok(ElfImage {
        entry,
        phoff,
        phentsize,
        phnum,
        segments,
    })
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16, ElfError> {
    let bytes = data.get(offset..offset + 2).ok_or(ElfError::BadHeader)?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32, ElfError> {
    let bytes = data.get(offset..offset + 4).ok_or(ElfError::BadHeader)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u64(data: &[u8], offset: usize) -> Result<u64, ElfError> {
    let bytes = data.get(offset..offset + 8).ok_or(ElfError::BadHeader)?;
    Ok(u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u16(data: &mut [u8], offset: usize, value: u16) {
        data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u32(data: &mut [u8], offset: usize, value: u32) {
        data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u64(data: &mut [u8], offset: usize, value: u64) {
        data[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn sample() -> Vec<u8> {
        let mut data = alloc::vec![0u8; EHDR_SIZE + PHDR_SIZE + 16];
        data[0..4].copy_from_slice(b"\x7fELF");
        data[4] = 2;
        data[5] = 1;
        put_u16(&mut data, 16, ET_EXEC);
        put_u16(&mut data, 18, EM_X86_64);
        put_u64(&mut data, 24, 0x40_0000);
        put_u64(&mut data, 32, EHDR_SIZE as u64);
        put_u16(&mut data, 54, PHDR_SIZE as u16);
        put_u16(&mut data, 56, 1);
        put_u32(&mut data, EHDR_SIZE, PT_LOAD);
        put_u32(&mut data, EHDR_SIZE + 4, PF_X);
        put_u64(&mut data, EHDR_SIZE + 8, 0);
        put_u64(&mut data, EHDR_SIZE + 16, 0x40_0000);
        put_u64(&mut data, EHDR_SIZE + 32, 16);
        put_u64(&mut data, EHDR_SIZE + 40, 32);
        put_u64(&mut data, EHDR_SIZE + 48, 0x1000);
        let payload = b"ZOLDUSERPROGRAM";
        data[EHDR_SIZE + PHDR_SIZE..EHDR_SIZE + PHDR_SIZE + payload.len()]
            .copy_from_slice(payload);
        data
    }

    #[test]
    fn parses_static_executable() {
        let image = parse(&sample()).expect("parse");
        assert_eq!(image.entry, 0x40_0000);
        assert_eq!(image.segments.len(), 1);
        assert!(image.segments[0].executable());
        assert!(!image.segments[0].writable());
    }

    #[test]
    fn rejects_bad_magic() {
        let mut data = sample();
        data[0] = 0;
        assert_eq!(parse(&data), Err(ElfError::BadMagic));
    }

    #[test]
    fn rejects_segment_outside_user_space() {
        let mut data = sample();
        put_u64(&mut data, EHDR_SIZE + 16, USER_TOP);
        assert_eq!(parse(&data), Err(ElfError::BadSegment));
    }
}
