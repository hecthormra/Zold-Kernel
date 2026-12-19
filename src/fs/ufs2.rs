//! UFS2 filesystem with read/write support over a block device.
//!
//! The on-disk layout follows the FreeBSD UFS2 on-disk format: a 1376-byte
//! superblock at byte 65536, one cylinder group with inode/free-block
//! bitmaps, 256-byte UFS2 inodes with direct and indirect block pointers, and
//! 512-byte `DIRBLKSIZ` directory segments.
//!
//! Unlike the bootstrap milestone, the image is no longer a `&mut [u8]` in
//! RAM.  `Ufs` now owns a `Box<dyn BlockDevice>` and a small sector cache, so
//! the root filesystem can live on a real AHCI/ATA disk.  Sectors are read
//! from (and flushed back to) the device on demand; unwritten sectors are
//! never prefetched.

use alloc::collections::BTreeMap;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::fs::block::{BlockDevice, SECTOR_SIZE, Sector};

pub const DISK_BYTES: usize = 16 * 1024 * 1024;

const FRAG_SIZE: usize = 1024;
const BLOCK_SIZE: usize = 8192;
const FRAGS_PER_BLOCK: usize = BLOCK_SIZE / FRAG_SIZE;
const INODE_SIZE: usize = 256;
const INODES_PER_BLOCK: usize = BLOCK_SIZE / INODE_SIZE;
const INODES_PER_FRAGMENT: usize = FRAG_SIZE / INODE_SIZE;
const INODES_PER_GROUP: usize = 2048;
const FRAGS_PER_GROUP: usize = 16384;
const FS_FRAGS: usize = FRAGS_PER_GROUP;
const GROUPS: usize = 1;

const SBLOCK_OFFSET: usize = 65536;
const SBLOCK_FRAG: usize = 72;
const CBLOCK_FRAG: usize = 80;
const INODE_FRAG: usize = 88;
const SUMMARY_FRAG: usize = 600;
/// First block-aligned fragment that may hold file data.  Fragment 600 holds
/// the cylinder-group summary area (one fragment); the rest of that block is
/// tracked as free fragments but never handed out as a whole block.
const DATA_FRAG: usize = 608;

const NDADDR: usize = 12;
const NIADDR: usize = 3;
const NINDIR: usize = BLOCK_SIZE / 8;

const ROOT_INO: u64 = 2;
const DIRBLKSIZ: usize = 512;
const DIR_RECORD_HEADER: usize = 8;
const MAX_NAME: usize = 255;

const DT_REG: u8 = 8;
const DT_DIR: u8 = 4;

pub const IFMT: u16 = 0o170000;
pub const IFREG: u16 = 0o100000;
pub const IFDIR: u16 = 0o040000;
pub const IFCHR: u16 = 0o020000;
pub const IFBLK: u16 = 0o060000;

const FS_UFS2_MAGIC: u32 = 0x1954_0119;
const CG_MAGIC: u32 = 0x0009_0255;

// Cylinder-group bitmap offsets inside `struct cg`.
const CG_MAGIC_OFF: usize = 4;
const CG_NDBLK_OFF: usize = 20;
const CG_CS_OFF: usize = 24;
const CG_IROTOR_OFF: usize = 48;
const CG_IUSEDOFF_OFF: usize = 92;
const CG_FREEOFF_OFF: usize = 96;
const CG_NEXTFREEOFF_OFF: usize = 100;
const CG_NIBLK_OFF: usize = 116;
const CG_INITEDIBLK_OFF: usize = 120;
const CG_SIZE_OFF: usize = 136;
const CG_IUSED: usize = 168;
const CG_FREE: usize = 424;
const CG_NEXTFREE: usize = 2472;
const CG_BYTES: usize = 3072;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UfsError {
    NotFound,
    NotDirectory,
    IsDirectory,
    Exists,
    NoSpace,
    ReadOnly,
    NameTooLong,
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meta {
    pub ino: u64,
    pub mode: u16,
    pub nlink: u16,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub blocks: u64,
}

impl Meta {
    pub fn is_dir(&self) -> bool {
        self.mode & IFMT == IFDIR
    }

    pub fn is_file(&self) -> bool {
        self.mode & IFMT == IFREG
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    pub bytes: usize,
    pub files: usize,
    pub directories: usize,
    pub free_blocks: u64,
    pub free_inodes: u64,
}

// -----------------------------------------------------------------------
// Sector cache: bridges the byte-oriented UFS2 layout and the 512-byte
// sector-oriented block device.
// -----------------------------------------------------------------------

/// Caches 512-byte sectors read from (and written back to) the block device.
///
/// A sector is loaded from the device on first access (cache miss).  Writes
/// update the cached copy and mark the sector dirty; [`flush`] writes all
/// dirty sectors back to the device.  Each public filesystem operation ends
/// with a flush so on-disk state is consistent after every call.
struct CacheEntry {
    sector: Sector,
    dirty: bool,
}

struct SectorCache {
    device: Box<dyn BlockDevice>,
    // Indexed by LBA: the cache can hold every sector of the 16 MiB image,
    // so lookups must not be linear in the number of cached sectors.
    entries: BTreeMap<u64, CacheEntry>,
}

impl SectorCache {
    fn new(device: Box<dyn BlockDevice>) -> Self {
        Self {
            device,
            entries: BTreeMap::new(),
        }
    }

    /// Ensure sector `lba` is resident in the cache, loading it from the
    /// device on a cache miss.
    fn ensure(&mut self, lba: u64) -> Result<(), UfsError> {
        if self.entries.contains_key(&lba) {
            return Ok(());
        }
        let mut sector = [0u8; SECTOR_SIZE];
        if !self.device.read_sector(lba, &mut sector) {
            return Err(UfsError::Invalid);
        }
        self.entries.insert(lba, CacheEntry { sector, dirty: false });
        Ok(())
    }

    fn entry(&mut self, lba: u64) -> Result<&Sector, UfsError> {
        self.ensure(lba)?;
        Ok(&self.entries.get(&lba).unwrap().sector)
    }

    /// Mark sector `lba` dirty and return a mutable reference to it.
    fn entry_mut(&mut self, lba: u64) -> Result<&mut Sector, UfsError> {
        self.ensure(lba)?;
        let entry = self.entries.get_mut(&lba).unwrap();
        entry.dirty = true;
        Ok(&mut entry.sector)
    }

    /// Write all dirty sectors back to the device.
    fn flush(&mut self) -> Result<(), UfsError> {
        for (&lba, entry) in self.entries.iter_mut() {
            if entry.dirty {
                if !self.device.write_sector(lba, &entry.sector) {
                    return Err(UfsError::Invalid);
                }
                entry.dirty = false;
            }
        }
        Ok(())
    }

    /// Read `buf.len()` bytes from byte offset `offset` into `buf`.
    fn read_bytes(&mut self, offset: usize, buf: &mut [u8]) -> Result<(), UfsError> {
        if buf.is_empty() {
            return Ok(());
        }
        let mut done = 0;
        let mut pos = offset;
        while done < buf.len() {
            let lba = (pos / SECTOR_SIZE) as u64;
            let within = pos % SECTOR_SIZE;
            let remaining = buf.len() - done;
            let amount = remaining.min(SECTOR_SIZE - within);
            let sector = self.entry(lba)?;
            buf[done..done + amount].copy_from_slice(&sector[within..within + amount]);
            done += amount;
            pos += amount;
        }
        Ok(())
    }

    /// Write `data` at byte offset `offset`, marking affected sectors dirty.
    fn write_bytes(&mut self, offset: usize, data: &[u8]) -> Result<(), UfsError> {
        if data.is_empty() {
            return Ok(());
        }
        let mut done = 0;
        let mut pos = offset;
        while done < data.len() {
            let lba = (pos / SECTOR_SIZE) as u64;
            let within = pos % SECTOR_SIZE;
            let remaining = data.len() - done;
            let amount = remaining.min(SECTOR_SIZE - within);
            let sector = self.entry_mut(lba)?;
            sector[within..within + amount].copy_from_slice(&data[done..done + amount]);
            done += amount;
            pos += amount;
        }
        Ok(())
    }

    /// Zero `len` bytes at byte offset `offset`, marking sectors dirty.
    fn zero_bytes(&mut self, offset: usize, len: usize) -> Result<(), UfsError> {
        if len == 0 {
            return Ok(());
        }
        let end = offset + len;
        let mut pos = offset;
        while pos < end {
            let lba = (pos / SECTOR_SIZE) as u64;
            let within = pos % SECTOR_SIZE;
            let amount = (end - pos).min(SECTOR_SIZE - within);
            if within == 0 && amount == SECTOR_SIZE {
                // Whole sector: replace with zeros without a disk read.
                if let Some(entry) = self.entries.get_mut(&lba) {
                    entry.sector = [0u8; SECTOR_SIZE];
                    entry.dirty = true;
                } else {
                    self.entries.insert(
                        lba,
                        CacheEntry {
                            sector: [0u8; SECTOR_SIZE],
                            dirty: true,
                        },
                    );
                }
            } else {
                let sector = self.entry_mut(lba)?;
                sector[within..within + amount].fill(0);
            }
            pos += amount;
        }
        Ok(())
    }
}

// -----------------------------------------------------------------------
// Ufs: the filesystem itself.
// -----------------------------------------------------------------------

pub struct Ufs {
    cache: SectorCache,
}

impl Ufs {
    /// Build a Ufs on top of an arbitrary block device (a disk partition,
    /// for example).
    pub fn on_device(device: Box<dyn BlockDevice>) -> Self {
        Self {
            cache: SectorCache::new(device),
        }
    }

    /// Build a Ufs backed by an in-RAM `Vec<u8>` (tests and fallback).
    pub fn from_vec(data: Vec<u8>) -> Self {
        use crate::fs::block::RamDisk;
        Self::on_device(Box::new(RamDisk::new(data)))
    }

    /// Returns `true` when the underlying device holds a valid UFS2
    /// superblock (magic number matches).  Used to tell a formatted disk
    /// apart from a blank or foreign filesystem before mounting it as root.
    pub fn probe_magic(&mut self) -> Result<bool, UfsError> {
        let mut buf = [0u8; 4];
        self.cache.read_bytes(SBLOCK_OFFSET + 1372, &mut buf)?;
        Ok(u32::from_le_bytes(buf) == FS_UFS2_MAGIC)
    }

    fn cache(&mut self) -> &mut SectorCache {
        &mut self.cache
    }

    // ------------------------------------------------------------------
    // Little-endian field helpers (all go through the sector cache).
    // ------------------------------------------------------------------

    fn rd8(&mut self, offset: usize) -> u8 {
        let mut b = [0u8; 1];
        self.cache.read_bytes(offset, &mut b).expect("ufs2 read");
        b[0]
    }

    fn rd16(&mut self, offset: usize) -> u16 {
        let mut b = [0u8; 2];
        self.cache.read_bytes(offset, &mut b).expect("ufs2 read");
        u16::from_le_bytes(b)
    }

    fn rd32(&mut self, offset: usize) -> u32 {
        let mut b = [0u8; 4];
        self.cache.read_bytes(offset, &mut b).expect("ufs2 read");
        u32::from_le_bytes(b)
    }

    fn rd64(&mut self, offset: usize) -> u64 {
        let mut b = [0u8; 8];
        self.cache.read_bytes(offset, &mut b).expect("ufs2 read");
        u64::from_le_bytes(b)
    }

    fn wr8(&mut self, offset: usize, value: u8) {
        self.cache.write_bytes(offset, &[value]).expect("ufs2 write");
    }

    fn wr16(&mut self, offset: usize, value: u16) {
        self.cache.write_bytes(offset, &value.to_le_bytes()).expect("ufs2 write");
    }

    fn wr32(&mut self, offset: usize, value: u32) {
        self.cache.write_bytes(offset, &value.to_le_bytes()).expect("ufs2 write");
    }

    fn wr64(&mut self, offset: usize, value: u64) {
        self.cache.write_bytes(offset, &value.to_le_bytes()).expect("ufs2 write");
    }

    // ------------------------------------------------------------------
    // Formatting
    // ------------------------------------------------------------------

    /// Write a fresh UFS2 filesystem with a root directory.
    pub fn format(&mut self) -> Result<(), UfsError> {
        if self.cache.device.sectors() < (DISK_BYTES / SECTOR_SIZE) as u64 {
            return Err(UfsError::NoSpace);
        }
        // Do not pre-zero the whole disk: unwritten sectors read back as
        // whatever is on the device (zeros on a blank disk), which is exactly
        // the starting state the bitmaps need (all bits clear = all used).

        let free_blocks = self.total_data_blocks() as i32;
        self.write_superblock(free_blocks)?;

        // Duplicate superblock inside cylinder group 0, as newfs does.
        let primary: Vec<u8> = {
            let mut buf = Vec::new();
            buf.resize(1376, 0);
            self.cache.read_bytes(SBLOCK_OFFSET, &mut buf)?;
            buf
        };
        let duplicate = SBLOCK_FRAG * FRAG_SIZE;
        self.cache.write_bytes(duplicate, &primary)?;

        self.init_cylinder_group(free_blocks)?;

        // Reserve inodes 0 and 1, plus the root inode.
        for ino in 0..=ROOT_INO {
            self.set_bit(CG_IUSED, ino as usize, true)?;
        }
        self.set_cs(1, free_blocks, (INODES_PER_GROUP as i32) - 3, 7)?;
        self.sync_totals()?;

        let block = self.allocate_block()?;
        self.write_directory_record(block, 0, Self::dirent_size(".") as u16, ROOT_INO, DT_DIR, ".")?;
        self.write_directory_record(
            block,
            Self::dirent_size("."),
            (DIRBLKSIZ - Self::dirent_size(".")) as u16,
            ROOT_INO,
            DT_DIR,
            "..",
        )?;

        let mut root = Inode::empty(ROOT_INO);
        root.mode = IFDIR | 0o755;
        root.nlink = 2;
        root.size = DIRBLKSIZ as u64;
        root.db[0] = block;
        root.blocks = FRAGS_PER_BLOCK as u64 * (BLOCK_SIZE as u64 / 512);
        self.write_inode(&root)?;
        self.sync_totals()?;
        self.cache.flush()?;
        Ok(())
    }

    fn total_data_blocks(&self) -> usize {
        (FS_FRAGS - DATA_FRAG) / FRAGS_PER_BLOCK
    }

    fn write_superblock(&mut self, free_blocks: i32) -> Result<(), UfsError> {
        let base = SBLOCK_OFFSET;
        self.wr32(base + 8, SBLOCK_FRAG as u32);            // fs_sblkno
        self.wr32(base + 12, CBLOCK_FRAG as u32);           // fs_cblkno
        self.wr32(base + 16, INODE_FRAG as u32);            // fs_iblkno
        self.wr32(base + 20, (SUMMARY_FRAG + 8) as u32);    // fs_dblkno
        self.wr32(base + 24, 0);                            // fs_old_cgoffset
        self.wr32(base + 28, 0xFFFF_FFFF);                  // fs_old_cgmask
        self.wr32(base + 36, FS_FRAGS as u32);              // fs_old_size
        self.wr32(base + 40, (FS_FRAGS - SBLOCK_FRAG) as u32); // fs_old_dsize
        self.wr32(base + 44, GROUPS as u32);                // fs_ncg
        self.wr32(base + 48, BLOCK_SIZE as u32);            // fs_bsize
        self.wr32(base + 52, FRAG_SIZE as u32);             // fs_fsize
        self.wr32(base + 56, FRAGS_PER_BLOCK as u32);       // fs_frag
        self.wr32(base + 60, 8);                            // fs_minfree
        self.wr32(base + 64, 0);                            // fs_old_rotdelay
        self.wr32(base + 68, 60);                           // fs_old_rps
        self.wr32(base + 72, !(BLOCK_SIZE as u32 - 1));     // fs_bmask
        self.wr32(base + 76, !(FRAG_SIZE as u32 - 1));      // fs_fmask
        self.wr32(base + 80, BLOCK_SIZE.trailing_zeros());  // fs_bshift
        self.wr32(base + 84, FRAG_SIZE.trailing_zeros());   // fs_fshift
        self.wr32(base + 88, 1);                            // fs_maxcontig
        self.wr32(base + 92, 0);                            // fs_maxbpg
        self.wr32(base + 96, FRAGS_PER_BLOCK.trailing_zeros()); // fs_fragshift
        self.wr32(base + 100, 2048);                        // fs_fsbtodb (1024 / 512)
        self.wr32(base + 104, 2048);                        // fs_sbsize (fragroundup of 1376)
        self.wr32(base + 116, NINDIR as u32);               // fs_nindir
        self.wr32(base + 120, INODES_PER_BLOCK as u32);     // fs_inopb
        self.wr32(base + 124, (FRAG_SIZE / 512) as u32);    // fs_old_nspf
        self.wr32(base + 128, 0);                           // fs_optim = FS_OPTTIME
        self.wr32(base + 136, 1);                           // fs_old_interleave
        self.wr32(base + 144, 0x5A4F_4C44);                 // fs_id[0]
        self.wr32(base + 148, 0x5546_5332);                 // fs_id[1] "UFS2"
        self.wr32(base + 152, (SUMMARY_FRAG + 1) as u32);   // fs_old_csaddr
        self.wr32(base + 156, FRAG_SIZE as u32);            // fs_cssize (one fragment)
        self.wr32(base + 160, CG_BYTES as u32);             // fs_cgsize
        self.wr32(base + 184, INODES_PER_GROUP as u32);     // fs_ipg
        self.wr32(base + 188, FRAGS_PER_GROUP as u32);      // fs_fpg

        // fs_old_cstotal (4 x i32 at 192)
        self.wr32(base + 192, 1);
        self.wr32(base + 196, free_blocks as u32);
        self.wr32(base + 200, (INODES_PER_GROUP as i32 - 3) as u32);
        self.wr32(base + 204, 7);

        self.wr8(base + 209, 1); // fs_clean
        self.wr8(base + 212, b'/'); // fs_fsmnt = "/"
        self.wr64(base + 712, 0); // fs_swuid
        self.wr32(base + 860, BLOCK_SIZE as u32); // fs_maxbsize
        self.wr64(base + 880, 0); // fs_metaspace
        self.wr64(base + 992, SBLOCK_OFFSET as u64); // fs_sblockactualloc
        self.wr64(base + 1000, SBLOCK_OFFSET as u64); // fs_sblockloc

        // fs_cstotal (csum_total at 1008)
        self.wr64(base + 1008, 1);
        self.wr64(base + 1016, free_blocks as u64);
        self.wr64(base + 1024, (INODES_PER_GROUP as u64) - 3);
        self.wr64(base + 1032, 7);
        self.wr64(base + 1040, 0);
        self.wr64(base + 1080, FS_FRAGS as u64); // fs_size
        self.wr64(
            base + 1088,
            (FS_FRAGS - SBLOCK_FRAG - (SUMMARY_FRAG + 1 - SBLOCK_FRAG)) as u64,
        ); // fs_dsize
        self.wr64(base + 1096, (SUMMARY_FRAG + 1) as u64); // fs_csaddr

        self.wr32(base + 1316, 0); // fs_contigsumsize (no cluster maps)
        self.wr32(base + 1320, ((NDADDR + NIADDR) * 8) as u32); // fs_maxsymlinklen
        self.wr32(base + 1324, 2); // fs_old_inodefmt = FS_44INODEFMT

        let mut max_file = BLOCK_SIZE as u64 * NDADDR as u64 - 1;
        let mut sizepb = BLOCK_SIZE as u64;
        for _ in 0..NIADDR {
            sizepb = sizepb.saturating_mul(NINDIR as u64);
            max_file = max_file.saturating_add(sizepb);
        }
        self.wr64(base + 1328, max_file); // fs_maxfilesize
        self.wr64(base + 1336, !(BLOCK_SIZE as u64 - 1)); // fs_qbmask
        self.wr64(base + 1344, !(FRAG_SIZE as u64 - 1)); // fs_qfmask
        self.wr32(base + 1356, 1); // fs_old_postblformat
        self.wr32(base + 1360, 1); // fs_old_nrpos
        self.wr32(base + 1372, FS_UFS2_MAGIC);
        Ok(())
    }

    fn init_cylinder_group(&mut self, free_blocks: i32) -> Result<(), UfsError> {
        let base = CBLOCK_FRAG * FRAG_SIZE;
        self.cache.zero_bytes(base, CG_BYTES)?;
        self.wr32(base + CG_MAGIC_OFF, CG_MAGIC);
        self.wr32(base + CG_NDBLK_OFF, FS_FRAGS as u32);
        self.wr32(base + CG_IUSEDOFF_OFF, CG_IUSED as u32);
        self.wr32(base + CG_FREEOFF_OFF, CG_FREE as u32);
        self.wr32(base + CG_NEXTFREEOFF_OFF, CG_NEXTFREE as u32);
        self.wr32(base + CG_NIBLK_OFF, INODES_PER_GROUP as u32);
        self.wr32(base + CG_INITEDIBLK_OFF, INODES_PER_GROUP as u32);
        self.wr64(base + CG_SIZE_OFF, 0);

        // Mark whole data blocks free; fragments before DATA_FRAG stay used.
        let first_block = DATA_FRAG / FRAGS_PER_BLOCK;
        let last_block = FS_FRAGS / FRAGS_PER_BLOCK;
        for block in first_block..last_block {
            let frag = block * FRAGS_PER_BLOCK;
            for index in 0..FRAGS_PER_BLOCK {
                self.set_bit(CG_FREE, frag + index, true)?;
            }
        }
        let mut cs = [0i32; 4];
        cs[0] = 0;
        cs[1] = free_blocks;
        cs[2] = INODES_PER_GROUP as i32;
        cs[3] = 7;
        for (index, value) in cs.iter().enumerate() {
            self.wr32(base + CG_CS_OFF + index * 4, *value as u32);
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Bitmaps and counters
    // ------------------------------------------------------------------

    fn bit(&mut self, bitmap: usize, index: usize) -> Result<bool, UfsError> {
        let byte_offset = CBLOCK_FRAG * FRAG_SIZE + bitmap + index / 8;
        let mut b = [0u8; 1];
        self.cache.read_bytes(byte_offset, &mut b)?;
        Ok(b[0] & (1 << (index % 8)) != 0)
    }

    fn set_bit(&mut self, bitmap: usize, index: usize, value: bool) -> Result<(), UfsError> {
        let byte_offset = CBLOCK_FRAG * FRAG_SIZE + bitmap + index / 8;
        let mut b = [0u8; 1];
        self.cache.read_bytes(byte_offset, &mut b)?;
        let mask = 1u8 << (index % 8);
        if value {
            b[0] |= mask;
        } else {
            b[0] &= !mask;
        }
        self.cache.write_bytes(byte_offset, &b)?;
        Ok(())
    }

    fn set_cs(&mut self, ndir: i32, nbfree: i32, nifree: i32, nffree: i32) -> Result<(), UfsError> {
        let base = CBLOCK_FRAG * FRAG_SIZE + CG_CS_OFF;
        self.wr32(base, ndir as u32);
        self.wr32(base + 4, nbfree as u32);
        self.wr32(base + 8, nifree as u32);
        self.wr32(base + 12, nffree as u32);
        Ok(())
    }

    fn cs(&mut self) -> Result<[i32; 4], UfsError> {
        let base = CBLOCK_FRAG * FRAG_SIZE + CG_CS_OFF;
        Ok([
            self.rd32(base) as i32,
            self.rd32(base + 4) as i32,
            self.rd32(base + 8) as i32,
            self.rd32(base + 12) as i32,
        ])
    }

    fn sync_totals(&mut self) -> Result<(), UfsError> {
        let cs = self.cs()?;
        // fs_old_cstotal (4 x i32 at 192)
        for (index, value) in cs.iter().enumerate() {
            self.wr32(SBLOCK_OFFSET + 192 + index * 4, *value as u32);
        }
        // fs_cstotal (csum_total at 1008)
        for (index, value) in cs.iter().enumerate() {
            self.wr64(SBLOCK_OFFSET + 1008 + index * 8, *value as u64);
        }
        Ok(())
    }

    fn adjust_free_blocks(&mut self, delta: i32) -> Result<(), UfsError> {
        let cs = self.cs()?;
        self.set_cs(cs[0], cs[1] + delta, cs[2], cs[3])
    }

    fn adjust_free_inodes(&mut self, delta: i32) -> Result<(), UfsError> {
        let cs = self.cs()?;
        self.set_cs(cs[0], cs[1], cs[2] + delta, cs[3])
    }

    fn adjust_directories(&mut self, delta: i32) -> Result<(), UfsError> {
        let cs = self.cs()?;
        self.set_cs(cs[0] + delta, cs[1], cs[2], cs[3])
    }

    // ------------------------------------------------------------------
    // Block and inode allocation
    // ------------------------------------------------------------------

    fn allocate_block(&mut self) -> Result<u64, UfsError> {
        let first_block = DATA_FRAG / FRAGS_PER_BLOCK;
        let last_block = FS_FRAGS / FRAGS_PER_BLOCK;
        for block in first_block..last_block {
            let frag = block * FRAGS_PER_BLOCK;
            let mut free = true;
            for index in 0..FRAGS_PER_BLOCK {
                if !self.bit(CG_FREE, frag + index)? {
                    free = false;
                    break;
                }
            }
            if !free {
                continue;
            }
            for index in 0..FRAGS_PER_BLOCK {
                self.set_bit(CG_FREE, frag + index, false)?;
            }
            self.adjust_free_blocks(-1)?;
            self.sync_totals()?;
            let offset = frag * FRAG_SIZE;
            self.cache.zero_bytes(offset, BLOCK_SIZE)?;
            return Ok(frag as u64);
        }
        Err(UfsError::NoSpace)
    }

    fn free_block(&mut self, frag: u64) -> Result<(), UfsError> {
        let frag = frag as usize;
        if frag < DATA_FRAG || frag >= FS_FRAGS {
            return Ok(());
        }
        for index in 0..FRAGS_PER_BLOCK {
            self.set_bit(CG_FREE, frag + index, true)?;
        }
        self.adjust_free_blocks(1)
    }

    fn allocate_inode(&mut self) -> Result<u64, UfsError> {
        for ino in (ROOT_INO as usize + 1)..INODES_PER_GROUP {
            if !self.bit(CG_IUSED, ino)? {
                self.set_bit(CG_IUSED, ino, true)?;
                self.adjust_free_inodes(-1)?;
                self.sync_totals()?;
                let offset = self.inode_offset(ino as u64);
                self.cache.zero_bytes(offset, INODE_SIZE)?;
                return Ok(ino as u64);
            }
        }
        Err(UfsError::NoSpace)
    }

    fn free_inode(&mut self, ino: u64) -> Result<(), UfsError> {
        if ino <= ROOT_INO {
            return Ok(());
        }
        let index = ino as usize;
        if index < INODES_PER_GROUP && self.bit(CG_IUSED, index)? {
            self.set_bit(CG_IUSED, index, false)?;
            self.adjust_free_inodes(1)?;
            self.sync_totals()?;
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Inodes
    // ------------------------------------------------------------------

    fn inode_offset(&self, ino: u64) -> usize {
        let group = (ino / INODES_PER_GROUP as u64) as usize;
        let index = (ino % INODES_PER_GROUP as u64) as usize;
        let block = index / INODES_PER_BLOCK;
        let slot = index % INODES_PER_BLOCK;
        group * FRAGS_PER_GROUP * FRAG_SIZE
            + (INODE_FRAG + block * FRAGS_PER_BLOCK) * FRAG_SIZE
            + slot * INODE_SIZE
    }

    fn read_inode(&mut self, ino: u64) -> Result<Inode, UfsError> {
        if ino == 0 || ino > (GROUPS * INODES_PER_GROUP) as u64 {
            return Err(UfsError::NotFound);
        }
        if !self.bit(CG_IUSED, ino as usize)? {
            return Err(UfsError::NotFound);
        }
        let offset = self.inode_offset(ino);
        let mut inode = Inode::empty(ino);
        inode.mode = self.rd16(offset);
        inode.nlink = self.rd16(offset + 2);
        inode.uid = self.rd32(offset + 4);
        inode.gid = self.rd32(offset + 8);
        inode.size = self.rd64(offset + 16);
        inode.blocks = self.rd64(offset + 24);
        for slot in 0..NDADDR {
            inode.db[slot] = self.rd64(offset + 112 + slot * 8);
        }
        for slot in 0..NIADDR {
            inode.ib[slot] = self.rd64(offset + 208 + slot * 8);
        }
        Ok(inode)
    }

    fn write_inode(&mut self, inode: &Inode) -> Result<(), UfsError> {
        let offset = self.inode_offset(inode.ino);
        self.wr16(offset, inode.mode);
        self.wr16(offset + 2, inode.nlink);
        self.wr32(offset + 4, inode.uid);
        self.wr32(offset + 8, inode.gid);
        self.wr32(offset + 12, BLOCK_SIZE as u32);
        self.wr64(offset + 16, inode.size);
        self.wr64(offset + 24, inode.blocks);
        // timestamps stay zero: the bootstrap kernel has no wall clock.
        for slot in 0..NDADDR {
            self.wr64(offset + 112 + slot * 8, inode.db[slot]);
        }
        for slot in 0..NIADDR {
            self.wr64(offset + 208 + slot * 8, inode.ib[slot]);
        }
        Ok(())
    }

    fn block_pointer(&mut self, inode: &Inode, block: u64) -> Result<Option<u64>, UfsError> {
        let index = block as usize;
        if index < NDADDR {
            return Ok((inode.db[index] != 0).then_some(inode.db[index]));
        }
        let index = index - NDADDR;
        if index < NINDIR {
            if inode.ib[0] == 0 {
                return Ok(None);
            }
            let entry = self.rd64(inode.ib[0] as usize * FRAG_SIZE + index * 8);
            return Ok((entry != 0).then_some(entry));
        }
        let index = index - NINDIR;
        if index < NINDIR * NINDIR {
            if inode.ib[1] == 0 {
                return Ok(None);
            }
            let l1 = self.rd64(inode.ib[1] as usize * FRAG_SIZE + (index / NINDIR) * 8);
            if l1 == 0 {
                return Ok(None);
            }
            let entry = self.rd64(l1 as usize * FRAG_SIZE + (index % NINDIR) * 8);
            return Ok((entry != 0).then_some(entry));
        }
        Ok(None)
    }

    /// Ensure a data block exists for `block` and return its fragment address.
    fn ensure_block(&mut self, inode: &mut Inode, block: u64) -> Result<u64, UfsError> {
        let index = block as usize;
        if index < NDADDR {
            if inode.db[index] == 0 {
                inode.db[index] = self.allocate_block()?;
            }
            return Ok(inode.db[index]);
        }
        let index = index - NDADDR;
        if index < NINDIR {
            if inode.ib[0] == 0 {
                inode.ib[0] = self.allocate_block()?;
            }
            let entry_offset = inode.ib[0] as usize * FRAG_SIZE + index * 8;
            let mut entry = self.rd64(entry_offset);
            if entry == 0 {
                entry = self.allocate_block()?;
                self.wr64(entry_offset, entry);
            }
            return Ok(entry);
        }
        let index = index - NINDIR;
        if index < NINDIR * NINDIR {
            if inode.ib[1] == 0 {
                inode.ib[1] = self.allocate_block()?;
            }
            let l1_offset = inode.ib[1] as usize * FRAG_SIZE + (index / NINDIR) * 8;
            let mut l1 = self.rd64(l1_offset);
            if l1 == 0 {
                l1 = self.allocate_block()?;
                self.wr64(l1_offset, l1);
            }
            let entry_offset = l1 as usize * FRAG_SIZE + (index % NINDIR) * 8;
            let mut entry = self.rd64(entry_offset);
            if entry == 0 {
                entry = self.allocate_block()?;
                self.wr64(entry_offset, entry);
            }
            return Ok(entry);
        }
        Err(UfsError::NoSpace)
    }

    fn inode_read(&mut self, inode: &Inode, offset: u64, buffer: &mut [u8]) -> Result<usize, UfsError> {
        if offset >= inode.size {
            return Ok(0);
        }
        let available = (inode.size - offset) as usize;
        let count = available.min(buffer.len());
        let mut done = 0usize;
        while done < count {
            let position = offset + done as u64;
            let block = position / BLOCK_SIZE as u64;
            let within = (position % BLOCK_SIZE as u64) as usize;
            let amount = (count - done).min(BLOCK_SIZE - within);
            match self.block_pointer(inode, block)? {
                Some(frag) => {
                    let start = frag as usize * FRAG_SIZE + within;
                    self.cache.read_bytes(start, &mut buffer[done..done + amount])?;
                }
                None => buffer[done..done + amount].fill(0),
            }
            done += amount;
        }
        Ok(count)
    }

    fn inode_write(&mut self, ino: u64, offset: u64, data: &[u8]) -> Result<usize, UfsError> {
        if data.is_empty() {
            return Ok(0);
        }
        let mut inode = self.read_inode(ino)?;
        if inode.is_dir() && offset + data.len() as u64 > inode.size {
            return Err(UfsError::Invalid);
        }
        let mut done = 0usize;
        while done < data.len() {
            let position = offset + done as u64;
            let block = position / BLOCK_SIZE as u64;
            let within = (position % BLOCK_SIZE as u64) as usize;
            let amount = (data.len() - done).min(BLOCK_SIZE - within);
            let frag = self.ensure_block(&mut inode, block)?;
            let start = frag as usize * FRAG_SIZE + within;
            self.cache.write_bytes(start, &data[done..done + amount])?;
            done += amount;
        }
        if offset + data.len() as u64 > inode.size {
            inode.size = offset + data.len() as u64;
        }
        inode.blocks = self.recount_blocks(&inode)? * (BLOCK_SIZE as u64 / 512);
        self.write_inode(&inode)?;
        Ok(data.len())
    }

    fn recount_blocks(&mut self, inode: &Inode) -> Result<u64, UfsError> {
        let mut blocks = 0u64;
        for pointer in inode.db {
            if pointer != 0 {
                blocks += 1;
            }
        }
        if inode.ib[0] != 0 {
            blocks += 1;
            for index in 0..NINDIR {
                if self.rd64(inode.ib[0] as usize * FRAG_SIZE + index * 8) != 0 {
                    blocks += 1;
                }
            }
        }
        if inode.ib[1] != 0 {
            blocks += 1;
            for index in 0..NINDIR {
                let l1 = self.rd64(inode.ib[1] as usize * FRAG_SIZE + index * 8);
                if l1 != 0 {
                    blocks += 1;
                }
                if l1 != 0 {
                    for second in 0..NINDIR {
                        if self.rd64(l1 as usize * FRAG_SIZE + second * 8) != 0 {
                            blocks += 1;
                        }
                    }
                }
            }
        }
        if inode.ib[2] != 0 {
            blocks += 1;
        }
        Ok(blocks)
    }

    fn free_inode_blocks(&mut self, inode: &Inode) -> Result<(), UfsError> {
        for pointer in inode.db {
            if pointer != 0 {
                self.free_block(pointer)?;
            }
        }
        if inode.ib[0] != 0 {
            for index in 0..NINDIR {
                let pointer = self.rd64(inode.ib[0] as usize * FRAG_SIZE + index * 8);
                if pointer != 0 {
                    self.free_block(pointer)?;
                }
            }
            self.free_block(inode.ib[0])?;
        }
        if inode.ib[1] != 0 {
            for index in 0..NINDIR {
                let l1 = self.rd64(inode.ib[1] as usize * FRAG_SIZE + index * 8);
                if l1 != 0 {
                    for second in 0..NINDIR {
                        let pointer = self.rd64(l1 as usize * FRAG_SIZE + second * 8);
                        if pointer != 0 {
                            self.free_block(pointer)?;
                        }
                    }
                    self.free_block(l1)?;
                }
            }
            self.free_block(inode.ib[1])?;
        }
        if inode.ib[2] != 0 {
            self.free_block(inode.ib[2])?;
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Directories
    // ------------------------------------------------------------------

    fn dirent_size(name: &str) -> usize {
        Self::dirent_size_from_namelen(name.len())
    }

    fn dirent_size_from_namelen(namelen: usize) -> usize {
        (DIR_RECORD_HEADER + namelen + 1 + 3) & !3
    }

    /// Escreve um registro de diretório dentro de um buffer de segmento
    /// (512 bytes), preenchendo o restante com zeros.
    fn write_dirent_in_segment(
        segment: &mut [u8],
        position: usize,
        reclen: u16,
        ino: u64,
        dtype: u8,
        name: &str,
    ) {
        segment[position..position + 4].copy_from_slice(&(ino as u32).to_le_bytes());
        segment[position + 4..position + 6].copy_from_slice(&reclen.to_le_bytes());
        segment[position + 6] = dtype;
        segment[position + 7] = name.len() as u8;
        let name_start = position + DIR_RECORD_HEADER;
        segment[name_start..name_start + name.len()].copy_from_slice(name.as_bytes());
        let pad_start = name_start + name.len();
        segment[pad_start..position + reclen as usize].fill(0);
    }

    fn write_directory_record(
        &mut self,
        frag: u64,
        position: usize,
        reclen: u16,
        ino: u64,
        dtype: u8,
        name: &str,
    ) -> Result<(), UfsError> {
        let base = frag as usize * FRAG_SIZE + position;
        self.wr32(base, ino as u32);
        self.wr16(base + 4, reclen);
        self.wr8(base + 6, dtype);
        self.wr8(base + 7, name.len() as u8);
        let name_end = base + DIR_RECORD_HEADER + name.len();
        self.cache.write_bytes(base + DIR_RECORD_HEADER, name.as_bytes())?;
        let pad = name_end..base + reclen as usize;
        if !pad.is_empty() {
            self.cache.zero_bytes(pad.start, pad.len())?;
        }
        Ok(())
    }

    fn read_directory_segment(&mut self, inode: &Inode, offset: u64) -> Result<[u8; DIRBLKSIZ], UfsError> {
        let mut segment = [0u8; DIRBLKSIZ];
        let _ = self.inode_read(inode, offset, &mut segment)?;
        Ok(segment)
    }

    fn dir_lookup(&mut self, dir: &Inode, name: &str) -> Result<Option<u64>, UfsError> {
        if !dir.is_dir() {
            return Ok(None);
        }
        let mut offset = 0u64;
        while offset < dir.size {
            let segment = self.read_directory_segment(dir, offset)?;
            let mut pos = 0usize;
            while pos < DIRBLKSIZ {
                let reclen = u16::from_le_bytes([segment[pos + 4], segment[pos + 5]]) as usize;
                if reclen == 0 {
                    break;
                }
                let ino = u32::from_le_bytes([segment[pos], segment[pos + 1], segment[pos + 2], segment[pos + 3]]) as u64;
                let namelen = segment[pos + 7] as usize;
                if namelen > 0 && namelen <= reclen.saturating_sub(DIR_RECORD_HEADER) {
                    let rec_name = &segment[pos + DIR_RECORD_HEADER..pos + DIR_RECORD_HEADER + namelen];
                    if ino != 0 && rec_name == name.as_bytes() {
                        return Ok(Some(ino));
                    }
                }
                if reclen == 0 {
                    break;
                }
                pos += reclen;
                if pos >= DIRBLKSIZ {
                    break;
                }
            }
            offset += DIRBLKSIZ as u64;
        }
        Ok(None)
    }

    fn dir_add(&mut self, dir_ino: u64, name: &str, ino: u64, dtype: u8) -> Result<(), UfsError> {
        if name.is_empty() || name.len() > MAX_NAME || name.contains('/') {
            return Err(UfsError::NameTooLong);
        }
        let needed = Self::dirent_size(name);
        let mut dir = self.read_inode(dir_ino)?;
        if !dir.is_dir() {
            return Err(UfsError::NotDirectory);
        }

        let mut offset = 0u64;
        while offset < dir.size {
            let mut segment = self.read_directory_segment(&dir, offset)?;
            let mut position = 0usize;
            while position + DIR_RECORD_HEADER <= DIRBLKSIZ {
                let reclen = u16::from_le_bytes([segment[position + 4], segment[position + 5]]) as usize;
                if reclen < DIR_RECORD_HEADER || position + reclen > DIRBLKSIZ {
                    break;
                }
                let existing_ino = u32::from_le_bytes([
                    segment[position],
                    segment[position + 1],
                    segment[position + 2],
                    segment[position + 3],
                ]) as u64;
                let existing_dtype = segment[position + 6];
                let existing_namelen = segment[position + 7] as usize;
                let used = Self::dirent_size_from_namelen(existing_namelen);
                if existing_ino == 0 && reclen >= needed {
                    // Registro livre grande o suficiente: reutiliza.
                    Self::write_dirent_in_segment(
                        &mut segment,
                        position,
                        reclen as u16,
                        ino,
                        dtype,
                        name,
                    );
                    self.inode_write(dir_ino, offset, &segment)?;
                    return Ok(());
                }
                if existing_ino != 0 && reclen >= used + needed {
                    // Divide o registro: encolhe o existente e insere o novo no slack.
                    let existing_name: String = String::from_utf8(
                        segment[position + DIR_RECORD_HEADER..position + DIR_RECORD_HEADER + existing_namelen].to_vec(),
                    )
                    .unwrap_or_default();
                    Self::write_dirent_in_segment(
                        &mut segment,
                        position,
                        used as u16,
                        existing_ino,
                        existing_dtype,
                        &existing_name,
                    );
                    Self::write_dirent_in_segment(
                        &mut segment,
                        position + used,
                        (reclen - used) as u16,
                        ino,
                        dtype,
                        name,
                    );
                    self.inode_write(dir_ino, offset, &segment)?;
                    return Ok(());
                }
                position += reclen;
            }
            offset += DIRBLKSIZ as u64;
        }

        // Não sobrou espaço em nenhum segmento: cresce o diretório por um
        // segmento e escreve o novo registro no início do segmento novo.
        dir.size += DIRBLKSIZ as u64;
        dir.blocks = self.recount_blocks(&dir)? * (BLOCK_SIZE as u64 / 512);
        self.write_inode(&dir)?;
        let new_offset = dir.size - DIRBLKSIZ as u64;
        let mut segment = [0u8; DIRBLKSIZ];
        Self::write_dirent_in_segment(&mut segment, 0, DIRBLKSIZ as u16, ino, dtype, name);
        self.inode_write(dir_ino, new_offset, &segment)?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Path operations
    // ------------------------------------------------------------------

    fn lookup(&mut self, path: &str) -> Result<Inode, UfsError> {
        let mut current = self.read_inode(ROOT_INO)?;
        for component in path.split('/') {
            if component.is_empty() || component == "." {
                continue;
            }
            if !current.is_dir() {
                return Err(UfsError::NotDirectory);
            }
            let child = if component == ".." {
                self.dir_lookup(&current, "..")?.unwrap_or(ROOT_INO)
            } else {
                self.dir_lookup(&current, component)?.ok_or(UfsError::NotFound)?
            };
            current = self.read_inode(child)?;
        }
        Ok(current)
    }

    fn split_parent(path: &str) -> Result<(&str, &str), UfsError> {
        let trimmed = path.trim_matches('/');
        if trimmed.is_empty() {
            return Err(UfsError::Invalid);
        }
        match trimmed.rsplit_once('/') {
            Some((parent, name)) => {
                if name.is_empty() || name.len() > MAX_NAME {
                    return Err(UfsError::NameTooLong);
                }
                Ok((parent, name))
            }
            None => Ok(("", trimmed)),
        }
    }

    fn parent_inode(&mut self, path: &str) -> Result<(u64, String), UfsError> {
        let (parent, name) = Self::split_parent(path)?;
        let inode = self.lookup(parent)?;
        if !inode.is_dir() {
            return Err(UfsError::NotDirectory);
        }
        Ok((inode.ino, String::from(name)))
    }

    // ------------------------------------------------------------------
    // Public filesystem operations
    // ------------------------------------------------------------------

    pub fn lookup_meta(&mut self, path: &str) -> Option<Meta> {
        let inode = self.lookup(path).ok()?;
        Some(Meta {
            ino: inode.ino,
            mode: inode.mode,
            nlink: inode.nlink,
            uid: inode.uid,
            gid: inode.gid,
            size: inode.size,
            blocks: inode.blocks,
        })
    }

    pub fn read_at(&mut self, path: &str, offset: u64, buffer: &mut [u8]) -> Result<usize, UfsError> {
        let inode = self.lookup(path)?;
        if inode.is_dir() {
            return Err(UfsError::IsDirectory);
        }
        self.inode_read(&inode, offset, buffer)
    }

    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>, UfsError> {
        let inode = self.lookup(path)?;
        if inode.is_dir() {
            return Err(UfsError::IsDirectory);
        }
        let mut data = alloc::vec![0u8; inode.size as usize];
        let _ = self.inode_read(&inode, 0, &mut data)?;
        Ok(data)
    }

    pub fn create(&mut self, path: &str, mode: u16) -> Result<(), UfsError> {
        self.create_owned(path, mode, 0, 0)
    }

    /// Create a regular file owned by `uid`/`gid` (the creator's credentials).
    pub fn create_owned(
        &mut self,
        path: &str,
        mode: u16,
        uid: u32,
        gid: u32,
    ) -> Result<(), UfsError> {
        if self.lookup(path).is_ok() {
            return Err(UfsError::Exists);
        }
        let (parent, name) = self.parent_inode(path)?;
        let ino = self.allocate_inode()?;
        let mut inode = Inode::empty(ino);
        inode.mode = IFREG | (mode & 0o7777);
        inode.nlink = 1;
        inode.uid = uid;
        inode.gid = gid;
        self.write_inode(&inode)?;
        self.dir_add(parent, &name, ino, DT_REG)?;
        self.sync_totals()?;
        self.cache.flush()?;
        Ok(())
    }

    pub fn mkdir(&mut self, path: &str, mode: u16) -> Result<(), UfsError> {
        self.mkdir_owned(path, mode, 0, 0)
    }

    /// Create a directory owned by `uid`/`gid`.
    pub fn mkdir_owned(
        &mut self,
        path: &str,
        mode: u16,
        uid: u32,
        gid: u32,
    ) -> Result<(), UfsError> {
        if self.lookup(path).is_ok() {
            return Err(UfsError::Exists);
        }
        let (parent_ino, name) = self.parent_inode(path)?;
        let ino = self.allocate_inode()?;
        let block = self.allocate_block()?;
        self.write_directory_record(block, 0, Self::dirent_size(".") as u16, ino, DT_DIR, ".")?;
        self.write_directory_record(
            block,
            Self::dirent_size("."),
            (DIRBLKSIZ - Self::dirent_size(".")) as u16,
            parent_ino,
            DT_DIR,
            "..",
        )?;
        let mut inode = Inode::empty(ino);
        inode.mode = IFDIR | (mode & 0o7777);
        inode.nlink = 2;
        inode.uid = uid;
        inode.gid = gid;
        inode.size = DIRBLKSIZ as u64;
        inode.db[0] = block;
        inode.blocks = FRAGS_PER_BLOCK as u64 * (BLOCK_SIZE as u64 / 512);
        self.write_inode(&inode)?;
        self.dir_add(parent_ino, &name, ino, DT_DIR)?;
        let mut parent = self.read_inode(parent_ino)?;
        parent.nlink = parent.nlink.saturating_add(1);
        self.write_inode(&parent)?;
        self.adjust_directories(1)?;
        self.sync_totals()?;
        self.cache.flush()?;
        Ok(())
    }

    pub fn mkdir_p(&mut self, path: &str, mode: u16) -> Result<(), UfsError> {
        let mut current = String::new();
        for component in path.split('/').filter(|part| !part.is_empty() && *part != ".") {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(component);
            match self.lookup(&current) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return Err(UfsError::NotDirectory),
                Err(UfsError::NotFound) => self.mkdir(&current, mode)?,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub fn write_at(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<usize, UfsError> {
        let inode = self.lookup(path)?;
        if inode.is_dir() {
            return Err(UfsError::IsDirectory);
        }
        let result = self.inode_write(inode.ino, offset, data)?;
        self.cache.flush()?;
        Ok(result)
    }

    pub fn write_file(&mut self, path: &str, data: &[u8], mode: u16) -> Result<(), UfsError> {
        let _ = self.create(path, mode);
        let _ = self.write_at(path, 0, data)?;
        Ok(())
    }

    pub fn truncate(&mut self, path: &str) -> Result<(), UfsError> {
        let inode = self.lookup(path)?;
        self.free_inode_blocks(&inode)?;
        let mut inode = inode;
        inode.size = 0;
        inode.blocks = 0;
        inode.db = [0; NDADDR];
        inode.ib = [0; NIADDR];
        self.write_inode(&inode)?;
        self.cache.flush()?;
        Ok(())
    }

    /// Replace the permission bits of `path` (the filesystem side of `chmod`).
    pub fn set_mode(&mut self, path: &str, mode: u16) -> Result<(), UfsError> {
        let mut inode = self.lookup(path)?;
        inode.mode = (inode.mode & IFMT) | (mode & 0o7777);
        self.write_inode(&inode)?;
        self.cache.flush()?;
        Ok(())
    }

    /// Replace the owner of `path` (the filesystem side of `chown`).
    pub fn set_owner(&mut self, path: &str, uid: Option<u32>, gid: Option<u32>) -> Result<(), UfsError> {
        let mut inode = self.lookup(path)?;
        if let Some(uid) = uid {
            inode.uid = uid;
        }
        if let Some(gid) = gid {
            inode.gid = gid;
        }
        self.write_inode(&inode)?;
        self.cache.flush()?;
        Ok(())
    }

    pub fn unlink(&mut self, path: &str) -> Result<(), UfsError> {
        let (parent_ino, name) = self.parent_inode(path)?;
        let parent = self.read_inode(parent_ino)?;
        let ino = self.dir_lookup(&parent, &name)?.ok_or(UfsError::NotFound)?;
        let mut inode = self.read_inode(ino)?;
        if inode.is_dir() {
            // Only remove empty directories.
            if inode.size > DIRBLKSIZ as u64 {
                return Err(UfsError::Invalid);
            }
        }
        inode.nlink = inode.nlink.saturating_sub(1);
        if inode.nlink == 0 {
            self.free_inode_blocks(&inode)?;
            self.free_inode(ino)?;
        } else {
            self.write_inode(&inode)?;
        }
        // Remove the directory record: rewrite the matching segment with the
        // inode field zeroed, writing through inode_write so the correct disk
        // sector is updated (the cache is keyed by disk sector, not by
        // directory-relative byte offset).
        let dir = self.read_inode(parent_ino)?;
        let mut offset = 0u64;
        let mut found = false;
        while offset < dir.size && !found {
            let mut segment = self.read_directory_segment(&dir, offset)?;
            let mut pos = 0usize;
            while pos < DIRBLKSIZ {
                let reclen = u16::from_le_bytes([segment[pos + 4], segment[pos + 5]]) as usize;
                if reclen == 0 {
                    break;
                }
                let rec_ino = u32::from_le_bytes([segment[pos], segment[pos + 1], segment[pos + 2], segment[pos + 3]]) as u64;
                if rec_ino == ino {
                    segment[pos..pos + 4].fill(0);
                    self.inode_write(parent_ino, offset, &segment)?;
                    found = true;
                    break;
                }
                pos += reclen;
            }
            offset += DIRBLKSIZ as u64;
        }
        if !found {
            return Err(UfsError::NotFound);
        }
        if inode.is_dir() {
            let mut parent = self.read_inode(parent_ino)?;
            parent.nlink = parent.nlink.saturating_sub(1);
            self.write_inode(&parent)?;
            self.adjust_directories(-1)?;
        }
        self.sync_totals()?;
        self.cache.flush()?;
        Ok(())
    }

    pub fn list_dir(&mut self, path: &str) -> Result<Vec<(String, bool)>, UfsError> {
        let meta = self.lookup_meta(path);
        let meta = match meta {
            Some(m) => m,
            None => return Err(UfsError::NotFound),
        };
        if !meta.is_dir() {
            return Err(UfsError::NotDirectory);
        }
        let inode = self.read_inode(meta.ino)?;
        let mut entries = Vec::new();
        let mut offset = 0u64;
        while offset < inode.size {
            let segment = self.read_directory_segment(&inode, offset)?;
            let mut pos = 0usize;
            while pos < DIRBLKSIZ {
                let reclen = u16::from_le_bytes([segment[pos + 4], segment[pos + 5]]) as usize;
                if reclen == 0 {
                    break;
                }
                let ino = u32::from_le_bytes([segment[pos], segment[pos + 1], segment[pos + 2], segment[pos + 3]]) as u64;
                let dtype = segment[pos + 6];
                let namelen = segment[pos + 7] as usize;
                if ino != 0 && namelen > 0 && namelen <= reclen.saturating_sub(DIR_RECORD_HEADER) {
                    let rec_name = &segment[pos + DIR_RECORD_HEADER..pos + DIR_RECORD_HEADER + namelen];
                    let ok = core::str::from_utf8(rec_name).unwrap_or("");
                    if ok == "." || ok == ".." {
                        // "." and ".." are implicit directory links, not real entries.
                        pos += reclen;
                        if pos >= DIRBLKSIZ {
                            break;
                        }
                        continue;
                    }
                    entries.push((String::from(ok), dtype == DT_DIR));
                }
                pos += reclen;
                if pos >= DIRBLKSIZ {
                    break;
                }
            }
            offset += DIRBLKSIZ as u64;
        }
        Ok(entries)
    }

    pub fn stats(&mut self) -> Result<Stats, UfsError> {
        let cs = self.cs()?;
        let mut files = 0u64;
        let mut directories = 0u64;
        // Count used non-root inodes by scanning the inode region.
        for ino in (ROOT_INO as usize + 1)..INODES_PER_GROUP {
            if self.bit(CG_IUSED, ino)? {
                let inode = self.read_inode(ino as u64)?;
                if inode.is_dir() {
                    directories += 1;
                } else {
                    files += 1;
                }
            }
        }
        Ok(Stats {
            bytes: DISK_BYTES,
            files: files as usize,
            directories: directories as usize,
            free_blocks: cs[1] as u64,
            free_inodes: cs[2] as u64,
        })
    }

    /// Seed the fresh filesystem from a list of initramfs tar entries.
    pub fn seed(&mut self, entries: &[crate::fs::tar::Entry<'_>]) -> Result<Stats, UfsError> {
        let mut files = 0u64;
        let mut directories = 0u64;
        for entry in entries {
            let path = &entry.name;
            let trimmed = path.trim_matches('/');
            if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
                continue;
            }
            if entry.is_dir {
                // Directory entry.
                self.mkdir_p(path, 0o755)?;
                directories += 1;
            } else {
                let data = entry.data;
                // Use the mode from the tar archive (preserves executable bits).
                let mode = entry.mode as u16;
                self.write_file(path, data, mode)?;
                files += 1;
            }
        }
        self.cache.flush()?;
        Ok(Stats {
            bytes: DISK_BYTES,
            files: files as usize,
            directories: directories as usize,
            free_blocks: self.cs()?[1] as u64,
            free_inodes: self.cs()?[2] as u64,
        })
    }
}

#[derive(Clone, Copy)]
struct Inode {
    ino: u64,
    mode: u16,
    nlink: u16,
    uid: u32,
    gid: u32,
    size: u64,
    blocks: u64,
    db: [u64; NDADDR],
    ib: [u64; NIADDR],
}

impl Inode {
    fn empty(ino: u64) -> Self {
        Self {
            ino,
            mode: 0,
            nlink: 0,
            uid: 0,
            gid: 0,
            size: 0,
            blocks: 0,
            db: [0; NDADDR],
            ib: [0; NIADDR],
        }
    }

    fn is_dir(&self) -> bool {
        self.mode & IFMT == IFDIR
    }
}

// -----------------------------------------------------------------------
// Tests (in-RAM block device).
// -----------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Vec<u8> {
        vec![0u8; DISK_BYTES]
    }

    #[test]
    fn formats_and_reads_root() {
        let mut fs = Ufs::from_vec(image());
        fs.format().unwrap();
        let root = fs.lookup_meta("").unwrap();
        assert!(root.is_dir());
        assert_eq!(root.mode & 0o777, 0o755);
        assert!(fs.list_dir("").unwrap().is_empty());
        let lba = SBLOCK_OFFSET / SECTOR_SIZE + 1372 / SECTOR_SIZE;
        let mut sector = [0u8; SECTOR_SIZE];
        fs.cache.device.read_sector(lba as u64, &mut sector);
        let within = 1372 % SECTOR_SIZE;
        let magic = u32::from_le_bytes([
            sector[within],
            sector[within + 1],
            sector[within + 2],
            sector[within + 3],
        ]);
        assert_eq!(magic, FS_UFS2_MAGIC);
    }

    #[test]
    fn creates_writes_reads_and_lists() {
        let mut fs = Ufs::from_vec(image());
        fs.format().unwrap();
        fs.mkdir_p("tmp/work", 0o755).unwrap();
        fs.create("tmp/work/hello.txt", 0o644).unwrap();
        fs.write_at("tmp/work/hello.txt", 0, b"hello ufs").unwrap();
        let mut buf = [0u8; 32];
        let count = fs.read_at("tmp/work/hello.txt", 0, &mut buf).unwrap();
        assert_eq!(&buf[..count], b"hello ufs");
        assert_eq!(fs.lookup_meta("tmp/work/hello.txt").unwrap().size, 9);
        let entries = fs.list_dir("tmp/work").unwrap();
        assert_eq!(entries, vec![(String::from("hello.txt"), false)]);
        assert_eq!(fs.list_dir("tmp").unwrap(), vec![(String::from("work"), true)]);
    }

    #[test]
    fn crosses_direct_and_single_indirect_blocks() {
        let mut fs = Ufs::from_vec(image());
        fs.format().unwrap();
        let data: Vec<u8> = (0..200_000u32).map(|value| (value % 251) as u8).collect();
        fs.write_file("big.bin", &data, 0o644).unwrap();
        let meta = fs.lookup_meta("big.bin").unwrap();
        assert_eq!(meta.size, data.len() as u64);
        assert!(meta.blocks > 0);
        let read = fs.read_file("big.bin").unwrap();
        assert_eq!(read, data);
        fs.truncate("big.bin").unwrap();
        assert_eq!(fs.lookup_meta("big.bin").unwrap().size, 0);
    }

    #[test]
    fn set_mode_changes_only_permission_bits() {
        let mut fs = Ufs::from_vec(image());
        fs.format().unwrap();
        fs.write_file("note.txt", b"data", 0o644).unwrap();
        assert_eq!(fs.lookup_meta("note.txt").unwrap().mode & 0o7777, 0o644);
        fs.set_mode("note.txt", 0o600).unwrap();
        let meta = fs.lookup_meta("note.txt").unwrap();
        assert_eq!(meta.mode & 0o7777, 0o600);
        assert!(meta.is_file());
        // Type bits survive a mode change on a directory too.
        fs.mkdir("sub", 0o755).unwrap();
        fs.set_mode("sub", 0o2755).unwrap();
        let dir = fs.lookup_meta("sub").unwrap();
        assert_eq!(dir.mode & 0o7777, 0o2755);
        assert!(dir.is_dir());
        assert_eq!(fs.set_mode("missing", 0o644), Err(UfsError::NotFound));
    }

    #[test]
    fn directories_grow_past_one_segment() {
        // Regression test: a directory must grow past its initial 512-byte
        // segment once the slack in the tail record runs out (e.g. /kports
        // with dozens of package subdirectories during boot seeding).
        let mut fs = Ufs::from_vec(image());
        fs.format().unwrap();
        fs.mkdir_p("many", 0o755).unwrap();
        for index in 0..48 {
            let name = alloc::format!("many/pkg{index:02}");
            fs.mkdir(&name, 0o755).unwrap();
        }
        let entries = fs.list_dir("many").unwrap();
        assert_eq!(entries.len(), 48);
        assert_eq!(entries[0], (String::from("pkg00"), true));
        assert_eq!(entries[47], (String::from("pkg47"), true));
        assert!(fs.lookup_meta("many/pkg47").unwrap().is_dir());
        // Files in a grown subdirectory round-trip too.
        fs.write_file("many/pkg47/recipe.sh", b"pkgname=x\n", 0o644).unwrap();
        assert_eq!(fs.read_file("many/pkg47/recipe.sh").unwrap(), b"pkgname=x\n");
        assert_eq!(fs.list_dir("many/pkg47").unwrap().len(), 1);
    }

    #[test]
    fn appends_and_unlinks() {
        let mut fs = Ufs::from_vec(image());
        fs.format().unwrap();
        fs.write_file("log", b"one", 0o644).unwrap();
        let size = fs.lookup_meta("log").unwrap().size;
        fs.write_at("log", size, b"two").unwrap();
        assert_eq!(fs.read_file("log").unwrap(), b"onetwo");
        fs.mkdir("empty", 0o755).unwrap();
        fs.unlink("empty").unwrap();
        assert!(fs.lookup_meta("empty").is_none());
        fs.unlink("log").unwrap();
        assert!(fs.lookup_meta("log").is_none());
    }
}
