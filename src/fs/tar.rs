//! Minimal USTAR reader.
//!
//! The initramfs is produced by the host build script as a deterministic USTAR
//! archive.  Only regular files and directories are needed, so the parser is
//! intentionally small and host-testable.

use alloc::string::String;
use alloc::vec::Vec;

const BLOCK: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TarError {
    Truncated,
    BadSize,
    BadChecksum,
    BadName,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    pub name: String,
    pub data: &'a [u8],
    pub mode: u32,
    pub is_dir: bool,
}

/// Parse a USTAR archive.  Returns every regular file and directory entry.
pub fn parse(data: &[u8]) -> Result<Vec<Entry<'_>>, TarError> {
    let mut entries = Vec::new();
    let mut offset = 0usize;

    while offset + BLOCK <= data.len() {
        let header = &data[offset..offset + BLOCK];
        if header.iter().all(|&byte| byte == 0) {
            break;
        }
        if header[257..262] != *b"ustar" {
            return Err(TarError::Unsupported);
        }

        let stored_checksum = parse_octal(&header[148..156]).ok_or(TarError::BadChecksum)?;
        let actual_checksum = checksum(header) as u64;
        if stored_checksum != actual_checksum {
            return Err(TarError::BadChecksum);
        }

        let name = parse_name(&header[0..100])?;
        let prefix = parse_name(&header[345..500])?;
        let full_name = if prefix.is_empty() {
            String::from(name)
        } else {
            let mut joined = String::with_capacity(prefix.len() + 1 + name.len());
            joined.push_str(prefix);
            joined.push('/');
            joined.push_str(name);
            joined
        };
        if full_name.is_empty() {
            return Err(TarError::BadName);
        }

        let size = parse_octal(&header[124..136]).ok_or(TarError::BadSize)? as usize;
        let mode = parse_octal(&header[100..108]).unwrap_or(0o644) as u32;
        let typeflag = header[156];

        offset += BLOCK;
        let data_end = offset.checked_add(size).ok_or(TarError::Truncated)?;
        if data_end > data.len() {
            return Err(TarError::Truncated);
        }
        let payload = &data[offset..data_end];

        let is_dir = typeflag == b'5' || full_name.ends_with('/');
        let is_regular = typeflag == b'0' || typeflag == 0;
        if is_regular || is_dir {
            entries.push(Entry {
                name: trim_trailing_slash(full_name),
                data: if is_dir { &[] } else { payload },
                mode,
                is_dir,
            });
        }

        let padded = size.div_ceil(BLOCK) * BLOCK;
        offset = offset.checked_add(padded).ok_or(TarError::Truncated)?;
    }

    Ok(entries)
}

fn checksum(header: &[u8]) -> u32 {
    let mut sum = 0u32;
    for (index, &byte) in header.iter().enumerate() {
        sum += if (148..156).contains(&index) {
            b' ' as u32
        } else {
            byte as u32
        };
    }
    sum
}

fn parse_name(field: &[u8]) -> Result<&str, TarError> {
    let end = field.iter().position(|&byte| byte == 0).unwrap_or(field.len());
    core::str::from_utf8(&field[..end]).map_err(|_| TarError::BadName)
}

fn parse_octal(field: &[u8]) -> Option<u64> {
    let mut value = 0u64;
    let mut seen = false;
    for &byte in field {
        match byte {
            b'0'..=b'7' => {
                value = value.checked_mul(8)?.checked_add((byte - b'0') as u64)?;
                seen = true;
            }
            b' ' | 0 => {
                if seen {
                    break;
                }
            }
            _ => return None,
        }
    }
    Some(value)
}

fn trim_trailing_slash(mut name: String) -> String {
    while name.ends_with('/') {
        name.pop();
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(name: &str, size: usize, typeflag: u8) -> [u8; BLOCK] {
        let mut block = [0u8; BLOCK];
        block[..name.len()].copy_from_slice(name.as_bytes());
        block[100..107].copy_from_slice(b"0000644");
        block[108] = 0;
        let size_text = alloc::format!("{:011o}", size);
        block[124..135].copy_from_slice(size_text.as_bytes());
        block[135] = 0;
        block[156] = typeflag;
        block[257..263].copy_from_slice(b"ustar\0");
        block[263..265].copy_from_slice(b"00");
        for byte in &mut block[148..156] {
            *byte = b' ';
        }
        let sum = checksum(&block);
        let text = alloc::format!("{:06o}\0 ", sum);
        block[148..156].copy_from_slice(text.as_bytes());
        block
    }

    #[test]
    fn parses_regular_file_and_directory() {
        let mut archive = Vec::new();
        archive.extend_from_slice(&header("bin/", 0, b'5'));
        archive.extend_from_slice(&header("bin/hello", 5, b'0'));
        archive.extend_from_slice(b"hello");
        archive.resize(archive.len() + (BLOCK - 5), 0);
        archive.extend_from_slice(&[0u8; BLOCK * 2]);

        let entries = parse(&archive).expect("parse");
        assert_eq!(entries.len(), 2);
        assert!(entries[0].is_dir);
        assert_eq!(entries[0].name, "bin");
        assert_eq!(entries[1].name, "bin/hello");
        assert_eq!(entries[1].data, b"hello");
    }

    #[test]
    fn rejects_bad_checksum() {
        let mut archive = Vec::new();
        let mut block = header("x", 0, b'0');
        block[0] = b'y';
        archive.extend_from_slice(&block);
        archive.extend_from_slice(&[0u8; BLOCK * 2]);
        assert_eq!(parse(&archive), Err(TarError::BadChecksum));
    }

    #[test]
    fn stops_at_zero_block() {
        let archive = [0u8; BLOCK * 2];
        assert!(parse(&archive).expect("parse").is_empty());
    }
}
