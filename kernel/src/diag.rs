//! PDX-008H real-hardware diagnostics.
//!
//! Real machines often have no serial port, so every boot stage is also shown
//! on the VGA text screen as a numbered checkpoint, and fatal errors are
//! drawn on the bottom rows together with the last checkpoint reached. A
//! hang is identified by the last checkpoint on screen. COM1 gets the same
//! lines (`[paradox] checkpoint N/9: ...`).

use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::serial::Serial;
use crate::vga::{self, Color};

pub const CHECKPOINTS: [&str; 9] = [
    "kernel entry (long mode, Rust)",
    "CPU tables, PIC, PIT, PS/2",
    "memory map + frame allocator",
    "kernel heap",
    "kernel address space (direct map)",
    "scheduler (timer preemption)",
    "ring-3 processes + syscalls",
    "paradox-init (PID 1)",
    "Paradox Shell",
];

/// Screen rows used for checkpoints before the console takes the screen.
const FIRST_ROW: usize = 10;

static LAST: AtomicU8 = AtomicU8::new(0);
static CONSOLE_OWNS_SCREEN: AtomicBool = AtomicBool::new(false);

/// Record checkpoint `number` (1-based) with an optional detail.
pub fn checkpoint(number: u8, detail: core::fmt::Arguments<'_>) {
    LAST.store(number, Ordering::Relaxed);
    let name = CHECKPOINTS[usize::from(number - 1)];
    let mut line = Line::new();
    let _ = write!(line, "[ OK ] {number}/9 {name}");
    let mut extra = Line::new();
    let _ = write!(extra, "{detail}");
    if !extra.as_str().is_empty() {
        let _ = write!(line, ": {}", extra.as_str());
    }
    let _ = writeln!(
        Serial,
        "[paradox] checkpoint {number}/9: {name}{}{}",
        if extra.as_str().is_empty() { "" } else { ": " },
        extra.as_str()
    );
    if CONSOLE_OWNS_SCREEN.load(Ordering::Relaxed) {
        crate::console::kernel_line(line.as_str());
    } else {
        vga::write_line(
            FIRST_ROW + usize::from(number - 1),
            line.as_str(),
            Color::LightGreen,
        );
    }
}

/// The console cleared the screen; later checkpoints go through it.
pub fn console_took_screen() {
    CONSOLE_OWNS_SCREEN.store(true, Ordering::Relaxed);
}

pub fn last_checkpoint() -> u8 {
    LAST.load(Ordering::Relaxed)
}

/// Draw a fatal error on the bottom three rows (direct VGA writes, no locks).
pub fn fatal_screen(title: &str, detail: core::fmt::Arguments<'_>) {
    let mut first = Line::new();
    let _ = write!(first, "{title}");
    let mut second = Line::new();
    let _ = write!(second, "{detail}");
    let mut third = Line::new();
    let last = last_checkpoint();
    if last == 0 {
        let _ = write!(third, "No checkpoint reached. Photo this screen.");
    } else {
        let _ = write!(
            third,
            "Last checkpoint {last}/9 ({}). Photo this screen.",
            CHECKPOINTS[usize::from(last - 1)]
        );
    }
    vga::write_line_padded(22, first.as_str(), Color::White, Color::Red);
    vga::write_line_padded(23, second.as_str(), Color::White, Color::Red);
    vga::write_line_padded(24, third.as_str(), Color::Yellow, Color::Red);
}

/// Fixed 80-byte line buffer (no heap: usable before the heap and in panics).
pub struct Line {
    bytes: [u8; 80],
    len: usize,
}

impl Line {
    pub const fn new() -> Self {
        Self {
            bytes: [0; 80],
            len: 0,
        }
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("?")
    }
}

impl Write for Line {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        for &byte in text.as_bytes() {
            if self.len == self.bytes.len() {
                break;
            }
            self.bytes[self.len] = if byte.is_ascii() && !byte.is_ascii_control() {
                byte
            } else {
                b'?'
            };
            self.len += 1;
        }
        Ok(())
    }
}
