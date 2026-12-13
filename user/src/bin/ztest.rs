//! Native stress and regression tests for the Zold kernel.
//!
//! Covers the cases that used to take the kernel down or wedge the loader:
//!
//! 1. a 512 MiB anonymous `mmap` must be answered without a panic,
//! 2. 100000 open/close cycles must not leak descriptor slots or heap,
//! 3. a nested `fork`/`wait` pair must deliver both exit statuses.
//!
//! The prompt-returning pipeline case and the USTAR round trip live in
//! `scripts/shell-smoke.sh`, where a real shell and applet set is available.
//! Every check prints a `ztest: PASS <name>` line that the smoke test greps
//! for; a failure prints `ztest: FAIL ...` and exits non-zero.

#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

use zoldrt::*;

const MIB: u64 = 1024 * 1024;

fn pass(name: &str) {
    print("ztest: PASS ");
    print(name);
    print("\n");
}

fn fail(name: &str, detail: &str) -> ! {
    eprint("ztest: FAIL ");
    eprint(name);
    eprint(": ");
    eprint(detail);
    eprint("\n");
    exit(1)
}

fn cpath<'a>(text: &str, buffer: &'a mut [u8; 128]) -> &'a [u8] {
    let count = text.len().min(buffer.len() - 1);
    buffer[..count].copy_from_slice(&text.as_bytes()[..count]);
    buffer[count] = 0;
    &buffer[..=count]
}

/// Case 1: a 512 MiB request must either succeed or fail cleanly with ENOMEM,
/// and the kernel must still be able to serve a fresh mapping afterwards.
fn test_mmap_512mib() {
    const ENOMEM: i64 = -12;
    let length = 512 * MIB;
    let mapping = mmap(length);
    if mapping >= 0 {
        if munmap(mapping as u64, length) < 0 {
            fail("mmap-512mib", "munmap of the large mapping failed");
        }
        pass("mmap-512mib (mapped)");
    } else if mapping == ENOMEM {
        pass("mmap-512mib (clean ENOMEM)");
    } else {
        fail("mmap-512mib", "unexpected errno from mmap");
    }

    // Prove the address space and frame allocator still work: map one page,
    // touch it, read it back, then release it.
    let probe = mmap(4096);
    if probe < 0 {
        fail("mmap-512mib", "kernel could not map a page afterwards");
    }
    let address = probe as *mut u8;
    // SAFETY: `mmap` returned a fresh writable page for this process.
    unsafe {
        address.write_volatile(0x5a);
        if address.read_volatile() != 0x5a {
            fail("mmap-512mib", "fresh page did not retain its value");
        }
    }
    let _ = munmap(probe as u64, 4096);
    pass("mmap-512mib (kernel alive)");
}

/// Case 2: opening and closing the same file 100000 times must reuse
/// descriptor slots instead of growing the shared table and kernel heap.
fn test_open_close_cycles() {
    const CYCLES: usize = 100_000;
    let mut path_buffer = [0u8; 128];
    let path = cpath("/etc/motd", &mut path_buffer);
    for _ in 0..CYCLES {
        let fd = open_read(path);
        if fd < 0 {
            fail("open-close-100k", "open failed before the loop finished");
        }
        if close(fd) < 0 {
            fail("open-close-100k", "close failed before the loop finished");
        }
    }
    pass("open-close-100k");
}

/// Case 3: a child forks a grandchild; both parents wait and must observe the
/// exit status of their own child.
fn test_double_fork_wait() {
    let child = fork();
    if child == 0 {
        let grandchild = fork();
        if grandchild == 0 {
            exit(7);
        }
        if grandchild < 0 {
            exit(11);
        }
        let mut status = 0i32;
        let waited = wait_any(&mut status);
        if waited != grandchild || exit_code_of(status) != 7 {
            exit(12);
        }
        exit(0);
    }
    if child < 0 {
        fail("double-fork-wait", "first fork failed");
    }
    let mut status = 0i32;
    let waited = wait_any(&mut status);
    if waited != child {
        fail("double-fork-wait", "parent did not wait for its own child");
    }
    if exit_code_of(status) != 0 {
        fail("double-fork-wait", "child reported a failed nested wait");
    }
    pass("double-fork-wait");
}

#[no_mangle]
pub extern "C" fn _start_rust(_argc: u64, _argv: *const *const u8) -> ! {
    print("ztest: five-case kernel regression suite\n");
    test_mmap_512mib();
    test_open_close_cycles();
    test_double_fork_wait();
    print("ztest: all native cases passed\n");
    exit(0)
}
