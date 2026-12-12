//! Embedded initramfs.
//!
//! `scripts/initramfs.sh` packs `build/initramfs` into a USTAR archive before
//! the kernel is compiled.  The archive lives in `.rodata` and is parsed once
//! after the heap is available.

use super::tar::{self, TarError};
use crate::sync::SpinLock;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

// The host build scripts create the archive before invoking cargo.  Host unit
// tests do not need it, so they compile with an empty image.
#[cfg(not(test))]
static IMAGE: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/build/initramfs.tar"));
#[cfg(test)]
static IMAGE: &[u8] = &[];

pub struct File {
    pub name: String,
    pub data: &'static [u8],
    pub mode: u32,
}

static FILES: SpinLock<Vec<File>> = SpinLock::new(Vec::new());
static ENTRIES: SpinLock<Vec<tar::Entry<'static>>> = SpinLock::new(Vec::new());
static INITIALIZED: AtomicBool = AtomicBool::new(false);

pub fn init() -> Result<usize, TarError> {
    if INITIALIZED.load(Ordering::Acquire) {
        return Ok(FILES.lock().len());
    }

    let entries = tar::parse(IMAGE)?;
    let mut files = FILES.lock();
    files.clear();
    for entry in &entries {
        if entry.is_dir {
            continue;
        }
        files.push(File {
            name: normalize(&entry.name),
            data: entry.data,
            mode: entry.mode,
        });
    }
    *ENTRIES.lock() = entries;
    let count = files.len();
    INITIALIZED.store(true, Ordering::Release);
    Ok(count)
}

/// Snapshot of the parsed archive, including directories.
///
/// Used once at boot to seed the writable UFS2 root.  The returned entries
/// borrow the embedded archive for `'static`, so cloning them is cheap apart
/// from the name strings.
pub fn archive_entries() -> Vec<tar::Entry<'static>> {
    ENTRIES.lock().clone()
}

pub fn is_ready() -> bool {
    INITIALIZED.load(Ordering::Acquire)
}

pub fn file_count() -> usize {
    FILES.lock().len()
}

/// Find a regular file by absolute or relative path.
pub fn find(path: &str) -> Option<(&'static [u8], u32)> {
    let name = normalize(path);
    let files = FILES.lock();
    files
        .iter()
        .find(|file| file.name == name)
        .map(|file| (file.data, file.mode))
}

/// List the direct children of a directory.  Returns `(name, is_dir)`.
pub fn list_dir(path: &str) -> Vec<(String, bool)> {
    let dir = normalize(path);
    let files = FILES.lock();
    let mut result: Vec<(String, bool)> = Vec::new();

    for file in files.iter() {
        let child = if dir.is_empty() {
            Some(file.name.as_str())
        } else {
            file.name
                .strip_prefix(dir.as_str())
                .and_then(|rest| rest.strip_prefix('/'))
        };

        let Some(rest) = child else {
            continue;
        };
        if rest.is_empty() {
            continue;
        }

        let (name, is_dir) = match rest.split_once('/') {
            Some((head, _)) => (head, true),
            None => (rest, false),
        };
        if !result.iter().any(|(existing, _)| existing == name) {
            result.push((String::from(name), is_dir));
        }
    }

    result.sort_by(|a, b| a.0.cmp(&b.0));
    result
}

fn normalize(path: &str) -> String {
    let mut path = path.trim();
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    path.trim_start_matches('/').trim_end_matches('/').into()
}

#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn normalizes_paths() {
        assert_eq!(normalize("/bin/hello"), "bin/hello");
        assert_eq!(normalize("./etc/motd"), "etc/motd");
        assert_eq!(normalize("/"), "");
        assert_eq!(normalize("bin/"), "bin");
    }
}
