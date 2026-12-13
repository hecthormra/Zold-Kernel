//! UFS2 filesystem with read/write support over an in-RAM disk.
//!
//! The layout follows the FreeBSD UFS2 on-disk format closely enough to be a
//! genuine UFS2 filesystem: a 1376-byte superblock at byte 65536, one or more
//! cylinder groups with inode/free-block bitmaps, 256-byte UFS2 inodes with
//! direct and indirect block pointers, and 512-byte `DIRBLKSIZ` directory
//! segments.
//!
//! Geometry is fixed for the bootstrap milestone (8 KiB blocks, 1 KiB
//! fragments, one cylinder group of 16 MiB).  The disk itself is a physically
//! contiguous frame run handed to the driver by the frame allocator and
//! accessed through the higher-half direct map, so block reads and writes are
//! ordinary memory accesses.
//!
//! Every mutation reloads the cylinder group and superblock counters from the
//! image, so the filesystem is self-describing rather than relying on cached
//! state that could drift from what is on disk.

use alloc::string::String;
use alloc::vec::Vec;

use crate::fs::tar;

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

pub struct Ufs<'a> {
    image: &'a mut [u8],
}

impl<'a> Ufs<'a> {
    pub fn new(image: &'a mut [u8]) -> Self {
        Self { image }
    }

    // ------------------------------------------------------------------
    // Little-endian field helpers
    // ------------------------------------------------------------------

    fn rd16(&self, offset: usize) -> u16 {
        u16::from_le_bytes([self.image[offset], self.image[offset + 1]])
    }

    fn rd32(&self, offset: usize) -> u32 {
        u32::from_le_bytes([
            self.image[offset],
            self.image[offset + 1],
            self.image[offset + 2],
            self.image[offset + 3],
        ])
    }

    fn rd64(&self, offset: usize) -> u64 {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&self.image[offset..offset + 8]);
        u64::from_le_bytes(bytes)
    }

    fn wr16(&mut self, offset: usize, value: u16) {
        self.image[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn wr32(&mut self, offset: usize, value: u32) {
        self.image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn wr64(&mut self, offset: usize, value: u64) {
        self.image[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    // ------------------------------------------------------------------
    // Formatting
    // ------------------------------------------------------------------

    /// Write a fresh UFS2 filesystem with a root directory.
    pub fn format(&mut self) -> Result<(), UfsError> {
        if self.image.len() < DISK_BYTES {
            return Err(UfsError::NoSpace);
        }
        self.image.fill(0);

        let free_blocks = self.total_data_blocks() as i32;
        self.write_superblock(free_blocks);
        // Duplicate superblock inside cylinder group 0, as newfs does.
        let primary = self.image[SBLOCK_OFFSET..SBLOCK_OFFSET + 1376].to_vec();
        let duplicate = SBLOCK_FRAG * FRAG_SIZE;
        self.image[duplicate..duplicate + primary.len()].copy_from_slice(&primary);

        self.init_cylinder_group(free_blocks);

        // Reserve inodes 0 and 1, plus the root inode.
        for ino in 0..=ROOT_INO {
            self.set_inode_used(ino as usize, true);
        }
        self.set_cs(1, free_blocks, (INODES_PER_GROUP as i32) - 3, 7);
        self.sync_totals();

        let block = self.allocate_block().ok_or(UfsError::NoSpace)?;
        self.write_directory_record(block, 0, DIRBLKSIZ as u16, ROOT_INO, DT_DIR, ".");
        self.write_directory_record(block, 12, (DIRBLKSIZ - 12) as u16, ROOT_INO, DT_DIR, "..");

        let mut root = Inode::empty(ROOT_INO);
        root.mode = IFDIR | 0o755;
        root.nlink = 2;
        root.size = DIRBLKSIZ as u64;
        root.db[0] = block;
        root.blocks = FRAGS_PER_BLOCK as u64 * (BLOCK_SIZE as u64 / 512);
        self.write_inode(&root);
        self.sync_totals();
        Ok(())
    }

    fn total_data_blocks(&self) -> usize {
        (FS_FRAGS - DATA_FRAG) / FRAGS_PER_BLOCK
    }

    fn write_superblock(&mut self, free_blocks: i32) {
        let base = SBLOCK_OFFSET;
        let image = &mut *self.image;
        let put32 = |image: &mut [u8], offset: usize, value: u32| {
            image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        };
        let put64 = |image: &mut [u8], offset: usize, value: u64| {
            image[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        };

        put32(image, base + 8, SBLOCK_FRAG as u32); // fs_sblkno
        put32(image, base + 12, CBLOCK_FRAG as u32); // fs_cblkno
        put32(image, base + 16, INODE_FRAG as u32); // fs_iblkno
        put32(image, base + 20, (SUMMARY_FRAG + 8) as u32); // fs_dblkno
        put32(image, base + 24, 0); // fs_old_cgoffset
        put32(image, base + 28, 0xFFFF_FFFF); // fs_old_cgmask
        put32(image, base + 36, FS_FRAGS as u32); // fs_old_size
        put32(image, base + 40, (FS_FRAGS - SBLOCK_FRAG) as u32); // fs_old_dsize
        put32(image, base + 44, GROUPS as u32); // fs_ncg
        put32(image, base + 48, BLOCK_SIZE as u32); // fs_bsize
        put32(image, base + 52, FRAG_SIZE as u32); // fs_fsize
        put32(image, base + 56, FRAGS_PER_BLOCK as u32); // fs_frag
        put32(image, base + 60, 8); // fs_minfree
        put32(image, base + 64, 0); // fs_old_rotdelay
        put32(image, base + 68, 60); // fs_old_rps
        put32(image, base + 72, !(BLOCK_SIZE as u32 - 1)); // fs_bmask
        put32(image, base + 76, !(FRAG_SIZE as u32 - 1)); // fs_fmask
        put32(image, base + 80, BLOCK_SIZE.trailing_zeros()); // fs_bshift
        put32(image, base + 84, FRAG_SIZE.trailing_zeros()); // fs_fshift
        put32(image, base + 88, 1); // fs_maxcontig
        put32(image, base + 92, 0); // fs_maxbpg
        put32(image, base + 96, FRAGS_PER_BLOCK.trailing_zeros()); // fs_fragshift
        put32(image, base + 100, 1); // fs_fsbtodb (1024 / 512)
        put32(image, base + 104, 2048); // fs_sbsize (fragroundup of 1376)
        put32(image, base + 116, NINDIR as u32); // fs_nindir
        put32(image, base + 120, INODES_PER_BLOCK as u32); // fs_inopb
        put32(image, base + 124, (FRAG_SIZE / 512) as u32); // fs_old_nspf
        put32(image, base + 128, 0); // fs_optim = FS_OPTTIME
        put32(image, base + 136, 1); // fs_old_interleave
        put32(image, base + 144, 0x5A4F_4C44); // fs_id[0]
        put32(image, base + 148, 0x5546_5332); // fs_id[1] "UFS2"
        put32(image, base + 152, (SUMMARY_FRAG + 1) as u32); // fs_old_csaddr
        put32(image, base + 156, FRAG_SIZE as u32); // fs_cssize (one fragment)
        put32(image, base + 160, CG_BYTES as u32); // fs_cgsize
        put32(image, base + 184, INODES_PER_GROUP as u32); // fs_ipg
        put32(image, base + 188, FRAGS_PER_GROUP as u32); // fs_fpg

        // fs_old_cstotal (4 x i32 at 192)
        put32(image, base + 192, 1);
        put32(image, base + 196, free_blocks as u32);
        put32(image, base + 200, (INODES_PER_GROUP as i32 - 3) as u32);
        put32(image, base + 204, 7);

        image[base + 209] = 1; // fs_clean
        image[base + 212] = b'/'; // fs_fsmnt = "/"
        put64(image, base + 712, 0); // fs_swuid
        put32(image, base + 860, BLOCK_SIZE as u32); // fs_maxbsize
        put64(image, base + 880, 0); // fs_metaspace
        put64(image, base + 992, SBLOCK_OFFSET as u64); // fs_sblockactualloc
        put64(image, base + 1000, SBLOCK_OFFSET as u64); // fs_sblockloc

        // fs_cstotal (csum_total at 1008)
        put64(image, base + 1008, 1);
        put64(image, base + 1016, free_blocks as u64);
        put64(image, base + 1024, (INODES_PER_GROUP as u64) - 3);
        put64(image, base + 1032, 7);
        put64(image, base + 1040, 0);
        put64(image, base + 1080, FS_FRAGS as u64); // fs_size
        put64(
            image,
            base + 1088,
            (FS_FRAGS - SBLOCK_FRAG - (SUMMARY_FRAG + 1 - SBLOCK_FRAG)) as u64,
        ); // fs_dsize
        put64(image, base + 1096, (SUMMARY_FRAG + 1) as u64); // fs_csaddr

        put32(image, base + 1316, 0); // fs_contigsumsize (no cluster maps)
        put32(image, base + 1320, ((NDADDR + NIADDR) * 8) as u32); // fs_maxsymlinklen
        put32(image, base + 1324, 2); // fs_old_inodefmt = FS_44INODEFMT

        let mut max_file = BLOCK_SIZE as u64 * NDADDR as u64 - 1;
        let mut sizepb = BLOCK_SIZE as u64;
        for _ in 0..NIADDR {
            sizepb = sizepb.saturating_mul(NINDIR as u64);
            max_file = max_file.saturating_add(sizepb);
        }
        put64(image, base + 1328, max_file); // fs_maxfilesize
        put64(image, base + 1336, !(BLOCK_SIZE as u64 - 1)); // fs_qbmask
        put64(image, base + 1344, !(FRAG_SIZE as u64 - 1)); // fs_qfmask
        put32(image, base + 1356, 1); // fs_old_postblformat
        put32(image, base + 1360, 1); // fs_old_nrpos
        put32(image, base + 1372, FS_UFS2_MAGIC);
    }

    fn init_cylinder_group(&mut self, free_blocks: i32) {
        let base = CBLOCK_FRAG * FRAG_SIZE;
        self.image[base..base + CG_BYTES].fill(0);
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
                self.set_bit(CG_FREE, frag + index, true);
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
    }

    // ------------------------------------------------------------------
    // Bitmaps and counters
    // ------------------------------------------------------------------

    fn bit(&self, bitmap: usize, index: usize) -> bool {
        self.image[CBLOCK_FRAG * FRAG_SIZE + bitmap + index / 8] & (1 << (index % 8)) != 0
    }

    fn set_bit(&mut self, bitmap: usize, index: usize, value: bool) {
        let offset = CBLOCK_FRAG * FRAG_SIZE + bitmap + index / 8;
        let mask = 1u8 << (index % 8);
        if value {
            self.image[offset] |= mask;
        } else {
            self.image[offset] &= !mask;
        }
    }

    fn set_inode_used(&mut self, ino: usize, used: bool) {
        self.set_bit(CG_IUSED, ino, used);
    }

    fn inode_used(&self, ino: usize) -> bool {
        self.bit(CG_IUSED, ino)
    }

    fn set_cs(&mut self, ndir: i32, nbfree: i32, nifree: i32, nffree: i32) {
        let base = CBLOCK_FRAG * FRAG_SIZE + CG_CS_OFF;
        self.wr32(base, ndir as u32);
        self.wr32(base + 4, nbfree as u32);
        self.wr32(base + 8, nifree as u32);
        self.wr32(base + 12, nffree as u32);
    }

    fn cs(&self) -> [i32; 4] {
        let base = CBLOCK_FRAG * FRAG_SIZE + CG_CS_OFF;
        [
            self.rd32(base) as i32,
            self.rd32(base + 4) as i32,
            self.rd32(base + 8) as i32,
            self.rd32(base + 12) as i32,
        ]
    }

    fn sync_totals(&mut self) {
        let cs = self.cs();
        // fs_old_cstotal
        for (index, value) in cs.iter().enumerate() {
            self.wr32(SBLOCK_OFFSET + 192 + index * 4, *value as u32);
        }
        // fs_cstotal
        for (index, value) in cs.iter().enumerate() {
            self.wr64(SBLOCK_OFFSET + 1008 + index * 8, *value as u64);
        }
    }

    fn adjust_free_blocks(&mut self, delta: i32) {
        let cs = self.cs();
        self.set_cs(cs[0], cs[1] + delta, cs[2], cs[3]);
    }

    fn adjust_free_inodes(&mut self, delta: i32) {
        let cs = self.cs();
        self.set_cs(cs[0], cs[1], cs[2] + delta, cs[3]);
    }

    fn adjust_directories(&mut self, delta: i32) {
        let cs = self.cs();
        self.set_cs(cs[0] + delta, cs[1], cs[2], cs[3]);
    }

    // ------------------------------------------------------------------
    // Block and inode allocation
    // ------------------------------------------------------------------

    fn allocate_block(&mut self) -> Option<u64> {
        let first_block = DATA_FRAG / FRAGS_PER_BLOCK;
        let last_block = FS_FRAGS / FRAGS_PER_BLOCK;
        for block in first_block..last_block {
            let frag = block * FRAGS_PER_BLOCK;
            let mut free = true;
            for index in 0..FRAGS_PER_BLOCK {
                if !self.bit(CG_FREE, frag + index) {
                    free = false;
                    break;
                }
            }
            if !free {
                continue;
            }
            for index in 0..FRAGS_PER_BLOCK {
                self.set_bit(CG_FREE, frag + index, false);
            }
            self.adjust_free_blocks(-1);
            self.sync_totals();
            let offset = frag * FRAG_SIZE;
            self.image[offset..offset + BLOCK_SIZE].fill(0);
            return Some(frag as u64);
        }
        None
    }

    fn free_block(&mut self, frag: u64) {
        let frag = frag as usize;
        if frag < DATA_FRAG || frag >= FS_FRAGS {
            return;
        }
        for index in 0..FRAGS_PER_BLOCK {
            self.set_bit(CG_FREE, frag + index, true);
        }
        self.adjust_free_blocks(1);
    }

    fn allocate_inode(&mut self) -> Option<u64> {
        for ino in (ROOT_INO as usize + 1)..INODES_PER_GROUP {
            if !self.inode_used(ino) {
                self.set_inode_used(ino, true);
                self.adjust_free_inodes(-1);
                self.sync_totals();
                let offset = self.inode_offset(ino as u64);
                self.image[offset..offset + INODE_SIZE].fill(0);
                return Some(ino as u64);
            }
        }
        None
    }

    fn free_inode(&mut self, ino: u64) {
        if ino <= ROOT_INO {
            return;
        }
        let index = ino as usize;
        if index < INODES_PER_GROUP && self.inode_used(index) {
            self.set_inode_used(index, false);
            self.adjust_free_inodes(1);
            self.sync_totals();
        }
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

    fn read_inode(&self, ino: u64) -> Result<Inode, UfsError> {
        if ino == 0 || ino > (GROUPS * INODES_PER_GROUP) as u64 {
            return Err(UfsError::NotFound);
        }
        if !self.inode_used(ino as usize) {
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

    fn write_inode(&mut self, inode: &Inode) {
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
    }

    fn block_pointer(&self, inode: &Inode, block: u64) -> Option<u64> {
        let index = block as usize;
        if index < NDADDR {
            return (inode.db[index] != 0).then_some(inode.db[index]);
        }
        let index = index - NDADDR;
        if index < NINDIR {
            if inode.ib[0] == 0 {
                return None;
            }
            let entry = self.rd64(inode.ib[0] as usize * FRAG_SIZE + index * 8);
            return (entry != 0).then_some(entry);
        }
        let index = index - NINDIR;
        if index < NINDIR * NINDIR {
            if inode.ib[1] == 0 {
                return None;
            }
            let l1 = self.rd64(inode.ib[1] as usize * FRAG_SIZE + (index / NINDIR) * 8);
            if l1 == 0 {
                return None;
            }
            let entry = self.rd64(l1 as usize * FRAG_SIZE + (index % NINDIR) * 8);
            return (entry != 0).then_some(entry);
        }
        None
    }

    /// Ensure a data block exists for `block` and return its fragment address.
    fn ensure_block(&mut self, inode: &mut Inode, block: u64) -> Result<u64, UfsError> {
        let index = block as usize;
        if index < NDADDR {
            if inode.db[index] == 0 {
                inode.db[index] = self.allocate_block().ok_or(UfsError::NoSpace)?;
            }
            return Ok(inode.db[index]);
        }
        let index = index - NDADDR;
        if index < NINDIR {
            if inode.ib[0] == 0 {
                inode.ib[0] = self.allocate_block().ok_or(UfsError::NoSpace)?;
            }
            let entry_offset = inode.ib[0] as usize * FRAG_SIZE + index * 8;
            let mut entry = self.rd64(entry_offset);
            if entry == 0 {
                entry = self.allocate_block().ok_or(UfsError::NoSpace)?;
                self.wr64(entry_offset, entry);
            }
            return Ok(entry);
        }
        let index = index - NINDIR;
        if index < NINDIR * NINDIR {
            if inode.ib[1] == 0 {
                inode.ib[1] = self.allocate_block().ok_or(UfsError::NoSpace)?;
            }
            let l1_offset = inode.ib[1] as usize * FRAG_SIZE + (index / NINDIR) * 8;
            let mut l1 = self.rd64(l1_offset);
            if l1 == 0 {
                l1 = self.allocate_block().ok_or(UfsError::NoSpace)?;
                self.wr64(l1_offset, l1);
            }
            let entry_offset = l1 as usize * FRAG_SIZE + (index % NINDIR) * 8;
            let mut entry = self.rd64(entry_offset);
            if entry == 0 {
                entry = self.allocate_block().ok_or(UfsError::NoSpace)?;
                self.wr64(entry_offset, entry);
            }
            return Ok(entry);
        }
        Err(UfsError::NoSpace)
    }

    fn inode_read(&self, inode: &Inode, offset: u64, buffer: &mut [u8]) -> Result<usize, UfsError> {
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
            match self.block_pointer(inode, block) {
                Some(frag) => {
                    let start = frag as usize * FRAG_SIZE + within;
                    buffer[done..done + amount]
                        .copy_from_slice(&self.image[start..start + amount]);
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
            self.image[start..start + amount].copy_from_slice(&data[done..done + amount]);
            done += amount;
        }
        if offset + data.len() as u64 > inode.size {
            inode.size = offset + data.len() as u64;
        }
        inode.blocks = self.recount_blocks(&inode) * (BLOCK_SIZE as u64 / 512);
        self.write_inode(&inode);
        Ok(data.len())
    }

    fn recount_blocks(&self, inode: &Inode) -> u64 {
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
        blocks
    }

    fn free_inode_blocks(&mut self, inode: &Inode) {
        for pointer in inode.db {
            if pointer != 0 {
                self.free_block(pointer);
            }
        }
        if inode.ib[0] != 0 {
            for index in 0..NINDIR {
                let pointer = self.rd64(inode.ib[0] as usize * FRAG_SIZE + index * 8);
                if pointer != 0 {
                    self.free_block(pointer);
                }
            }
            self.free_block(inode.ib[0]);
        }
        if inode.ib[1] != 0 {
            for index in 0..NINDIR {
                let l1 = self.rd64(inode.ib[1] as usize * FRAG_SIZE + index * 8);
                if l1 != 0 {
                    for second in 0..NINDIR {
                        let pointer = self.rd64(l1 as usize * FRAG_SIZE + second * 8);
                        if pointer != 0 {
                            self.free_block(pointer);
                        }
                    }
                    self.free_block(l1);
                }
            }
            self.free_block(inode.ib[1]);
        }
        if inode.ib[2] != 0 {
            self.free_block(inode.ib[2]);
        }
    }

    // ------------------------------------------------------------------
    // Directories
    // ------------------------------------------------------------------

    fn dirent_size(name: &str) -> usize {
        (DIR_RECORD_HEADER + name.len() + 1 + 3) & !3
    }

    fn write_directory_record(
        &mut self,
        frag: u64,
        position: usize,
        reclen: u16,
        ino: u64,
        dtype: u8,
        name: &str,
    ) {
        let base = frag as usize * FRAG_SIZE + position;
        self.wr32(base, ino as u32);
        self.wr16(base + 4, reclen);
        self.image[base + 6] = dtype;
        self.image[base + 7] = name.len() as u8;
        let name_end = base + DIR_RECORD_HEADER + name.len();
        self.image[base + DIR_RECORD_HEADER..name_end].copy_from_slice(name.as_bytes());
        self.image[name_end..base + reclen as usize].fill(0);
    }

    fn read_directory_segment(&self, inode: &Inode, offset: u64) -> [u8; DIRBLKSIZ] {
        let mut segment = [0u8; DIRBLKSIZ];
        let _ = self.inode_read(inode, offset, &mut segment);
        segment
    }

    fn dir_lookup(&self, dir: &Inode, name: &str) -> Option<u64> {
        if !dir.is_dir() {
            return None;
        }
        let mut offset = 0u64;
        while offset < dir.size {
            let segment = self.read_directory_segment(dir, offset);
            let mut position = 0usize;
            while position + DIR_RECORD_HEADER <= DIRBLKSIZ {
                let reclen = u16::from_le_bytes([segment[position + 4], segment[position + 5]]) as usize;
                if reclen < DIR_RECORD_HEADER || position + reclen > DIRBLKSIZ {
                    break;
                }
                let ino = u32::from_le_bytes([
                    segment[position],
                    segment[position + 1],
                    segment[position + 2],
                    segment[position + 3],
                ]);
                let namlen = segment[position + 7] as usize;
                if ino != 0
                    && namlen == name.len()
                    && &segment[position + DIR_RECORD_HEADER..position + DIR_RECORD_HEADER + namlen]
                        == name.as_bytes()
                {
                    return Some(ino as u64);
                }
                position += reclen;
            }
            offset += DIRBLKSIZ as u64;
        }
        None
    }

    fn dir_add(&mut self, dir_ino: u64, name: &str, child: u64, dtype: u8) -> Result<(), UfsError> {
        if name.is_empty() || name.len() > MAX_NAME || name.contains('/') {
            return Err(UfsError::NameTooLong);
        }
        let needed = Self::dirent_size(name);
        let dir = self.read_inode(dir_ino)?;
        if !dir.is_dir() {
            return Err(UfsError::NotDirectory);
        }
        let mut offset = 0u64;
        while offset < dir.size {
            let mut segment = self.read_directory_segment(&dir, offset);
            let mut position = 0usize;
            while position + DIR_RECORD_HEADER <= DIRBLKSIZ {
                let reclen =
                    u16::from_le_bytes([segment[position + 4], segment[position + 5]]) as usize;
                if reclen < DIR_RECORD_HEADER || position + reclen > DIRBLKSIZ {
                    break;
                }
                let ino = u32::from_le_bytes([
                    segment[position],
                    segment[position + 1],
                    segment[position + 2],
                    segment[position + 3],
                ]);
                let namlen = segment[position + 7] as usize;
                let used = (DIR_RECORD_HEADER + namlen + 1 + 3) & !3;
                if ino == 0 && reclen >= needed {
                    self.write_dirent_in_segment(
                        &mut segment,
                        position,
                        reclen as u16,
                        child,
                        dtype,
                        name,
                    );
                    self.inode_write(dir_ino, offset, &segment)?;
                    return Ok(());
                }
                if ino != 0 && reclen >= used + needed {
                    self.write_dirent_in_segment(
                        &mut segment,
                        position + used,
                        (reclen - used) as u16,
                        child,
                        dtype,
                        name,
                    );
                    segment[position + 4..position + 6]
                        .copy_from_slice(&(used as u16).to_le_bytes());
                    self.inode_write(dir_ino, offset, &segment)?;
                    return Ok(());
                }
                position += reclen;
            }
            offset += DIRBLKSIZ as u64;
        }
        // No slack left in any existing segment: grow the directory by one
        // DIRBLKSIZ segment.  `inode_write` refuses directory writes beyond
        // the current size, so extend the size first.
        let mut grown = dir;
        grown.size += DIRBLKSIZ as u64;
        self.write_inode(&grown);
        let mut segment = [0u8; DIRBLKSIZ];
        self.write_dirent_in_segment(&mut segment, 0, DIRBLKSIZ as u16, child, dtype, name);
        self.inode_write(dir_ino, grown.size - DIRBLKSIZ as u64, &segment)?;
        Ok(())
    }

    fn write_dirent_in_segment(
        &self,
        segment: &mut [u8; DIRBLKSIZ],
        position: usize,
        reclen: u16,
        ino: u64,
        dtype: u8,
        name: &str,
    ) {
        let base = position;
        segment[base..base + 4].copy_from_slice(&(ino as u32).to_le_bytes());
        segment[base + 4..base + 6].copy_from_slice(&reclen.to_le_bytes());
        segment[base + 6] = dtype;
        segment[base + 7] = name.len() as u8;
        let name_end = base + DIR_RECORD_HEADER + name.len();
        segment[base + DIR_RECORD_HEADER..name_end].copy_from_slice(name.as_bytes());
        segment[name_end..base + reclen as usize].fill(0);
    }

    fn dir_remove(&mut self, dir_ino: u64, name: &str) -> Result<u64, UfsError> {
        let dir = self.read_inode(dir_ino)?;
        let mut offset = 0u64;
        while offset < dir.size {
            let mut segment = self.read_directory_segment(&dir, offset);
            let mut position = 0usize;
            while position + DIR_RECORD_HEADER <= DIRBLKSIZ {
                let reclen =
                    u16::from_le_bytes([segment[position + 4], segment[position + 5]]) as usize;
                if reclen < DIR_RECORD_HEADER || position + reclen > DIRBLKSIZ {
                    break;
                }
                let ino = u32::from_le_bytes([
                    segment[position],
                    segment[position + 1],
                    segment[position + 2],
                    segment[position + 3],
                ]);
                let namlen = segment[position + 7] as usize;
                if ino != 0
                    && namlen == name.len()
                    && &segment[position + DIR_RECORD_HEADER..position + DIR_RECORD_HEADER + namlen]
                        == name.as_bytes()
                {
                    segment[position..position + 4].fill(0);
                    self.inode_write(dir_ino, offset, &segment)?;
                    return Ok(ino as u64);
                }
                position += reclen;
            }
            offset += DIRBLKSIZ as u64;
        }
        Err(UfsError::NotFound)
    }

    // ------------------------------------------------------------------
    // Path operations
    // ------------------------------------------------------------------

    fn lookup(&self, path: &str) -> Result<Inode, UfsError> {
        let mut current = self.read_inode(ROOT_INO)?;
        for component in path.split('/') {
            if component.is_empty() || component == "." {
                continue;
            }
            if !current.is_dir() {
                return Err(UfsError::NotDirectory);
            }
            let child = if component == ".." {
                self.dir_lookup(&current, "..").unwrap_or(ROOT_INO)
            } else {
                self.dir_lookup(&current, component)
                    .ok_or(UfsError::NotFound)?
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

    fn parent_inode(&self, path: &str) -> Result<(u64, String), UfsError> {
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

    pub fn lookup_meta(&self, path: &str) -> Option<Meta> {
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

    pub fn read_at(&self, path: &str, offset: u64, buffer: &mut [u8]) -> Result<usize, UfsError> {
        let inode = self.lookup(path)?;
        if inode.is_dir() {
            return Err(UfsError::IsDirectory);
        }
        self.inode_read(&inode, offset, buffer)
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>, UfsError> {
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
        let ino = self.allocate_inode().ok_or(UfsError::NoSpace)?;
        let mut inode = Inode::empty(ino);
        inode.mode = IFREG | (mode & 0o7777);
        inode.nlink = 1;
        inode.uid = uid;
        inode.gid = gid;
        self.write_inode(&inode);
        self.dir_add(parent, &name, ino, DT_REG)?;
        self.sync_totals();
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
        let ino = self.allocate_inode().ok_or(UfsError::NoSpace)?;
        let block = self.allocate_block().ok_or(UfsError::NoSpace)?;
        self.write_directory_record(block, 0, DIRBLKSIZ as u16, ino, DT_DIR, ".");
        self.write_directory_record(block, 12, (DIRBLKSIZ - 12) as u16, parent_ino, DT_DIR, "..");
        let mut inode = Inode::empty(ino);
        inode.mode = IFDIR | (mode & 0o7777);
        inode.nlink = 2;
        inode.uid = uid;
        inode.gid = gid;
        inode.size = DIRBLKSIZ as u64;
        inode.db[0] = block;
        inode.blocks = FRAGS_PER_BLOCK as u64 * (BLOCK_SIZE as u64 / 512);
        self.write_inode(&inode);
        self.dir_add(parent_ino, &name, ino, DT_DIR)?;
        let mut parent = self.read_inode(parent_ino)?;
        parent.nlink = parent.nlink.saturating_add(1);
        self.write_inode(&parent);
        self.adjust_directories(1);
        self.sync_totals();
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
        self.inode_write(inode.ino, offset, data)
    }

    pub fn write_file(&mut self, path: &str, data: &[u8], mode: u16) -> Result<(), UfsError> {
        match self.lookup(path) {
            Ok(inode) => {
                self.truncate(path)?;
                self.inode_write(inode.ino, 0, data)?;
            }
            Err(UfsError::NotFound) => {
                self.create(path, mode)?;
                let inode = self.lookup(path)?;
                self.inode_write(inode.ino, 0, data)?;
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// Replace only the permission bits (including setuid/setgid/sticky) of
    /// `path`, preserving the file type — the operation behind `chmod`.
    pub fn set_mode(&mut self, path: &str, mode: u16) -> Result<(), UfsError> {
        let mut inode = self.lookup(path)?;
        inode.mode = (inode.mode & !0o7777) | (mode & 0o7777);
        self.write_inode(&inode);
        Ok(())
    }

    /// Replace the owner of `path`; `None` leaves that field unchanged.
    pub fn set_owner(
        &mut self,
        path: &str,
        uid: Option<u32>,
        gid: Option<u32>,
    ) -> Result<(), UfsError> {
        let mut inode = self.lookup(path)?;
        if let Some(uid) = uid {
            inode.uid = uid;
        }
        if let Some(gid) = gid {
            inode.gid = gid;
        }
        self.write_inode(&inode);
        Ok(())
    }

    pub fn truncate(&mut self, path: &str) -> Result<(), UfsError> {
        let mut inode = self.lookup(path)?;
        if inode.is_dir() {
            return Err(UfsError::IsDirectory);
        }
        self.free_inode_blocks(&inode);
        inode.db = [0; NDADDR];
        inode.ib = [0; NIADDR];
        inode.size = 0;
        inode.blocks = 0;
        self.write_inode(&inode);
        self.sync_totals();
        Ok(())
    }

    pub fn unlink(&mut self, path: &str) -> Result<(), UfsError> {
        let (parent, name) = self.parent_inode(path)?;
        let ino = self.dir_remove(parent, &name)?;
        let inode = self.read_inode(ino)?;
        if inode.is_dir() {
            // Only empty directories (just "." and "..") may be removed.
            let mut offset = 0u64;
            while offset < inode.size {
                let segment = self.read_directory_segment(&inode, offset);
                let mut position = 0usize;
                while position + DIR_RECORD_HEADER <= DIRBLKSIZ {
                    let reclen = u16::from_le_bytes([
                        segment[position + 4],
                        segment[position + 5],
                    ]) as usize;
                    if reclen < DIR_RECORD_HEADER || position + reclen > DIRBLKSIZ {
                        break;
                    }
                    let entry = u32::from_le_bytes([
                        segment[position],
                        segment[position + 1],
                        segment[position + 2],
                        segment[position + 3],
                    ]);
                    let namlen = segment[position + 7] as usize;
                    if entry != 0 {
                        let name = &segment[position + DIR_RECORD_HEADER
                            ..position + DIR_RECORD_HEADER + namlen];
                        if name != b"." && name != b".." {
                            return Err(UfsError::Invalid);
                        }
                    }
                    position += reclen;
                }
                offset += DIRBLKSIZ as u64;
            }
            self.adjust_directories(-1);
        }
        self.free_inode_blocks(&inode);
        self.free_inode(ino);
        self.sync_totals();
        Ok(())
    }

    pub fn list_dir(&self, path: &str) -> Result<Vec<(String, bool)>, UfsError> {
        let dir = self.lookup(path)?;
        if !dir.is_dir() {
            return Err(UfsError::NotDirectory);
        }
        let mut result: Vec<(String, bool)> = Vec::new();
        let mut offset = 0u64;
        while offset < dir.size {
            let segment = self.read_directory_segment(&dir, offset);
            let mut position = 0usize;
            while position + DIR_RECORD_HEADER <= DIRBLKSIZ {
                let reclen =
                    u16::from_le_bytes([segment[position + 4], segment[position + 5]]) as usize;
                if reclen < DIR_RECORD_HEADER || position + reclen > DIRBLKSIZ {
                    break;
                }
                let ino = u32::from_le_bytes([
                    segment[position],
                    segment[position + 1],
                    segment[position + 2],
                    segment[position + 3],
                ]);
                let dtype = segment[position + 6];
                let namlen = segment[position + 7] as usize;
                if ino != 0 && namlen <= MAX_NAME {
                    let name = &segment[position + DIR_RECORD_HEADER
                        ..position + DIR_RECORD_HEADER + namlen];
                    if let Ok(name) = core::str::from_utf8(name) {
                        if name != "." && name != ".." && !name.is_empty() {
                            result.push((String::from(name), dtype == DT_DIR));
                        }
                    }
                }
                position += reclen;
            }
            offset += DIRBLKSIZ as u64;
        }
        result.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(result)
    }

    /// Populate the filesystem from parsed initramfs entries.
    pub fn seed(&mut self, entries: &[tar::Entry<'_>]) -> Result<Stats, UfsError> {
        let mut files = 0usize;
        let mut directories = 0usize;
        for entry in entries {
            let path = entry.name.trim_matches('/');
            if path.is_empty() {
                continue;
            }
            if entry.is_dir {
                self.mkdir_p(path, (entry.mode & 0o7777) as u16)?;
                directories += 1;
            } else {
                if let Some((parent, _)) = path.rsplit_once('/') {
                    self.mkdir_p(parent, 0o755)?;
                }
                match self.lookup(path) {
                    Ok(inode) if inode.is_dir() => return Err(UfsError::IsDirectory),
                    Ok(inode) => {
                        self.truncate(path)?;
                        self.inode_write(inode.ino, 0, entry.data)?;
                    }
                    Err(UfsError::NotFound) => {
                        self.write_file(path, entry.data, (entry.mode & 0o7777) as u16)?;
                    }
                    Err(error) => return Err(error),
                }
                files += 1;
            }
        }
        let cs = self.cs();
        Ok(Stats {
            bytes: DISK_BYTES,
            files,
            directories,
            free_blocks: cs[1].max(0) as u64,
            free_inodes: cs[2].max(0) as u64,
        })
    }

    pub fn stats(&self) -> Stats {
        let cs = self.cs();
        let mut files = 0usize;
        let mut directories = 0usize;
        for ino in 0..INODES_PER_GROUP {
            if !self.inode_used(ino) {
                continue;
            }
            let Ok(inode) = self.read_inode(ino as u64) else {
                continue;
            };
            if inode.mode & IFMT == IFDIR {
                directories += 1;
            } else if inode.mode & IFMT == IFREG {
                files += 1;
            }
        }
        Stats {
            bytes: DISK_BYTES,
            files,
            directories,
            free_blocks: cs[1].max(0) as u64,
            free_inodes: cs[2].max(0) as u64,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Vec<u8> {
        vec![0u8; DISK_BYTES]
    }

    #[test]
    fn formats_and_reads_root() {
        let mut disk = image();
        let mut fs = Ufs::new(&mut disk);
        fs.format().unwrap();
        let root = fs.lookup_meta("").unwrap();
        assert!(root.is_dir());
        assert_eq!(root.mode & 0o777, 0o755);
        assert!(fs.list_dir("").unwrap().is_empty());
        let magic = u32::from_le_bytes([
            disk[SBLOCK_OFFSET + 1372],
            disk[SBLOCK_OFFSET + 1373],
            disk[SBLOCK_OFFSET + 1374],
            disk[SBLOCK_OFFSET + 1375],
        ]);
        assert_eq!(magic, FS_UFS2_MAGIC);
    }

    #[test]
    fn creates_writes_reads_and_lists() {
        let mut disk = image();
        let mut fs = Ufs::new(&mut disk);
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
        let mut disk = image();
        let mut fs = Ufs::new(&mut disk);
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
        let mut disk = image();
        let mut fs = Ufs::new(&mut disk);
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
        let mut disk = image();
        let mut fs = Ufs::new(&mut disk);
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
        let mut disk = image();
        let mut fs = Ufs::new(&mut disk);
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
