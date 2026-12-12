//! Compiler support routines.
//!
//! The host `compiler_builtins` for x86_64-unknown-linux-gnu deliberately
//! expects libc to provide the string/memory primitives.  A freestanding
//! kernel must supply them itself.  These implementations favour correctness
//! and predictability over speed; they are only used by the compiler for bulk
//! copies and by a handful of `core` routines.

// These symbols exist to satisfy a freestanding build.  Under `cfg(test)` the
// host standard library already provides them, and defining them would
// interpose on libc, so the whole module is excluded from host tests.
#![cfg(not(test))]

use core::ffi::c_void;
use core::ptr;

#[no_mangle]
pub unsafe extern "C" fn memcpy(dest: *mut c_void, src: *const c_void, n: usize) -> *mut c_void {
    let dest = dest as *mut u8;
    let src = src as *const u8;
    let mut i = 0usize;
    while i < n {
        // SAFETY: the caller guarantees both ranges are valid for `n` bytes and
        // non-overlapping.  Volatile accesses keep LLVM from turning this loop
        // back into a call to memcpy.
        unsafe {
            let byte = ptr::read_volatile(src.add(i));
            ptr::write_volatile(dest.add(i), byte);
        }
        i += 1;
    }
    dest as *mut c_void
}

#[no_mangle]
pub unsafe extern "C" fn memmove(dest: *mut c_void, src: *const c_void, n: usize) -> *mut c_void {
    let dest_addr = dest as usize;
    let src_addr = src as usize;
    if dest_addr < src_addr || dest_addr >= src_addr.saturating_add(n) {
        // SAFETY: the ranges do not overlap in the forward direction.
        return unsafe { memcpy(dest, src, n) };
    }

    let dest = dest as *mut u8;
    let src = src as *const u8;
    let mut i = n;
    while i > 0 {
        i -= 1;
        // SAFETY: overlapping backwards copy is valid because dest > src.
        unsafe {
            let byte = ptr::read_volatile(src.add(i));
            ptr::write_volatile(dest.add(i), byte);
        }
    }
    dest as *mut c_void
}

#[no_mangle]
pub unsafe extern "C" fn memset(dest: *mut c_void, value: i32, n: usize) -> *mut c_void {
    let dest = dest as *mut u8;
    let byte = value as u8;
    let mut i = 0usize;
    while i < n {
        // SAFETY: the caller guarantees `dest` is valid for `n` bytes.
        unsafe { ptr::write_volatile(dest.add(i), byte) };
        i += 1;
    }
    dest as *mut c_void
}

#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> i32 {
    let a = a as *const u8;
    let b = b as *const u8;
    let mut i = 0usize;
    while i < n {
        // SAFETY: the caller guarantees both ranges are valid for `n` bytes.
        let (x, y) = unsafe { (ptr::read_volatile(a.add(i)), ptr::read_volatile(b.add(i))) };
        if x != y {
            return x as i32 - y as i32;
        }
        i += 1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn bcmp(a: *const c_void, b: *const c_void, n: usize) -> i32 {
    // SAFETY: the caller guarantees both ranges are valid for `n` bytes.
    unsafe { memcmp(a, b, n) }
}

#[no_mangle]
pub unsafe extern "C" fn strlen(s: *const core::ffi::c_char) -> usize {
    let s = s as *const u8;
    let mut n = 0usize;
    loop {
        // SAFETY: the caller guarantees a NUL-terminated string.
        let byte = unsafe { ptr::read_volatile(s.add(n)) };
        if byte == 0 {
            return n;
        }
        n += 1;
    }
}
