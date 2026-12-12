//! PS/2 keyboard driver (scan code set 1).
//!
//! IRQ1 fills a small ring buffer.  The bootstrap shell consumes characters
//! from this buffer without touching the hardware directly.

use crate::arch::x86_64::port::inb;
use crate::sync::SpinLock;

const DATA_PORT: u16 = 0x60;
const BUFFER_SIZE: usize = 256;

const SCANCODE_ESCAPE: u8 = 0x01;
const SCANCODE_BACKSPACE: u8 = 0x0E;
const SCANCODE_TAB: u8 = 0x0F;
const SCANCODE_ENTER: u8 = 0x1C;
const SCANCODE_LEFT_CTRL: u8 = 0x1D;
const SCANCODE_LEFT_SHIFT: u8 = 0x2A;
const SCANCODE_RIGHT_SHIFT: u8 = 0x36;
const SCANCODE_LEFT_ALT: u8 = 0x38;
const SCANCODE_SPACE: u8 = 0x39;
const SCANCODE_CAPS_LOCK: u8 = 0x3A;

const MAP: [u8; 59] = [
    0,
    SCANCODE_ESCAPE,
    b'1',
    b'2',
    b'3',
    b'4',
    b'5',
    b'6',
    b'7',
    b'8',
    b'9',
    b'0',
    b'-',
    b'=',
    SCANCODE_BACKSPACE,
    SCANCODE_TAB,
    b'q',
    b'w',
    b'e',
    b'r',
    b't',
    b'y',
    b'u',
    b'i',
    b'o',
    b'p',
    b'[',
    b']',
    SCANCODE_ENTER,
    SCANCODE_LEFT_CTRL,
    b'a',
    b's',
    b'd',
    b'f',
    b'g',
    b'h',
    b'j',
    b'k',
    b'l',
    b';',
    b'\'',
    b'`',
    SCANCODE_LEFT_SHIFT,
    b'\\',
    b'z',
    b'x',
    b'c',
    b'v',
    b'b',
    b'n',
    b'm',
    b',',
    b'.',
    b'/',
    SCANCODE_RIGHT_SHIFT,
    b'*',
    SCANCODE_LEFT_ALT,
    b' ',
    SCANCODE_CAPS_LOCK,
];

const SHIFTED: [u8; 59] = [
    0,
    SCANCODE_ESCAPE,
    b'!',
    b'@',
    b'#',
    b'$',
    b'%',
    b'^',
    b'&',
    b'*',
    b'(',
    b')',
    b'_',
    b'+',
    SCANCODE_BACKSPACE,
    SCANCODE_TAB,
    b'Q',
    b'W',
    b'E',
    b'R',
    b'T',
    b'Y',
    b'U',
    b'I',
    b'O',
    b'P',
    b'{',
    b'}',
    SCANCODE_ENTER,
    SCANCODE_LEFT_CTRL,
    b'A',
    b'S',
    b'D',
    b'F',
    b'G',
    b'H',
    b'J',
    b'K',
    b'L',
    b':',
    b'"',
    b'~',
    SCANCODE_LEFT_SHIFT,
    b'|',
    b'Z',
    b'X',
    b'C',
    b'V',
    b'B',
    b'N',
    b'M',
    b'<',
    b'>',
    b'?',
    SCANCODE_RIGHT_SHIFT,
    b'*',
    SCANCODE_LEFT_ALT,
    b' ',
    SCANCODE_CAPS_LOCK,
];

struct KeyboardState {
    shift: bool,
    caps: bool,
    ctrl: bool,
    alt: bool,
    extended: bool,
    buffer: [u8; BUFFER_SIZE],
    head: usize,
    tail: usize,
}

impl KeyboardState {
    const fn new() -> Self {
        Self {
            shift: false,
            caps: false,
            ctrl: false,
            alt: false,
            extended: false,
            buffer: [0; BUFFER_SIZE],
            head: 0,
            tail: 0,
        }
    }

    fn push(&mut self, byte: u8) {
        let next = (self.head + 1) % BUFFER_SIZE;
        if next != self.tail {
            self.buffer[self.head] = byte;
            self.head = next;
        }
    }

    fn pop(&mut self) -> Option<u8> {
        if self.head == self.tail {
            None
        } else {
            let byte = self.buffer[self.tail];
            self.tail = (self.tail + 1) % BUFFER_SIZE;
            Some(byte)
        }
    }
}

static KEYBOARD: SpinLock<KeyboardState> = SpinLock::new(KeyboardState::new());

/// Called from the IRQ1 handler.
pub fn on_irq() {
    // SAFETY: reading the keyboard controller data port is the documented way
    // to acknowledge IRQ1.
    let scancode = unsafe { inb(DATA_PORT) };
    let mut state = KEYBOARD.lock();

    if scancode == 0xE0 {
        state.extended = true;
        return;
    }
    if state.extended {
        state.extended = false;
        return; // arrows, keypad and other extended keys are not bound yet
    }

    let released = scancode & 0x80 != 0;
    let code = scancode & 0x7F;
    match code {
        SCANCODE_LEFT_SHIFT | SCANCODE_RIGHT_SHIFT => state.shift = !released,
        SCANCODE_LEFT_CTRL => state.ctrl = !released,
        SCANCODE_LEFT_ALT => state.alt = !released,
        SCANCODE_CAPS_LOCK if !released => state.caps = !state.caps,
        _ if !released => {
            let index = code as usize;
            if index < MAP.len() {
                let mut byte = if state.shift {
                    SHIFTED[index]
                } else {
                    MAP[index]
                };
                if state.caps && byte.is_ascii_lowercase() {
                    byte = byte.to_ascii_uppercase();
                } else if state.caps && state.shift && byte.is_ascii_uppercase() {
                    byte = byte.to_ascii_lowercase();
                }
                if state.ctrl && byte.is_ascii_alphabetic() {
                    byte = byte.to_ascii_lowercase() & 0x1F;
                }
                if byte != 0 {
                    state.push(byte);
                }
            }
        }
        _ => {}
    }
}

/// Queue a character decoded by another input driver (the USB HID keyboard).
pub fn push(byte: u8) {
    KEYBOARD.lock().push(byte);
}

/// Retrieve one character, if available.
pub fn try_read() -> Option<u8> {
    KEYBOARD.lock().pop()
}

/// True when a character is queued, without consuming it (for `poll`).
pub fn has_data() -> bool {
    let state = KEYBOARD.lock();
    state.head != state.tail
}
