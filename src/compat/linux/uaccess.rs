//! User-memory access helpers for the Linux ABI.
//!
//! The kernel runs with the user page tables installed, so user pages are
//! reachable through the higher-half direct map.  Every access is validated
//! against `PTE_USER` first; a bad pointer becomes `-EFAULT` instead of a
//! kernel page fault.

use super::abi::EFAULT;
use crate::arch::x86_64::paging;
use crate::boot::phys_to_virt;
use alloc::string::String;

/// Copy `dst.len()` bytes from user address `src`.
pub fn copy_from_user(dst: &mut [u8], src: u64) -> Result<(), i64> {
    let mut done = 0usize;
    while done < dst.len() {
        let address = src
            .checked_add(done as u64)
            .ok_or(EFAULT)?;
        let phys = paging::translate_user(address).ok_or(EFAULT)?;
        let offset = (address & (super::abi::PAGE_SIZE - 1)) as usize;
        let chunk = (super::abi::PAGE_SIZE as usize - offset).min(dst.len() - done);
        // SAFETY: `translate_user` proved that the page is present and belongs
        // to user space; the direct map aliases it for the kernel.
        unsafe {
            core::ptr::copy_nonoverlapping(
                phys_to_virt(phys) as *const u8,
                dst.as_mut_ptr().add(done),
                chunk,
            );
        }
        done += chunk;
    }
    Ok(())
}

/// Copy `src` into user address `dst`.
pub fn copy_to_user(dst: u64, src: &[u8]) -> Result<(), i64> {
    let mut done = 0usize;
    while done < src.len() {
        let address = dst
            .checked_add(done as u64)
            .ok_or(EFAULT)?;
        let phys = paging::translate_user(address).ok_or(EFAULT)?;
        let offset = (address & (super::abi::PAGE_SIZE - 1)) as usize;
        let chunk = (super::abi::PAGE_SIZE as usize - offset).min(src.len() - done);
        // SAFETY: `translate_user` proved that the page is present and belongs
        // to user space; the direct map aliases it for the kernel.
        unsafe {
            core::ptr::copy_nonoverlapping(
                src.as_ptr().add(done),
                phys_to_virt(phys) as *mut u8,
                chunk,
            );
        }
        done += chunk;
    }
    Ok(())
}

/// Read a plain-old-data value from user memory.
pub fn read_user<T: Copy>(address: u64) -> Result<T, i64> {
    let mut value = core::mem::MaybeUninit::<T>::uninit();
    let bytes = unsafe {
        core::slice::from_raw_parts_mut(
            value.as_mut_ptr() as *mut u8,
            core::mem::size_of::<T>(),
        )
    };
    copy_from_user(bytes, address)?;
    // SAFETY: every byte was initialized from user memory.
    Ok(unsafe { value.assume_init() })
}

/// Write a plain-old-data value to user memory.
pub fn write_user<T: Copy>(address: u64, value: &T) -> Result<(), i64> {
    let bytes = unsafe {
        core::slice::from_raw_parts(value as *const T as *const u8, core::mem::size_of::<T>())
    };
    copy_to_user(address, bytes)
}

/// Read a NUL-terminated path from user memory into `buf`.
///
/// Returns the number of bytes copied, excluding the terminator.
pub fn read_cstring(address: u64, buf: &mut [u8]) -> Result<usize, i64> {
    if buf.is_empty() {
        return Err(EFAULT);
    }
    let max = buf.len() - 1;
    for index in 0..max {
        let address = address.checked_add(index as u64).ok_or(EFAULT)?;
        let phys = paging::translate_user(address).ok_or(EFAULT)?;
        // SAFETY: `translate_user` validated the page.
        let byte = unsafe { core::ptr::read_volatile(phys_to_virt(phys) as *const u8) };
        if byte == 0 {
            buf[index] = 0;
            return Ok(index);
        }
        buf[index] = byte;
    }
    Err(super::abi::ENAMETOOLONG)
}

/// Convenience wrapper that returns the path as an owned `String`.
pub fn read_path(address: u64) -> Result<String, i64> {
    let mut buffer = [0u8; 256];
    let length = read_cstring(address, &mut buffer)?;
    Ok(String::from_utf8_lossy(&buffer[..length]).into_owned())
}

/// Copy a NUL-terminated string to user memory.
pub fn write_cstr(address: u64, text: &[u8]) -> Result<(), i64> {
    copy_to_user(address, text)?;
    copy_to_user(address + text.len() as u64, &[0])?;
    Ok(())
}
