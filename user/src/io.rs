//! Console I/O over handles 0/1/2.

use core::fmt::{self, Write};

use paradox_abi::handle;

use crate::sys;

/// Line-buffered writer for one handle.
pub struct Writer {
    handle: u64,
    buffer: [u8; 256],
    len: usize,
}

impl Writer {
    pub const fn new(handle: u64) -> Self {
        Self {
            handle,
            buffer: [0; 256],
            len: 0,
        }
    }

    pub fn flush(&mut self) {
        let mut offset = 0;
        while offset < self.len {
            match sys::write(self.handle, &self.buffer[offset..self.len]) {
                Ok(0) | Err(_) => break,
                Ok(written) => offset += written,
            }
        }
        self.len = 0;
    }
}

impl Write for Writer {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for &byte in text.as_bytes() {
            if self.len == self.buffer.len() {
                self.flush();
            }
            self.buffer[self.len] = byte;
            self.len += 1;
            if byte == b'\n' {
                self.flush();
            }
        }
        Ok(())
    }
}

pub fn print_to(handle: u64, args: fmt::Arguments<'_>) {
    let mut writer = Writer::new(handle);
    let _ = writer.write_fmt(args);
    writer.flush();
}

/// Nothing is buffered across calls; kept for the runtime's exit path.
pub fn flush() {}

pub fn write_all(handle: u64, mut bytes: &[u8]) -> sys::Result<()> {
    while !bytes.is_empty() {
        let written = sys::write(handle, bytes)?;
        if written == 0 {
            return Err(paradox_abi::errno::EPIPE);
        }
        bytes = &bytes[written..];
    }
    Ok(())
}

pub fn stdout(bytes: &[u8]) {
    let _ = write_all(handle::STDOUT, bytes);
}

/// Read one line (cooked mode) into `buffer`; returns it without the newline.
pub fn read_line(buffer: &mut [u8]) -> sys::Result<&str> {
    let mut len = 0;
    while len < buffer.len() {
        let read = sys::read(handle::STDIN, &mut buffer[len..])?;
        if read == 0 {
            break;
        }
        len += read;
        if buffer[len - 1] == b'\n' {
            len -= 1;
            break;
        }
    }
    Ok(core::str::from_utf8(&buffer[..len]).unwrap_or(""))
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => { $crate::io::print_to($crate::abi::handle::STDOUT, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($arg:tt)*) => { $crate::io::print_to($crate::abi::handle::STDOUT, format_args!("{}\n", format_args!($($arg)*))) };
}

#[macro_export]
macro_rules! eprintln {
    ($($arg:tt)*) => { $crate::io::print_to($crate::abi::handle::STDERR, format_args!("{}\n", format_args!($($arg)*))) };
}
