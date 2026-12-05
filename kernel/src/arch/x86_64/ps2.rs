//! i8042 keyboard port for the BIOS-booted QEMU PC.

use core::hint::spin_loop;

use super::port::{inb, outb};

const COMMAND_STATUS: u16 = 0x64;
const DATA: u16 = 0x60;
const OUTPUT_FULL: u8 = 1 << 0;
const INPUT_FULL: u8 = 1 << 1;
const AUX_OUTPUT: u8 = 1 << 5;
const OUTPUT_ERROR: u8 = (1 << 6) | (1 << 7);

const DISABLE_KEYBOARD: u8 = 0xad;
const DISABLE_AUX: u8 = 0xa7;
const READ_CONFIG: u8 = 0x20;
const WRITE_CONFIG: u8 = 0x60;
const ENABLE_KEYBOARD: u8 = 0xae;
const KEYBOARD_IRQ: u8 = 1 << 0;
const AUX_IRQ: u8 = 1 << 1;
const TRANSLATE_TO_SET_1: u8 = 1 << 6;

const POLL_LIMIT: usize = 100_000;

/// Enable keyboard IRQs and Set 1 translation with IRQ1 still masked at the PIC.
/// The reference BIOS leaves the keyboard scanning in Set 2.
pub(super) fn init() -> Result<(), &'static str> {
    write_when_ready(COMMAND_STATUS, DISABLE_KEYBOARD)?;
    write_when_ready(COMMAND_STATUS, DISABLE_AUX)?;
    wait_for_input_ready()?;
    drain_output()?;

    write_when_ready(COMMAND_STATUS, READ_CONFIG)?;
    let config = read_config()?;
    write_when_ready(COMMAND_STATUS, WRITE_CONFIG)?;
    write_when_ready(
        DATA,
        (config | KEYBOARD_IRQ | TRANSLATE_TO_SET_1) & !AUX_IRQ,
    )?;
    write_when_ready(COMMAND_STATUS, ENABLE_KEYBOARD)?;
    wait_for_input_ready()
}

/// Consume the byte presented by IRQ1, if it contains keyboard data.
pub(super) fn read_scancode() -> Option<u8> {
    let (status, byte) = read_output()?;
    (status & (AUX_OUTPUT | OUTPUT_ERROR) == 0).then_some(byte)
}

fn drain_output() -> Result<(), &'static str> {
    for _ in 0..POLL_LIMIT {
        if read_output().is_none() {
            return Ok(());
        }
    }
    Err("i8042 output buffer did not drain")
}

fn read_config() -> Result<u8, &'static str> {
    for _ in 0..POLL_LIMIT {
        if let Some((status, value)) = read_output() {
            if status & (AUX_OUTPUT | OUTPUT_ERROR) != 0 {
                return Err("invalid i8042 configuration response");
            }
            return Ok(value);
        }
        spin_loop();
    }
    Err("i8042 configuration response timed out")
}

fn read_output() -> Option<(u8, u8)> {
    // SAFETY: the driver owns both ports. Reading DATA consumes the queued
    // byte, so only read when the controller reports that one is available.
    unsafe {
        let status = inb(COMMAND_STATUS);
        (status & OUTPUT_FULL != 0).then(|| (status, inb(DATA)))
    }
}

fn wait_for_input_ready() -> Result<(), &'static str> {
    for _ in 0..POLL_LIMIT {
        // SAFETY: the driver owns the i8042 status port.
        if unsafe { inb(COMMAND_STATUS) } & INPUT_FULL == 0 {
            return Ok(());
        }
        spin_loop();
    }
    Err("i8042 input buffer stayed busy")
}

fn write_when_ready(port: u16, byte: u8) -> Result<(), &'static str> {
    wait_for_input_ready()?;
    // SAFETY: init supplies only the i8042 command and data ports.
    unsafe { outb(port, byte) };
    Ok(())
}
