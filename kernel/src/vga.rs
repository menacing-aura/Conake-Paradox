use core::ptr::write_volatile;

const WIDTH: usize = 80;
const HEIGHT: usize = 25;
/// VGA text buffer: physical 0xB8000 through the bootstrap identity map in
/// early boot, then a dedicated uncached higher-half mapping (PDX-008H).
static VGA_BASE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0xb8000);

pub fn base() -> *mut u16 {
    VGA_BASE.load(core::sync::atomic::Ordering::Relaxed) as *mut u16
}

pub fn set_base(virt: u64) {
    VGA_BASE.store(virt, core::sync::atomic::Ordering::Relaxed);
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
#[repr(u8)]
pub enum Color {
    Black = 0,
    Blue = 1,
    Green = 2,
    Cyan = 3,
    Red = 4,
    Magenta = 5,
    Brown = 6,
    LightGray = 7,
    DarkGray = 8,
    LightBlue = 9,
    LightGreen = 10,
    LightCyan = 11,
    LightRed = 12,
    Pink = 13,
    Yellow = 14,
    White = 15,
}

pub fn clear_screen() {
    for row in 0..HEIGHT {
        for column in 0..WIDTH {
            write_cell(row, column, b' ', Color::Black, Color::Black);
        }
    }
}

pub fn write_line(row: usize, text: &str, foreground: Color) {
    if row >= HEIGHT {
        return;
    }

    for (column, byte) in text.bytes().take(WIDTH).enumerate() {
        write_cell(row, column, byte, foreground, Color::Black);
    }
}

/// Write `text` and fill the rest of the row with `background` (fatal screens).
pub fn write_line_padded(row: usize, text: &str, foreground: Color, background: Color) {
    let bytes = text.as_bytes();
    for column in 0..WIDTH {
        let byte = bytes.get(column).copied().unwrap_or(b' ');
        write_cell(row, column, byte, foreground, background);
    }
}

fn write_cell(row: usize, column: usize, byte: u8, foreground: Color, background: Color) {
    if row >= HEIGHT || column >= WIDTH {
        return;
    }

    let color = ((background as u8) << 4) | (foreground as u8);
    let value = ((color as u16) << 8) | byte as u16;
    let offset = row * WIDTH + column;

    unsafe {
        write_volatile(base().add(offset), value);
    }
}
