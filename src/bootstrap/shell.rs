//! Bootstrap shell.
//!
//! The shell runs inside the first kernel process.  It reads from the PS/2
//! keyboard and from COM1 (so it can be driven over a serial console as well)
//! and dispatches a small set of diagnostic commands.

use crate::arch::x86_64::halt_forever;
use crate::bootstrap::selftest;
use crate::console;
use crate::drivers::{keyboard, pit, serial};
use crate::fs::{root, ufs2};
use crate::memory;
use crate::{print, println};
use alloc::vec::Vec;
use core::arch::asm;

const MAX_LINE: usize = 128;

/// Execute a single command line.  Blank lines are ignored.
pub fn execute(line: &str) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    let (command, rest) = match line.split_once(char::is_whitespace) {
        Some((command, rest)) => (command, rest.trim_start()),
        None => (line, ""),
    };

    match command {
        "help" => {
            println!("commands:");
            println!("  help            show this text");
            println!("  version         kernel version and build");
            println!("  mem             heap and frame summary");
            println!("  frames          physical frame allocator stats");
            println!("  heap            heap allocator stats");
            println!("  uptime          timer ticks and milliseconds");
            println!("  test            run integrated kernel self-tests");
            println!("  clear           clear the VGA console");
            println!("  echo <text>     print text");
            println!("  ls [path]       list directory entries");
            println!("  cat <path>      print a file");
            println!("  mkdir <path>    create a directory (recursively)");
            println!("  write <p> <text> create or replace a file");
            println!("  append <p> <t>  append text to a file");
            println!("  rm <path>       remove a file or empty directory");
            println!("  ufsinfo         writable UFS2 root statistics");
            println!("  ufstest         exercise create/write/read/append/large-file");
            println!("  run <path>      execute a native ELF in ring 3");
            println!("  ksh [args...]   run the native Zold shell (interactive if no args)");
            println!("  kinit           run /etc/kinit.d startup scripts via ksh");
            println!("  kpkg [args...]  run the shell-script package manager");
            println!("  usbinfo         UHCI controller and HID device state");
            println!("  halt            stop the kernel");
            println!("  poweroff        power off the VM (QEMU debug exit)");
            println!("  reboot          reboot the machine");
            println!("  install <dev> [--yes]   instalar rootfs UFS2 em disco (ex: install /dev/sda --yes)");
        }
        "version" => {
            println!(
                "{} {} — bootstrap process, kernel-mode task",
                crate::kernel::NAME,
                crate::kernel::VERSION
            );
        }
        "mem" => {
            print_heap();
            print_frames();
        }
        "frames" => print_frames(),
        "heap" => print_heap(),
        "uptime" => {
            println!(
                "ticks={} uptime={} ms ({} Hz)",
                pit::ticks(),
                pit::uptime_ms(),
                pit::TICK_HZ
            );
        }
        "test" => {
            let report = selftest::run();
            if report.failed != 0 {
                println!("[shell] self-tests failed: {}", report.failed);
            } else {
                println!("[shell] all {} self-tests passed", report.passed);
            }
        }
        "clear" => {
            console::clear_screen();
        }
        "echo" => println!("{}", rest),
        "ls" => {
            let path = if rest.is_empty() { "/" } else { rest };
            let entries = root::list_dir(path);
            if entries.is_empty() {
                println!("[shell] empty or missing directory: {}", path);
            } else {
                for (name, is_dir) in entries {
                    println!("{}{}", name, if is_dir { "/" } else { "" });
                }
            }
        }
        "cat" => {
            if rest.is_empty() {
                println!("usage: cat <path>");
            } else {
                match root::find(rest) {
                    Some((data, _)) => console::write_bytes(&data),
                    None => println!("[shell] not found: {}", rest),
                }
            }
        }
        "run" => {
            let mut parts = rest.split_whitespace();
            let Some(path) = parts.next() else {
                println!("usage: run <path> [args...]");
                return;
            };
            let args: Vec<&str> = parts.collect();
            match crate::compat::linux::process::run(path, &args) {
                Ok(status) => println!("[shell] {} exited with status {}", path, status),
                Err(error) => println!("[shell] cannot run {}: {:?}", path, error),
            }
        }
        "ksh" => run_user_program("/bin/ksh", "/bin/ksh", rest),
        "kinit" => run_user_program("/bin/kinit", "/bin/kinit", rest),
        "kpkg" => run_user_program("/bin/kpkg", "/bin/ksh", rest),
        "usbinfo" => crate::drivers::usb::info(),
        "ufsinfo" => print_ufs(),
        "ufstest" => match ufs_selftest() {
            Ok(()) => println!("[ufs] self-test passed"),
            Err(error) => println!("[ufs] self-test failed: {:?}", error),
        },
        "mkdir" => {
            if rest.is_empty() {
                println!("usage: mkdir <path>");
            } else {
                match root::mkdir_p(rest, 0o755) {
                    Ok(()) => println!("[ufs] created {}", rest),
                    Err(error) => println!("[ufs] mkdir {} failed: {:?}", rest, error),
                }
            }
        }
        "write" | "append" => {
            match rest.split_once(char::is_whitespace) {
                Some((path, text)) if !path.is_empty() => {
                    let text = text.trim_start();
                    let result = if command == "write" {
                        root::write_file(path, text.as_bytes(), 0o644)
                    } else {
                        let offset = root::lookup(path).map(|meta| meta.size).unwrap_or(0);
                        root::write_at(path, offset, text.as_bytes()).map(|_| ())
                    };
                    match result {
                        Ok(()) => println!("[ufs] wrote {} ({} bytes)", path, text.len()),
                        Err(error) => println!("[ufs] write {} failed: {:?}", path, error),
                    }
                }
                _ => println!("usage: {} <path> <text>", command),
            }
        }
        "rm" => {
            if rest.is_empty() {
                println!("usage: rm <path>");
            } else {
                match root::unlink(rest) {
                    Ok(()) => println!("[ufs] removed {}", rest),
                    Err(error) => println!("[ufs] rm {} failed: {:?}", rest, error),
                }
            }
        }
        "halt" => {
            println!("[shell] halting");
            halt_forever();
        }
        "poweroff" => {
            println!("[shell] powering off");
            crate::arch::x86_64::qemu_exit(true);
        }
        "reboot" => {
            println!("[shell] rebooting");
            crate::arch::x86_64::reboot();
        }
        "install" => {
            if rest.is_empty() {
                println!("usage: install <device> [--yes]");
                return;
            }
            run_user_program("/bin/install", "/bin/install", rest);
        }
        other => println!("[shell] unknown command: {} (try 'help')", other),
    }
}

fn run_user_program(display: &str, path: &str, rest: &str) {
    let mut args: Vec<&str> = Vec::new();
    if display == "/bin/kpkg" {
        args.push("/bin/kpkg");
    }
    args.extend(rest.split_whitespace());
    match crate::compat::linux::process::run_with_env(path, &args, &["PATH=/bin"]) {
        Ok(status) => println!("[shell] {} exited with status {}", display, status),
        Err(error) => println!("[shell] cannot run {}: {:?}", display, error),
    }
}

fn print_frames() {
    match memory::stats() {
        Some(stats) => println!(
            "frames: total={} free={} used={} free_bytes={} MiB",
            stats.total_frames,
            stats.free_frames,
            stats.used_frames,
            stats.free_bytes() / (1024 * 1024)
        ),
        None => println!("frames: allocator not initialized"),
    }
}

fn print_heap() {
    let stats = memory::heap::stats();
    println!(
        "heap: total={} KiB used={} B free={} B peak={} B allocs={} frees={}",
        stats.total_bytes / 1024,
        stats.used_bytes,
        stats.free_bytes,
        stats.peak_bytes,
        stats.allocations,
        stats.frees
    );
}

fn print_ufs() {
    match root::stats() {
        Some(stats) => println!(
            "ufs: mounted={} bytes={} MiB files={} dirs={} free_blocks={} free_inodes={}",
            root::is_mounted(),
            stats.bytes / (1024 * 1024),
            stats.files,
            stats.directories,
            stats.free_blocks,
            stats.free_inodes
        ),
        None => println!("ufs: not mounted (read-only initramfs fallback)"),
    }
}

const UFS_TEST_DIR: &str = "/tmp/ufstest";
const UFS_TEST_SMALL: &str = "/tmp/ufstest/hello.txt";
const UFS_TEST_LARGE: &str = "/tmp/ufstest/large.bin";

fn ufs_selftest() -> Result<(), ufs2::UfsError> {
    if !root::is_mounted() {
        return Err(ufs2::UfsError::ReadOnly);
    }
    root::mkdir_p(UFS_TEST_DIR, 0o755)?;

    root::write_file(UFS_TEST_SMALL, b"hello ufs\n", 0o644)?;
    let (data, _) = root::find(UFS_TEST_SMALL).ok_or(ufs2::UfsError::NotFound)?;
    if data != b"hello ufs\n" {
        return Err(ufs2::UfsError::Invalid);
    }

    let size = data.len() as u64;
    root::write_at(UFS_TEST_SMALL, size, b"append\n")?;
    let (data, _) = root::find(UFS_TEST_SMALL).ok_or(ufs2::UfsError::NotFound)?;
    if data != b"hello ufs\nappend\n" {
        return Err(ufs2::UfsError::Invalid);
    }

    // Cross the 12 direct blocks and use single-indirect addressing.
    let mut large = Vec::with_capacity(200_000);
    for value in 0..200_000u32 {
        large.push((value % 251) as u8);
    }
    root::write_file(UFS_TEST_LARGE, &large, 0o644)?;
    let (readback, _) = root::find(UFS_TEST_LARGE).ok_or(ufs2::UfsError::NotFound)?;
    if readback != large {
        return Err(ufs2::UfsError::Invalid);
    }
    root::truncate(UFS_TEST_LARGE)?;
    let meta = root::lookup(UFS_TEST_LARGE).ok_or(ufs2::UfsError::NotFound)?;
    if meta.size != 0 {
        return Err(ufs2::UfsError::Invalid);
    }

    let entries = root::list_dir(UFS_TEST_DIR);
    if !entries.iter().any(|(name, _)| name == "hello.txt") {
        return Err(ufs2::UfsError::NotFound);
    }

    root::unlink(UFS_TEST_LARGE)?;
    root::unlink(UFS_TEST_SMALL)?;
    root::unlink(UFS_TEST_DIR)?;
    if root::lookup(UFS_TEST_DIR).is_some() {
        return Err(ufs2::UfsError::Invalid);
    }
    Ok(())
}

/// Run a fixed script, then hand control to the interactive prompt.  The
/// scripted part makes the bootstrap verifiable in headless runs.
pub fn run(script: &[&str]) -> ! {
    for command in script {
        println!("zold> {}", command);
        execute(command);
    }
    interactive()
}

fn interactive() -> ! {
    println!();
    println!("Interactive shell ready.  Type 'help' for commands.");
    let mut line = [0u8; MAX_LINE];
    let mut length = 0usize;
    print!("zold> ");

    loop {
        // USB HID reports are polled here as well as in blocking console
        // reads; the controller keeps the interrupt endpoints armed.
        crate::drivers::usb::poll();
        let byte = serial::try_read_byte().or_else(keyboard::try_read);
        let Some(byte) = byte else {
            // SAFETY: interrupts are enabled and 'hlt' simply waits for the
            // next timer or keyboard interrupt.
            unsafe { asm!("hlt", options(nomem, nostack, preserves_flags)) };
            continue;
        };

        match byte {
            b'\r' | b'\n' => {
                println!();
                let text = core::str::from_utf8(&line[..length]).unwrap_or("");
                execute(text);
                length = 0;
                print!("zold> ");
            }
            0x08 | 0x7F => {
                if length > 0 {
                    length -= 1;
                    print!("\u{8} \u{8}");
                }
            }
            0x20..=0x7E => {
                if length < MAX_LINE {
                    line[length] = byte;
                    length += 1;
                    print!("{}", byte as char);
                }
            }
            _ => {}
        }
    }
}
