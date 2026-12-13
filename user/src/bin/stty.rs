//! Native `stty` (zold-system-tty): inspect and change console termios.
//! Usage: stty [-a] [-icanon|icanon] [-echo|-echo] [raw]
//! `raw` sets -icanon -echo -ixon -icrnl; `sane` restores the defaults.
#![no_std]
#![no_main]

use zoldrt::*;

fn default_termios() -> [u8; TERMIOS_SIZE] {
    let mut termios = [0u8; TERMIOS_SIZE];
    termios[1] = 0x05;
    termios[4] = 0x01;
    termios[8] = 0xBD;
    termios[10] = 0x30;
    termios[12] = 0x1B;
    termios[13] = 0x80;
    termios[17] = 3;
    termios[18] = 28;
    termios[19] = 127;
    termios[20] = 21;
    termios[21] = 4;
    termios[23] = 1;
    termios
}

fn flags(termios: &[u8; TERMIOS_SIZE], offset: usize) -> u32 {
    u32::from_le_bytes([
        termios[offset],
        termios[offset + 1],
        termios[offset + 2],
        termios[offset + 3],
    ])
}

fn set_flags(termios: &mut [u8; TERMIOS_SIZE], offset: usize, value: u32) {
    let bytes = value.to_le_bytes();
    termios[offset..offset + 4].copy_from_slice(&bytes);
}

#[no_mangle]
pub extern "C" fn _start_rust(argc: u64, argv: *const *const u8) -> ! {
    let mut termios = default_termios();
    if tcgetattr(0, &mut termios) < 0 {
        eprint("stty: tcgetattr failed (no console?)\n");
        exit(1);
    }
    let original = termios;

    let mut show = false;
    let mut changed = false;
    for index in 1..argc as usize {
        let Some(arg) = get_arg(argv, index) else {
            continue;
        };
        match arg {
            "-a" => show = true,
            "raw" => {
                let lflag = flags(&termios, TERMIOS_LFLAG)
                    & !(TERM_ICANON | TERM_ECHO | TERM_ECHOE | TERM_ISIG | TERM_IEXTEN);
                set_flags(&mut termios, TERMIOS_LFLAG, lflag);
                let iflag = flags(&termios, TERMIOS_IFLAG) & !(TERM_IXON | TERM_ICRNL);
                set_flags(&mut termios, TERMIOS_IFLAG, iflag);
                changed = true;
            }
            "sane" => {
                termios = default_termios();
                changed = true;
            }
            "icanon" | "-icanon" | "echo" | "-echo" => {
                let bit = if arg.ends_with("icanon") { TERM_ICANON } else { TERM_ECHO };
                let value = if arg.starts_with('-') {
                    flags(&termios, TERMIOS_LFLAG) & !bit
                } else {
                    flags(&termios, TERMIOS_LFLAG) | bit
                };
                set_flags(&mut termios, TERMIOS_LFLAG, value);
                changed = true;
            }
            _ => {
                eprint("stty: unsupported option: ");
                eprint(arg);
                eprint("\nusage: stty [-a] [raw|sane] [-icanon|icanon] [-echo|echo]\n");
                exit(2);
            }
        }
    }

    if changed && tcsetattr(0, &termios) < 0 {
        eprint("stty: tcsetattr failed\n");
        exit(1);
    }
    if show {
        print("speed 38400 baud; line = 0; min = 1; time = 0\n");
        print("iflag=");
        print_byte(b'0');
        // Print raw flag words as fixed-width hex: enough for diagnostics
        // without a full termios name table.
        print(" lflag=");
        print_word(flags(&termios, TERMIOS_LFLAG));
        print("\n");
    }
    let _ = original;
    exit(0)
}

fn print_word(value: u32) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buffer = [b'0'; 8];
    for (index, slot) in buffer.iter_mut().enumerate() {
        *slot = HEX[((value >> (28 - index * 4)) & 0xF) as usize];
    }
    print(core::str::from_utf8(&buffer).unwrap_or(""));
}
