//! COM1 (16550 UART) serial debug output.

use crate::arch::x86_64::port::{inb, outb};
use core::fmt;

const COM1: u16 = 0x3F8;

/// Initialise COM1 at 38400 baud, 8N1, FIFO enabled.
pub fn init() {
    // SAFETY: COM1 (0x3F8-0x3FF) is owned exclusively by this driver.
    unsafe {
        outb(COM1 + 1, 0x00); // disable UART interrupts
        outb(COM1 + 3, 0x80); // enable DLAB
        outb(COM1, 0x03); // divisor low  (38400 baud)
        outb(COM1 + 1, 0x00); // divisor high
        outb(COM1 + 3, 0x03); // 8 bits, no parity, one stop bit
        outb(COM1 + 2, 0xC7); // enable + clear FIFO, 14-byte threshold
        outb(COM1 + 4, 0x03); // DTR + RTS
    }
}

fn write_byte(byte: u8) {
    // SAFETY: see `init`.
    unsafe {
        // Wait for the transmit holding register to be empty (LSR bit 5).
        while inb(COM1 + 5) & 0x20 == 0 {
            core::hint::spin_loop();
        }
        outb(COM1, byte);
    }
}

pub fn write_str(text: &str) {
    for byte in text.bytes() {
        if byte == b'\n' {
            write_byte(b'\r');
        }
        write_byte(byte);
    }
}

/// `core::fmt` adapter so formatted messages can go to COM1.
pub struct Serial;

impl fmt::Write for Serial {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        write_str(text);
        Ok(())
    }
}
