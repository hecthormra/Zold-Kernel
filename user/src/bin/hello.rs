//! Native hello program: proves ring 3 and the compatibility ABI end to end.
#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

use zoldrt::*;

const UTS_LENGTH: usize = 65;

#[repr(C)]
struct Utsname {
    sysname: [u8; UTS_LENGTH],
    nodename: [u8; UTS_LENGTH],
    release: [u8; UTS_LENGTH],
    version: [u8; UTS_LENGTH],
    machine: [u8; UTS_LENGTH],
    domainname: [u8; UTS_LENGTH],
}

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

fn fail(name: &str) -> ! {
    eprint("[user] FAIL: ");
    eprint(name);
    eprint("\n");
    exit(1)
}

fn check(result: i64) -> u64 {
    if result < 0 {
        fail("syscall returned an error");
    }
    result as u64
}

#[no_mangle]
pub extern "C" fn _start_rust(_argc: u64, _argv: *const *const u8) -> ! {
    print("[user] hello from ring 3\n");

    let pid = check(getpid());
    if pid < 1 {
        fail("getpid");
    }

    let mut uts = Utsname {
        sysname: [0; UTS_LENGTH],
        nodename: [0; UTS_LENGTH],
        release: [0; UTS_LENGTH],
        version: [0; UTS_LENGTH],
        machine: [0; UTS_LENGTH],
        domainname: [0; UTS_LENGTH],
    };
    check(unsafe { syscall(SYS_UNAME, &mut uts as *mut Utsname as u64, 0, 0, 0, 0, 0) });
    if &uts.sysname[..6] != b"ZoldOS" {
        fail("uname");
    }
    print("[user] uname: ZoldOS\n");

    let mut time = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    check(unsafe {
        syscall(
            SYS_CLOCK_GETTIME,
            CLOCK_MONOTONIC,
            &mut time as *mut Timespec as u64,
            0,
            0,
            0,
            0,
        )
    });
    if time.tv_nsec < 0 || time.tv_nsec >= 1_000_000_000 {
        fail("clock_gettime");
    }

    let mut tls_slot = [0u64; 4];
    let tls = tls_slot.as_mut_ptr() as u64;
    check(unsafe { syscall(SYS_ARCH_PRCTL, ARCH_SET_FS, tls, 0, 0, 0, 0) });
    let mut observed = 0u64;
    check(unsafe {
        syscall(
            SYS_ARCH_PRCTL,
            ARCH_GET_FS,
            &mut observed as *mut u64 as u64,
            0,
            0,
            0,
            0,
        )
    });
    check(unsafe { syscall(SYS_ARCH_PRCTL, ARCH_SET_FS, 0, 0, 0, 0, 0) });
    if observed != tls {
        fail("arch_prctl");
    }
    let _ = &mut tls_slot;
    print("[user] arch_prctl FS ok\n");

    let base = check(unsafe { syscall(SYS_BRK, 0, 0, 0, 0, 0, 0) });
    let grown = check(unsafe { syscall(SYS_BRK, base + 8192, 0, 0, 0, 0, 0) });
    if grown < base + 8192 {
        fail("brk");
    }

    let mapping = check(unsafe {
        syscall(
            SYS_MMAP,
            0,
            4096,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
            (-1i64) as u64,
            0,
        )
    });
    // SAFETY: the kernel just mapped this page for this process.
    unsafe {
        let page = mapping as *mut u64;
        core::ptr::write_volatile(page, 0x5A4F_4C44_5553_4552);
        if core::ptr::read_volatile(page) != 0x5A4F_4C44_5553_4552 {
            fail("mmap readback");
        }
    }
    check(unsafe { syscall(SYS_MUNMAP, mapping, 4096, 0, 0, 0, 0) });
    print("[user] brk/mmap ok\n");

    let path = b"/etc/motd\0";
    let fd = check(open_read(path)) as i64;
    let mut buffer = [0u8; 128];
    let read = {
        let count = read_fd(fd, &mut buffer);
        check(count)
    };
    check(close(fd));
    let text = &buffer[..read as usize];
    if !text.starts_with(b"ZoldOS native userland") {
        fail("read /etc/motd");
    }
    print("[user] motd: ");
    write_all(1, text);
    if !text.ends_with(b"\n") {
        print("\n");
    }

    print("[user] all compatibility checks passed\n");
    exit(0)
}
