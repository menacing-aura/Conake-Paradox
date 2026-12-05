//! Legacy 8259 interrupt controller for the QEMU PC reference machine.

use super::port::{inb, outb};

const MASTER_COMMAND: u16 = 0x20;
const MASTER_DATA: u16 = 0x21;
const SLAVE_COMMAND: u16 = 0xa0;
const SLAVE_DATA: u16 = 0xa1;
const IO_DELAY: u16 = 0x80;

const MASTER_BASE: u8 = 0x20;
const SLAVE_BASE: u8 = 0x28;
const TIMER_IRQ: u8 = 0;
const KEYBOARD_IRQ: u8 = 1;
const CASCADE_IRQ: u8 = 2;
const LAST_IRQ: u8 = 7;

const INIT_WITH_ICW4: u8 = 0x11;
const MODE_8086: u8 = 0x01;
const READ_ISR: u8 = 0x0b;
const SPECIFIC_EOI: u8 = 0x60;

pub(super) const TIMER_VECTOR: u8 = MASTER_BASE + TIMER_IRQ;
pub(super) const KEYBOARD_VECTOR: u8 = MASTER_BASE + KEYBOARD_IRQ;
pub(super) const SPURIOUS_MASTER_VECTOR: u8 = MASTER_BASE + LAST_IRQ;
pub(super) const SPURIOUS_SLAVE_VECTOR: u8 = SLAVE_BASE + LAST_IRQ;

/// Remap both PICs with CPU interrupts disabled, leaving every IRQ masked.
pub(super) fn init() {
    init_write(MASTER_DATA, u8::MAX);
    init_write(SLAVE_DATA, u8::MAX);

    init_write(MASTER_COMMAND, INIT_WITH_ICW4);
    init_write(SLAVE_COMMAND, INIT_WITH_ICW4);
    init_write(MASTER_DATA, MASTER_BASE);
    init_write(SLAVE_DATA, SLAVE_BASE);
    init_write(MASTER_DATA, 1 << CASCADE_IRQ);
    init_write(SLAVE_DATA, CASCADE_IRQ);
    init_write(MASTER_DATA, MODE_8086);
    init_write(SLAVE_DATA, MODE_8086);

    init_write(MASTER_DATA, u8::MAX);
    init_write(SLAVE_DATA, u8::MAX);
}

fn init_write(port: u16, value: u8) {
    // SAFETY: init supplies only the PIC ports. Port 0x80 provides the
    // conventional PC I/O delay between initialization writes.
    unsafe {
        outb(port, value);
        outb(IO_DELAY, 0);
    }
}

/// Unmask IRQ0 and IRQ1 after installing their handlers and configuring devices.
pub(super) fn enable_timer_and_keyboard() {
    // SAFETY: the master data port belongs to this driver. Its slave cascade
    // and all other IRQs remain masked.
    unsafe { outb(MASTER_DATA, !((1 << TIMER_IRQ) | (1 << KEYBOARD_IRQ))) };
}

/// Acknowledge a real interrupt from one of the remapped PIC vectors.
pub(super) fn end_of_interrupt(vector: u8) {
    if vector >= SLAVE_BASE {
        acknowledge(SLAVE_COMMAND, vector - SLAVE_BASE);
        acknowledge(MASTER_COMMAND, CASCADE_IRQ);
    } else {
        acknowledge(MASTER_COMMAND, vector - MASTER_BASE);
    }
}

pub(super) fn handle_spurious(vector: u8) {
    let command = match vector {
        SPURIOUS_MASTER_VECTOR => MASTER_COMMAND,
        SPURIOUS_SLAVE_VECTOR => SLAVE_COMMAND,
        _ => return,
    };
    // SAFETY: command identifies one PIC. An accepted IRQ7 or IRQ15 sets
    // bit 7 of that PIC's in-service register.
    let in_service = unsafe {
        outb(command, READ_ISR);
        inb(command) & (1 << LAST_IRQ) != 0
    };
    if in_service {
        end_of_interrupt(vector);
    } else if command == SLAVE_COMMAND {
        // The slave did not accept the IRQ, but the master accepted IRQ2.
        acknowledge(MASTER_COMMAND, CASCADE_IRQ);
    }
}

fn acknowledge(command: u16, irq: u8) {
    // SAFETY: callers supply a PIC command port and an IRQ on that PIC.
    unsafe { outb(command, SPECIFIC_EOI | irq) };
}
