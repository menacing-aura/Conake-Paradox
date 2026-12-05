//! Set 1 scancode decoding for unmodified main-row digits and Latin letters.

use core::sync::atomic::{AtomicU8, Ordering};

// IRQ1 on the bootstrap CPU is the only writer, and interrupt gates prevent
// reentry. Keep the prefix state private to the decoder.
static SKIP_BYTES: AtomicU8 = AtomicU8::new(0);

pub(crate) fn decode_scancode(scancode: u8) -> Option<char> {
    let skip = SKIP_BYTES.load(Ordering::Relaxed);
    if skip != 0 {
        SKIP_BYTES.store(skip - 1, Ordering::Relaxed);
        return None;
    }

    let character = match scancode {
        0xe0 => {
            SKIP_BYTES.store(1, Ordering::Relaxed);
            return None;
        }
        0xe1 => {
            // Pause starts with E1 and uses five more bytes in Set 1.
            SKIP_BYTES.store(5, Ordering::Relaxed);
            return None;
        }
        0x02..=0x0b => b"1234567890"[(scancode - 0x02) as usize],
        0x10..=0x19 => b"QWERTYUIOP"[(scancode - 0x10) as usize],
        0x1e..=0x26 => b"ASDFGHJKL"[(scancode - 0x1e) as usize],
        0x2c..=0x32 => b"ZXCVBNM"[(scancode - 0x2c) as usize],
        // Key releases have the high bit set and match no press ranges.
        _ => return None,
    };
    Some(char::from(character))
}

/// PDX-008 console keys: US layout with Shift, Caps Lock and Ctrl, plus the
/// E0-prefixed navigation keys. Separate state from `decode_scancode`, which
/// keeps the PDX-003 COM1 key log unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Key {
    /// A byte to deliver: printable ASCII, '\n', 0x08 (backspace), '\t',
    /// 0x1b (Esc), or a control code 0x01..=0x1a for Ctrl+letter.
    Byte(u8),
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Delete,
}

pub(crate) struct Decoder {
    extended: bool,
    skip: u8,
    left_shift: bool,
    right_shift: bool,
    ctrl: bool,
    caps: bool,
}

const NORMAL: &[u8; 58] =
    b"\0\x1b1234567890-=\x08\tqwertyuiop[]\n\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
const SHIFTED: &[u8; 58] =
    b"\0\x1b!@#$%^&*()_+\x08\tQWERTYUIOP{}\n\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";

impl Decoder {
    pub(crate) const fn new() -> Self {
        Self {
            extended: false,
            skip: 0,
            left_shift: false,
            right_shift: false,
            ctrl: false,
            caps: false,
        }
    }

    pub(crate) fn feed(&mut self, scancode: u8) -> Option<Key> {
        if self.skip > 0 {
            self.skip -= 1;
            return None;
        }
        match scancode {
            0xe0 => {
                self.extended = true;
                return None;
            }
            0xe1 => {
                self.skip = 5;
                return None;
            }
            _ => {}
        }
        let extended = core::mem::replace(&mut self.extended, false);
        let released = scancode & 0x80 != 0;
        let code = scancode & 0x7f;
        match (extended, code) {
            (_, 0x1d) => {
                self.ctrl = !released;
                return None;
            }
            (false, 0x2a) => {
                self.left_shift = !released;
                return None;
            }
            (false, 0x36) => {
                self.right_shift = !released;
                return None;
            }
            // Fake shifts that some keyboards wrap around navigation keys.
            (true, 0x2a | 0x36) => return None,
            _ => {}
        }
        if released {
            return None;
        }
        if extended {
            return match code {
                0x48 => Some(Key::Up),
                0x50 => Some(Key::Down),
                0x4b => Some(Key::Left),
                0x4d => Some(Key::Right),
                0x47 => Some(Key::Home),
                0x4f => Some(Key::End),
                0x53 => Some(Key::Delete),
                0x1c => Some(Key::Byte(b'\n')), // keypad Enter
                0x35 => Some(Key::Byte(b'/')),  // keypad /
                _ => None,
            };
        }
        if code == 0x3a {
            self.caps = !self.caps;
            return None;
        }
        let shift = self.left_shift || self.right_shift;
        let byte = *if shift { SHIFTED } else { NORMAL }.get(code as usize)?;
        if byte == 0 {
            return None;
        }
        let byte = if self.caps && byte.is_ascii_alphabetic() {
            byte ^ 0x20
        } else {
            byte
        };
        if self.ctrl && byte.is_ascii_alphabetic() {
            return Some(Key::Byte(byte.to_ascii_lowercase() - b'a' + 1));
        }
        Some(Key::Byte(byte))
    }
}
