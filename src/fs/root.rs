//! Writable root filesystem facade.
//!
//! At boot the kernel formats a UFS2 filesystem and seeds it from the
//! initramfs archive.  From that point on `/` is writable: native programs
//! can create files, redirect output and make directories through the
//! Linux-compatible syscall layer.
//!
//! Until [`mount`] succeeds the facade falls back to the read-only initramfs,
//! which keeps the very early boot and host tests working.  Once mounted the
//! UFS2 image is authoritative; deleted files do not reappear from the
//! archive.
//!
//! The UFS2 image currently lives in RAM (`RamDisk`, backed by a heap
//! buffer).  The next milestone moves it to a real AHCI/ATA partition.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::drivers::ata::AtaDrive;
use crate::drivers::{ahci, ata};
use crate::fs::block::{AhciDisk, AtaDisk, BlockDevice, PartitionDevice};
use crate::fs::gpt::Gpt;
use crate::fs::initramfs;
use crate::fs::ufs2::{self, Meta, Stats, Ufs, UfsError, DISK_BYTES};
use crate::sync::SpinLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountError {
    AlreadyMounted,
    NoSpace,
    Format(UfsError),
    Seed(UfsError),
}

#[derive(Clone, Copy, Debug)]
pub struct MountInfo {
    pub stats: Stats,
}

static MOUNT: SpinLock<Option<Ufs>> = SpinLock::new(None);

/// Format a UFS2 image on a RAM-backed block device and seed it from the
/// initramfs fallback.
fn mount_ram() -> Result<MountInfo, MountError> {
    // The seed comes from the parsed initramfs (loaded from the
    // Multiboot2 module by the boot sequence).  Do not attempt a fallback
    // here: without a module that would mean "no seed", and an embedded
    // fallback would re-introduce the old boot coupling.
    if !initramfs::is_ready() {
        return Err(MountError::Format(UfsError::Invalid));
    }

    let mut buf = Vec::new();
    buf.resize(DISK_BYTES, 0);
    let mut fs = Ufs::from_vec(buf);
    fs.format().map_err(MountError::Format)?;

    let entries = initramfs::archive_entries();
    let stats = fs.seed(&entries).map_err(MountError::Seed)?;

    *MOUNT.lock() = Some(fs);
    Ok(MountInfo { stats })
}

/// Mount a UFS2 filesystem from `device`, seeded from the initramfs.  Returns
/// `Ok(None)` when the device does not hold a UFS2 root partition.
fn mount_on_device(mut device: Box<dyn BlockDevice>) -> Result<Option<MountInfo>, MountError> {
    let gpt = match Gpt::parse(&mut *device) {
        Some(gpt) => gpt,
        None => return Ok(None),
    };

    let partition = gpt
        .find_zold_root()
        .or_else(|| gpt.first());
    let Some(part) = partition else {
        return Ok(None);
    };

    let part_device = Box::new(PartitionDevice::new(
        device,
        part.first_lba,
        part.last_lba.saturating_sub(part.first_lba).wrapping_add(1),
    ));

    let mut fs = Ufs::on_device(part_device);
    if !fs.probe_magic().map_err(MountError::Format)? {
        return Ok(None);
    }

    let entries = initramfs::archive_entries();
    let stats = fs.seed(&entries).map_err(MountError::Seed)?;
    *MOUNT.lock() = Some(fs);
    Ok(Some(MountInfo { stats }))
}

/// Try to mount the root filesystem from a real AHCI/ATA disk.  Returns
/// `Ok(None)` when no disk with a UFS2 root partition is found.
fn mount_from_disk() -> Result<Option<MountInfo>, MountError> {
    // Initialise the block drivers (idempotent if already probed).
    ahci::init();
    ata::init();

    // AHCI/SATA ports.
    for port in 0..ahci::present_count() {
        if let Some(info) = mount_on_device(Box::new(AhciDisk::new(port)))? {
            return Ok(Some(info));
        }
    }

    // Legacy IDE/ATA drives.
    for drive in [AtaDrive::Master, AtaDrive::Slave] {
        if ata::info(drive).is_some() {
            if let Some(info) = mount_on_device(Box::new(AtaDisk::new(drive)))? {
                return Ok(Some(info));
            }
        }
    }

    Ok(None)
}

/// Mount the writable UFS2 root filesystem.
///
/// Tries a real block device first (AHCI/ATA → GPT → UFS2), then falls back
/// to a RAM-backed image seeded from the initramfs archive.  This keeps the
/// system bootable both on real hardware and in the initramfs-only boot path.
pub fn mount() -> Result<MountInfo, MountError> {
    if MOUNT.lock().is_some() {
        return Err(MountError::AlreadyMounted);
    }

    if let Ok(Some(info)) = mount_from_disk() {
        return Ok(info);
    }

    mount_ram()
}

pub fn is_mounted() -> bool {
    MOUNT.lock().is_some()
}

/// Run `f` against the mounted filesystem while holding the mount lock.
///
/// The returned closure must not call back into this module: the lock is not
/// reentrant.
fn with_fs<R>(f: impl FnOnce(&mut Ufs) -> R) -> Option<R> {
    let mut guard = MOUNT.lock();
    let fs = guard.as_mut()?;
    Some(f(fs))
}

fn fallback_meta(path: &str) -> Option<Meta> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return Some(Meta {
            ino: 0,
            mode: ufs2::IFDIR | 0o755,
            nlink: 2,
            uid: 0,
            gid: 0,
            size: 0,
            blocks: 0,
        });
    }
    if let Some((data, mode)) = initramfs::find(trimmed) {
        return Some(Meta {
            ino: 0,
            mode: ufs2::IFREG | (mode & 0o7777) as u16,
            nlink: 1,
            uid: 0,
            gid: 0,
            size: data.len() as u64,
            blocks: data.len().div_ceil(512) as u64,
        });
    }
    if !initramfs::list_dir(trimmed).is_empty() {
        return Some(Meta {
            ino: 0,
            mode: ufs2::IFDIR | 0o755,
            nlink: 2,
            uid: 0,
            gid: 0,
            size: 0,
            blocks: 0,
        });
    }
    None
}

/// Metadata for `path`, or `None` when it does not exist.
pub fn lookup(path: &str) -> Option<Meta> {
    let trimmed = path.trim_matches('/');
    if trimmed == "dev" {
        return Some(Meta {
            ino: 0,
            mode: ufs2::IFDIR | 0o755,
            nlink: 2,
            uid: 0,
            gid: 0,
            size: 0,
            blocks: 0,
        });
    }
    if is_dev_node(path) {
        return Some(Meta {
            ino: 0,
            mode: ufs2::IFCHR | 0o666,
            nlink: 1,
            uid: 0,
            gid: 0,
            size: 0,
            blocks: 0,
        });
    }
    if is_mounted() {
        with_fs(|fs| fs.lookup_meta(path)).flatten()
    } else {
        fallback_meta(path)
    }
}

pub fn is_dir(path: &str) -> bool {
    lookup(path).map(|meta| meta.is_dir()).unwrap_or(false)
}

/// Read a whole regular file.  Returns `(contents, permission bits)`.
pub fn find(path: &str) -> Option<(Vec<u8>, u32)> {
    if is_mounted() {
        let meta = with_fs(|fs| fs.lookup_meta(path)).flatten()?;
        if !meta.is_file() {
            return None;
        }
        let data = with_fs(|fs| fs.read_file(path)).and_then(|result| result.ok())?;
        Some((data, u32::from(meta.mode & 0o7777)))
    } else {
        initramfs::find(path).map(|(data, mode)| (data.to_vec(), mode))
    }
}

/// Synthetic device nodes exposed under `/dev`.  These are synthesized
/// in-kernel (like `/proc`) and are always present regardless of what is
/// stored on the UFS2 root filesystem.
pub fn dev_entries() -> Vec<(String, bool)> {
    let mut entries = Vec::new();
    entries.push((String::from("null"), false));
    entries.push((String::from("zero"), false));
    entries.push((String::from("sda"), false));
    entries.push((String::from("sdb"), false));
    entries.push((String::from("sdc"), false));
    entries.push((String::from("hda"), false));
    entries.push((String::from("hdb"), false));
    entries
}

/// True when `path` refers to a synthesized `/dev` node.
pub fn is_dev_node(path: &str) -> bool {
    let trimmed = path.trim_matches('/');
    matches!(trimmed, "dev" | "dev/null" | "dev/zero" | "dev/sda" | "dev/sdb"
        | "dev/sdc" | "dev/hda" | "dev/hdb")
}

pub fn list_dir(path: &str) -> Vec<(String, bool)> {
    let trimmed = path.trim_matches('/');
    if trimmed == "dev" {
        return dev_entries();
    }
    if is_mounted() {
        with_fs(|fs| fs.list_dir(path))
            .and_then(|result| result.ok())
            .unwrap_or_default()
    } else {
        initramfs::list_dir(path)
    }
}

pub fn read_at(path: &str, offset: u64, buffer: &mut [u8]) -> Result<usize, UfsError> {
    if is_mounted() {
        with_fs(|fs| fs.read_at(path, offset, buffer)).unwrap_or(Err(UfsError::ReadOnly))
    } else {
        let (data, _) = initramfs::find(path).ok_or(UfsError::NotFound)?;
        let offset = offset as usize;
        if offset >= data.len() {
            return Ok(0);
        }
        let count = buffer.len().min(data.len() - offset);
        buffer[..count].copy_from_slice(&data[offset..offset + count]);
        Ok(count)
    }
}

pub fn create(path: &str, mode: u16) -> Result<(), UfsError> {
    with_fs(|fs| fs.create(path, mode)).unwrap_or(Err(UfsError::ReadOnly))
}

pub fn write_at(path: &str, offset: u64, data: &[u8]) -> Result<usize, UfsError> {
    with_fs(|fs| fs.write_at(path, offset, data)).unwrap_or(Err(UfsError::ReadOnly))
}

pub fn write_file(path: &str, data: &[u8], mode: u16) -> Result<(), UfsError> {
    with_fs(|fs| fs.write_file(path, data, mode)).unwrap_or(Err(UfsError::ReadOnly))
}

pub fn truncate(path: &str) -> Result<(), UfsError> {
    with_fs(|fs| fs.truncate(path)).unwrap_or(Err(UfsError::ReadOnly))
}

/// Replace the permission bits of `path` (the filesystem side of `chmod`).
pub fn set_mode(path: &str, mode: u16) -> Result<(), UfsError> {
    with_fs(|fs| fs.set_mode(path, mode)).unwrap_or(Err(UfsError::ReadOnly))
}

/// Create a file owned by the caller's effective uid/gid.
pub fn create_owned(path: &str, mode: u16, uid: u32, gid: u32) -> Result<(), UfsError> {
    with_fs(|fs| fs.create_owned(path, mode, uid, gid)).unwrap_or(Err(UfsError::ReadOnly))
}

/// Create a directory owned by the caller's effective uid/gid.
pub fn mkdir_owned(path: &str, mode: u16, uid: u32, gid: u32) -> Result<(), UfsError> {
    with_fs(|fs| fs.mkdir_owned(path, mode, uid, gid)).unwrap_or(Err(UfsError::ReadOnly))
}

/// Replace the owner of `path` (the filesystem side of `chown`).
pub fn set_owner(path: &str, uid: Option<u32>, gid: Option<u32>) -> Result<(), UfsError> {
    with_fs(|fs| fs.set_owner(path, uid, gid)).unwrap_or(Err(UfsError::ReadOnly))
}

pub fn mkdir_p(path: &str, mode: u16) -> Result<(), UfsError> {
    with_fs(|fs| fs.mkdir_p(path, mode)).unwrap_or(Err(UfsError::ReadOnly))
}

pub fn mkdir(path: &str, mode: u16) -> Result<(), UfsError> {
    with_fs(|fs| fs.mkdir(path, mode)).unwrap_or(Err(UfsError::ReadOnly))
}

pub fn unlink(path: &str) -> Result<(), UfsError> {
    with_fs(|fs| fs.unlink(path)).unwrap_or(Err(UfsError::ReadOnly))
}

pub fn stats() -> Option<Stats> {
    with_fs(|fs| fs.stats()).and_then(Result::ok)
}
