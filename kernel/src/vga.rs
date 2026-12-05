use core::ptr::write_volatile;

const WIDTH: usize = 80;
const HEIGHT: usize = 25;
const VGA_BUFFER: *mut u16 = 0xb8000 as *mut u16;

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

fn write_cell(row: usize, column: usize, byte: u8, foreground: Color, background: Color) {
    if row >= HEIGHT || column >= WIDTH {
        return;
    }

    let color = ((background as u8) << 4) | (foreground as u8);
    let value = ((color as u16) << 8) | byte as u16;
    let offset = row * WIDTH + column;

    unsafe {
        write_volatile(VGA_BUFFER.add(offset), value);
    }
}
