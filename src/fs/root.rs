//! Writable root filesystem facade.
//!
//! At boot the kernel formats a UFS2 filesystem on an in-RAM disk built from
//! physically contiguous frames, then seeds it from the initramfs archive.
//! From that point on `/` is writable: native programs can create files,
//! redirect output and make directories through the Linux-compatible syscall
//! layer.
//!
//! Until [`mount`] succeeds the facade falls back to the read-only initramfs,
//! which keeps the very early boot and host tests working.  Once mounted the
//! UFS2 image is authoritative; deleted files do not reappear from the
//! archive.

use alloc::string::String;
use alloc::vec::Vec;

use crate::boot::phys_to_virt;
use crate::fs::initramfs;
use crate::fs::ufs2::{self, Meta, Stats, Ufs, UfsError, DISK_BYTES};
use crate::memory;
use crate::memory::frame::FRAME_SIZE;
use crate::sync::SpinLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountError {
    AlreadyMounted,
    NoFrames,
    Format(UfsError),
    Seed(UfsError),
}

#[derive(Clone, Copy, Debug)]
pub struct MountInfo {
    pub frames: usize,
    pub stats: Stats,
}

struct Region {
    virt: u64,
}

static MOUNT: SpinLock<Option<Region>> = SpinLock::new(None);

/// Format a UFS2 image on freshly allocated frames and seed it from the
/// initramfs archive.
pub fn mount() -> Result<MountInfo, MountError> {
    if MOUNT.lock().is_some() {
        return Err(MountError::AlreadyMounted);
    }

    // The seed comes from the parsed initramfs (loaded from the
    // Multiboot2 module by the boot sequence).  Do not attempt a fallback
    // here: without a module that would mean "no seed", and an embedded
    // fallback would re-introduce the old boot coupling.
    if !initramfs::is_ready() {
        return Err(MountError::Format(UfsError::Invalid));
    }

    let frames = DISK_BYTES / FRAME_SIZE as usize;
    let start = memory::allocate_frames(frames).ok_or(MountError::NoFrames)?;
    let virt = phys_to_virt(start.start_address());

    // SAFETY: `allocate_frames` returned a contiguous, exclusively owned run of
    // physical frames; the direct map aliases it read/write for the kernel.
    unsafe {
        core::ptr::write_bytes(virt as *mut u8, 0, DISK_BYTES);
    }

    let entries = initramfs::archive_entries();
    let stats = {
        let image = unsafe { core::slice::from_raw_parts_mut(virt as *mut u8, DISK_BYTES) };
        let mut fs = Ufs::new(image);
        fs.format().map_err(MountError::Format)?;
        fs.seed(&entries).map_err(MountError::Seed)?
    };

    *MOUNT.lock() = Some(Region { virt });
    Ok(MountInfo { frames, stats })
}

pub fn is_mounted() -> bool {
    MOUNT.lock().is_some()
}

/// Run `f` against the mounted filesystem while holding the mount lock.
///
/// The returned closure must not call back into this module: the lock is not
/// reentrant.
fn with_fs<R>(f: impl FnOnce(&mut Ufs<'_>) -> R) -> Option<R> {
    let guard = MOUNT.lock();
    let region = guard.as_ref()?;
    // SAFETY: the region is exclusively owned by the mount and only mutated
    // while the spin lock above is held.
    let image = unsafe { core::slice::from_raw_parts_mut(region.virt as *mut u8, DISK_BYTES) };
    let mut fs = Ufs::new(image);
    Some(f(&mut fs))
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

pub fn list_dir(path: &str) -> Vec<(String, bool)> {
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
    with_fs(|fs| fs.stats())
}
