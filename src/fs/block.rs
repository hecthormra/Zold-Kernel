//! Block-device abstraction used by the on-disk root filesystem.
//!
//! A block device is addressed in 512-byte sectors and exposes synchronous,
//! polled read/write.  Implementations are provided for:
//! * a `RamDisk` owning a `Vec<u8>` (tests and the initramfs fallback), and
//! * the real AHCI/ATA disk drivers (`AhciDisk`, `AtaDisk`).

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::drivers::{ahci, ata};

pub const SECTOR_SIZE: usize = 512;

/// A 512-byte sector buffer.
pub type Sector = [u8; SECTOR_SIZE];

/// A block device: readable and writable in sector units.
pub trait BlockDevice: Send + Sync {
    /// Number of 512-byte sectors on the device.
    fn sectors(&self) -> u64;
    /// Read one sector at `lba` into `buf`.  Returns false on error.
    fn read_sector(&self, lba: u64, buf: &mut Sector) -> bool;
    /// Write one sector at `lba` from `buf`.  Returns false on error.
    fn write_sector(&mut self, lba: u64, buf: &Sector) -> bool;
}

// -----------------------------------------------------------------------
// RamDisk: in-RAM block device owning its buffer.
// -----------------------------------------------------------------------

/// In-RAM block device that owns its backing buffer.  Used by the UFS2 unit
/// tests and as the boot-time fallback root disk.
pub struct RamDisk {
    data: Vec<u8>,
}

impl RamDisk {
    pub fn new(mut data: Vec<u8>) -> Self {
        data.resize(data.len().max(SECTOR_SIZE) / SECTOR_SIZE * SECTOR_SIZE, 0);
        Self { data }
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.data
    }

    pub fn as_slice_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }
}

impl BlockDevice for RamDisk {
    fn sectors(&self) -> u64 {
        (self.data.len() / SECTOR_SIZE) as u64
    }

    fn read_sector(&self, lba: u64, buf: &mut Sector) -> bool {
        let start = (lba as usize) * SECTOR_SIZE;
        let end = start.checked_add(SECTOR_SIZE).unwrap_or(0);
        if end > self.data.len() {
            return false;
        }
        buf.copy_from_slice(&self.data[start..end]);
        true
    }

    fn write_sector(&mut self, lba: u64, buf: &Sector) -> bool {
        let start = (lba as usize) * SECTOR_SIZE;
        let end = start.checked_add(SECTOR_SIZE).unwrap_or(0);
        if end > self.data.len() {
            return false;
        }
        self.data[start..end].copy_from_slice(buf);
        true
    }
}

// -----------------------------------------------------------------------
// AhciDisk: one AHCI port as a block device.
// -----------------------------------------------------------------------

/// An AHCI port exposed as a block device.
pub struct AhciDisk {
    port: usize,
}

impl AhciDisk {
    pub fn new(port: usize) -> Self {
        Self { port }
    }
}

impl BlockDevice for AhciDisk {
    fn sectors(&self) -> u64 {
        ahci::info(self.port).map(|info| info.sectors).unwrap_or(0)
    }

    fn read_sector(&self, lba: u64, buf: &mut Sector) -> bool {
        ahci::read_sectors(self.port, lba * SECTOR_SIZE as u64, buf)
    }

    fn write_sector(&mut self, lba: u64, buf: &Sector) -> bool {
        ahci::write_sectors(self.port, lba * SECTOR_SIZE as u64, buf)
    }
}

// -----------------------------------------------------------------------
// AtaDisk: one legacy IDE drive as a block device.
// -----------------------------------------------------------------------

/// A legacy ATA/IDE drive exposed as a block device.
pub struct AtaDisk {
    drive: ata::AtaDrive,
}

impl AtaDisk {
    pub fn new(drive: ata::AtaDrive) -> Self {
        Self { drive }
    }
}

impl BlockDevice for AtaDisk {
    fn sectors(&self) -> u64 {
        ata::info(self.drive).map(|info| info.sectors).unwrap_or(0)
    }

    fn read_sector(&self, lba: u64, buf: &mut Sector) -> bool {
        ata::read_sectors(self.drive, lba * SECTOR_SIZE as u64, buf)
    }

    fn write_sector(&mut self, lba: u64, buf: &Sector) -> bool {
        ata::write_sectors(self.drive, lba * SECTOR_SIZE as u64, buf)
    }
}

// -----------------------------------------------------------------------
// PartitionDevice: a block device view over a sub-range of another device.
// -----------------------------------------------------------------------

/// Wraps an underlying block device, exposing only a contiguous range of
/// sectors starting at `offset_lba`.  Used to present a GPT partition as a
/// standalone block device to the UFS2 filesystem.
pub struct PartitionDevice {
    device: Box<dyn BlockDevice>,
    offset_lba: u64,
    sectors: u64,
}

impl PartitionDevice {
    pub fn new(device: Box<dyn BlockDevice>, offset_lba: u64, sectors: u64) -> Self {
        Self {
            device,
            offset_lba,
            sectors,
        }
    }
}

impl BlockDevice for PartitionDevice {
    fn sectors(&self) -> u64 {
        self.sectors
    }

    fn read_sector(&self, lba: u64, buf: &mut Sector) -> bool {
        if lba >= self.sectors {
            return false;
        }
        self.device.read_sector(self.offset_lba + lba, buf)
    }

    fn write_sector(&mut self, lba: u64, buf: &Sector) -> bool {
        if lba >= self.sectors {
            return false;
        }
        self.device.write_sector(self.offset_lba + lba, buf)
    }
}
