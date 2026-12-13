//! Native `df` (zold-ultils-system): report filesystem usage via statfs.
//! Usage: df [path]   (default: /)
#![no_std]
#![no_main]

use zoldrt::*;

fn decimal(value: u64, buffer: &mut [u8]) -> &[u8] {
    if value == 0 {
        buffer[0] = b'0';
        return &buffer[..1];
    }
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    let mut remaining = value;
    while remaining != 0 {
        digits[count] = b'0' + (remaining % 10) as u8;
        remaining /= 10;
        count += 1;
    }
    for index in 0..count {
        buffer[index] = digits[count - 1 - index];
    }
    &buffer[..count]
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let target = if argc > 1 {
        get_arg(argv, 1).unwrap_or("/")
    } else {
        "/"
    };
    let mut path = [0u8; 256];
    let count = target.len().min(path.len() - 1);
    path[..count].copy_from_slice(&target.as_bytes()[..count]);
    path[count] = 0;
    let info = match statfs(&path[..=count]) {
        Ok(info) => info,
        Err(_) => {
            eprint("df: cannot stat ");
            eprint(target);
            eprint("\n");
            exit(1);
        }
    };

    let kblock = if info.block_size >= 1024 {
        info.block_size / 1024
    } else {
        1
    };
    let total_used = info.blocks.saturating_sub(info.bfree);

    // One buffer per rendered number: `decimal` returns a slice borrowed from
    // its buffer, so the buffers must outlive the `write_all` calls below.
    let mut size_buffer = [0u8; 20];
    let mut used_buffer = [0u8; 20];
    let mut available_buffer = [0u8; 20];
    let mut capacity_buffer = [0u8; 20];

    let size = decimal(info.blocks.saturating_mul(kblock), &mut size_buffer);
    let used = decimal(total_used.saturating_mul(kblock), &mut used_buffer);
    let available = decimal(info.bavail.saturating_mul(kblock), &mut available_buffer);
    let percent = if info.blocks == 0 {
        0
    } else {
        used_percent(total_used, info.blocks)
    };
    let capacity = decimal(percent, &mut capacity_buffer);

    print("Filesystem           1K-blocks      Used Available Use% Mounted on\n");
    print("zoldufs2");
    pad(b"", 21 - 8);
    pad_left(size, 15);
    pad_left(used, 5);
    pad_left(available, 10);
    pad_left(capacity, 4);
    print("% /\n");
    exit(0)
}

fn used_percent(used: u64, total: u64) -> u64 {
    (used.saturating_mul(100) / total).min(100)
}

/// Write `text` right-aligned in a field `width` columns wide.
fn pad_left(text: &[u8], width: usize) {
    pad(b"", width.saturating_sub(text.len()));
    write_all(1, text);
}

fn pad(text: &[u8], width: usize) {
    for _ in 0..width.saturating_sub(text.len()) {
        print_byte(b' ');
    }
}
