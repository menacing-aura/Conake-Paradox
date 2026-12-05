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
