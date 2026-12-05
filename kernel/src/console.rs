//! Console / TTY subsystem (PDX-008).
//!
//! Output: the whole 80x25 VGA text screen as a scrolling terminal (with a
//! small ANSI subset) plus COM2, which mirrors the console byte stream so
//! QEMU tests can read it. COM1 stays the kernel diagnostic log.
//!
//! Input: the keyboard IRQ decodes keys and feeds the line discipline here.
//! COOKED mode edits a line in the kernel with echo (backspace, Ctrl+U,
//! Ctrl+D = EOF) and completes it on Enter; RAW mode delivers bytes unechoed
//! with arrows as `ESC [ A..D`. READ blocks on a wait queue until data is
//! available. Ctrl+C terminates the foreground process unless the foreground
//! process itself put the console in raw mode (then it receives 0x03).

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use paradox_abi::tty;

use crate::arch::x86_64::port::{inb, outb};
use crate::keyboard::Key;
use crate::sched::wait::{Interrupted, WaitQueue};
use crate::sync::IrqLock;

const COM2: u16 = 0x2f8;
const WIDTH: usize = 80;
const HEIGHT: usize = 25;
const INPUT_CAPACITY: usize = 1024;
const LINE_CAPACITY: usize = 256;

const DEFAULT_COLOR: u8 = 0x07;
const ERROR_COLOR: u8 = 0x0c;

struct Terminal {
    row: usize,
    column: usize,
    color: u8,
    escape: Escape,
    params: [u16; 4],
    count: usize,
    com2: bool,
    active: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Escape {
    None,
    Started,
    Csi,
}

struct Input {
    raw: bool,
    raw_owner: u64,
    foreground: u64,
    line: Vec<u8>,
    ready: VecDeque<u8>,
    eof: bool,
}

static TERMINAL: IrqLock<Terminal> = IrqLock::new(Terminal {
    row: 0,
    column: 0,
    color: DEFAULT_COLOR,
    escape: Escape::None,
    params: [0; 4],
    count: 0,
    com2: false,
    active: false,
});

static INPUT: IrqLock<Option<Input>> = IrqLock::new(None);
static INPUT_READY: WaitQueue = WaitQueue::new();

/// Take over the VGA screen and probe COM2. Call once the heap exists.
pub fn init() {
    let com2 = probe_com2();
    {
        let mut terminal = TERMINAL.lock();
        terminal.com2 = com2;
        terminal.active = true;
        terminal.clear();
    }
    *INPUT.lock() = Some(Input {
        raw: false,
        raw_owner: 0,
        foreground: 0,
        line: Vec::with_capacity(LINE_CAPACITY),
        ready: VecDeque::with_capacity(INPUT_CAPACITY),
        eof: false,
    });
    crate::sched::print_line(format_args!(
        "[paradox] console: VGA terminal 80x25, COM2 mirror {}",
        if com2 { "present" } else { "absent" }
    ));
}

fn probe_com2() -> bool {
    // SAFETY: COM2 (0x2F8-0x2FF) is owned by this console driver.
    unsafe {
        outb(COM2 + 7, 0x5a);
        if inb(COM2 + 7) != 0x5a {
            return false;
        }
        outb(COM2 + 1, 0x00); // no UART interrupts
        outb(COM2 + 3, 0x80); // DLAB
        outb(COM2, 0x01); // 115200 baud
        outb(COM2 + 1, 0x00);
        outb(COM2 + 3, 0x03); // 8N1
        outb(COM2 + 2, 0xc7); // FIFO
        outb(COM2 + 4, 0x03);
    }
    true
}

fn com2_byte(byte: u8) {
    // SAFETY: see probe_com2; only called when the UART exists.
    unsafe {
        let mut spins = 0u32;
        while inb(COM2 + 5) & 0x20 == 0 && spins < 100_000 {
            spins += 1;
            core::hint::spin_loop();
        }
        outb(COM2, byte);
    }
}

impl Terminal {
    fn cell(&self, row: usize, column: usize, byte: u8, color: u8) {
        // SAFETY: row/column are bounds-checked; the VGA text buffer is
        // supervisor memory shared by every address space (kspace VGA window).
        unsafe {
            crate::vga::base()
                .add(row * WIDTH + column)
                .write_volatile(u16::from(color) << 8 | u16::from(byte))
        };
    }

    fn clear(&mut self) {
        for row in 0..HEIGHT {
            for column in 0..WIDTH {
                self.cell(row, column, b' ', DEFAULT_COLOR);
            }
        }
        self.row = 0;
        self.column = 0;
        self.update_cursor();
    }

    fn clear_to_end_of_line(&mut self) {
        for column in self.column..WIDTH {
            self.cell(self.row, column, b' ', DEFAULT_COLOR);
        }
    }

    fn scroll(&mut self) {
        // SAFETY: moves rows 1..HEIGHT up by one inside the 4000-byte buffer.
        unsafe {
            core::ptr::copy(
                crate::vga::base().add(WIDTH),
                crate::vga::base(),
                WIDTH * (HEIGHT - 1),
            )
        };
        for column in 0..WIDTH {
            self.cell(HEIGHT - 1, column, b' ', DEFAULT_COLOR);
        }
    }

    fn newline(&mut self) {
        self.column = 0;
        if self.row + 1 == HEIGHT {
            self.scroll();
        } else {
            self.row += 1;
        }
    }

    fn update_cursor(&self) {
        let position = (self.row * WIDTH + self.column) as u16;
        // SAFETY: CRT controller index/data ports, owned by the console.
        unsafe {
            outb(0x3d4, 0x0f);
            outb(0x3d5, position as u8);
            outb(0x3d4, 0x0e);
            outb(0x3d5, (position >> 8) as u8);
        }
    }

    fn put(&mut self, byte: u8) {
        match self.escape {
            Escape::Started => {
                self.escape = if byte == b'[' {
                    Escape::Csi
                } else {
                    Escape::None
                };
                self.params = [0; 4];
                self.count = 0;
                return;
            }
            Escape::Csi => {
                match byte {
                    b'0'..=b'9' => {
                        let slot = self.count.min(3);
                        self.params[slot] = self.params[slot]
                            .saturating_mul(10)
                            .saturating_add(u16::from(byte - b'0'));
                    }
                    b';' => self.count += 1,
                    _ => {
                        self.escape = Escape::None;
                        self.csi(byte);
                    }
                }
                return;
            }
            Escape::None => {}
        }
        match byte {
            0x1b => self.escape = Escape::Started,
            b'\n' => self.newline(),
            b'\r' => self.column = 0,
            0x08 => self.column = self.column.saturating_sub(1),
            b'\t' => {
                let next = (self.column / 8 + 1) * 8;
                while self.column < next.min(WIDTH) {
                    self.cell(self.row, self.column, b' ', self.color);
                    self.column += 1;
                }
            }
            0x20..=0x7e => {
                if self.column == WIDTH {
                    self.newline();
                }
                self.cell(self.row, self.column, byte, self.color);
                self.column += 1;
            }
            _ => {}
        }
    }

    fn csi(&mut self, command: u8) {
        let count = usize::from(self.params[0].max(1));
        match command {
            b'J' if self.params[0] == 2 => self.clear(),
            b'H' => {
                self.row = usize::from(self.params[0].max(1) - 1).min(HEIGHT - 1);
                self.column = usize::from(self.params[1].max(1) - 1).min(WIDTH - 1);
            }
            b'K' => self.clear_to_end_of_line(),
            b'D' => self.column = self.column.saturating_sub(count),
            b'C' => self.column = (self.column + count).min(WIDTH - 1),
            b'm' => {
                self.color = match self.params[0] {
                    31 => ERROR_COLOR,
                    32 => 0x0a,
                    33 => 0x0e,
                    36 => 0x0b,
                    _ => DEFAULT_COLOR,
                }
            }
            _ => {}
        }
    }

    fn write(&mut self, bytes: &[u8], color: u8) {
        let saved = self.color;
        self.color = color;
        for &byte in bytes {
            self.put(byte);
            if self.com2 {
                if byte == b'\n' {
                    com2_byte(b'\r');
                }
                com2_byte(byte);
            }
        }
        if self.color == color {
            self.color = saved;
        }
        self.update_cursor();
    }
}

/// Write console output (stdout, or stderr in red on VGA).
pub fn write(bytes: &[u8], error: bool) {
    for chunk in bytes.chunks(128) {
        let mut terminal = TERMINAL.lock();
        if terminal.active {
            terminal.write(chunk, if error { ERROR_COLOR } else { DEFAULT_COLOR });
        }
    }
}

/// Kernel-originated console line (boot banner, power messages).
pub fn kernel_line(text: &str) {
    write(text.as_bytes(), false);
    write(b"\n", false);
}

/// Blocking READ: cooked mode returns at most one line; raw mode returns
/// whatever bytes are queued (at least one). Returns 0 at EOF (Ctrl+D).
pub fn read(out: &mut [u8]) -> Result<usize, Interrupted> {
    INPUT_READY.wait_until(|| {
        INPUT
            .lock()
            .as_ref()
            .is_some_and(|input| !input.ready.is_empty() || input.eof)
    })?;
    let mut guard = INPUT.lock();
    let Some(input) = guard.as_mut() else {
        return Ok(0);
    };
    if input.ready.is_empty() && input.eof {
        input.eof = false;
        return Ok(0);
    }
    let mut count = 0;
    while count < out.len() {
        let Some(byte) = input.ready.pop_front() else {
            break;
        };
        out[count] = byte;
        count += 1;
        if !input.raw && byte == b'\n' {
            break;
        }
    }
    Ok(count)
}

pub fn set_mode(mode: u64, pid: u64) -> bool {
    let mut guard = INPUT.lock();
    let Some(input) = guard.as_mut() else {
        return false;
    };
    match mode {
        tty::RAW => {
            input.raw = true;
            input.raw_owner = pid;
            // Pending cooked edits become raw input.
            let line = core::mem::take(&mut input.line);
            input.ready.extend(line);
        }
        tty::COOKED => {
            input.raw = false;
            input.raw_owner = 0;
        }
        _ => return false,
    }
    true
}

pub fn set_foreground(pid: u64) {
    if let Some(input) = INPUT.lock().as_mut() {
        input.foreground = pid;
    }
}

/// A finished process gives the foreground back to its parent.
pub fn process_exited(pid: u64, parent: u64) {
    if let Some(input) = INPUT.lock().as_mut() {
        if input.foreground == pid {
            input.foreground = parent;
        }
        if input.raw_owner == pid {
            input.raw = false;
            input.raw_owner = 0;
        }
    }
}

fn push_ready(input: &mut Input, bytes: &[u8]) {
    for &byte in bytes {
        if input.ready.len() < INPUT_CAPACITY {
            input.ready.push_back(byte);
        }
    }
}

/// Keyboard IRQ entry: run the line discipline for one key.
pub fn key(key: Key) {
    let mut echo: [u8; 8] = [0; 8];
    let mut echo_len = 0;
    let mut kill = None;
    {
        let mut guard = INPUT.lock();
        let Some(input) = guard.as_mut() else {
            return;
        };
        if key == Key::Byte(0x03) && !(input.raw && input.raw_owner == input.foreground) {
            // Ctrl+C: terminate the foreground program, or drop the line.
            input.line.clear();
            echo[..3].copy_from_slice(b"^C\n");
            echo_len = 3;
            if input.foreground > 1 && input.foreground != input.raw_owner {
                kill = Some(input.foreground);
            }
        } else if input.raw {
            let bytes: &[u8] = match key {
                Key::Byte(byte) => &[byte],
                Key::Up => b"\x1b[A",
                Key::Down => b"\x1b[B",
                Key::Right => b"\x1b[C",
                Key::Left => b"\x1b[D",
                Key::Home => b"\x1b[H",
                Key::End => b"\x1b[F",
                Key::Delete => b"\x1b[3~",
            };
            push_ready(input, bytes);
        } else if let Key::Byte(byte) = key {
            match byte {
                b'\n' => {
                    let line = core::mem::take(&mut input.line);
                    push_ready(input, &line);
                    push_ready(input, b"\n");
                    input.line = line;
                    input.line.clear();
                    echo[0] = b'\n';
                    echo_len = 1;
                }
                0x08 => {
                    if input.line.pop().is_some() {
                        echo[..3].copy_from_slice(b"\x08 \x08");
                        echo_len = 3;
                    }
                }
                0x15 => {
                    // Ctrl+U: erase the line.
                    let erased = input.line.len();
                    input.line.clear();
                    drop(guard);
                    for _ in 0..erased {
                        write(b"\x08 \x08", false);
                    }
                    return;
                }
                0x04 => {
                    // Ctrl+D: EOF on an empty line, else submit without newline.
                    let line = core::mem::take(&mut input.line);
                    if line.is_empty() {
                        input.eof = true;
                    }
                    push_ready(input, &line);
                    input.line = line;
                    input.line.clear();
                }
                0x20..=0x7e | b'\t' if input.line.len() < LINE_CAPACITY => {
                    input.line.push(byte);
                    echo[0] = byte;
                    echo_len = 1;
                }
                _ => {}
            }
        }
    }
    if echo_len > 0 {
        write(&echo[..echo_len], false);
    }
    if let Some(pid) = kill {
        let _ = crate::process::kill(pid, None);
    }
    INPUT_READY.wake_all();
}
