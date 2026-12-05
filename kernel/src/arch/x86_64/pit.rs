//! 8254-compatible PIT channel 0, connected to IRQ0 on the reference PC.

use core::sync::atomic::{AtomicU64, Ordering};

use super::port::outb;

const COMMAND: u16 = 0x43;
const CHANNEL_0: u16 = 0x40;
const RATE_GENERATOR_LO_HI: u8 = 0x34;
const INPUT_HZ: u32 = 1_193_182;
const TICK_HZ: u32 = 100;
const DIVISOR: u16 = INPUT_HZ.div_ceil(TICK_HZ) as u16;
const PROOF_TICK: u64 = 10;

static TICKS: AtomicU64 = AtomicU64::new(0);

/// Start a roughly 100 Hz periodic interrupt while IRQ0 is still masked.
pub(super) fn init() {
    let [low, high] = DIVISOR.to_le_bytes();
    // SAFETY: this driver owns the PIT command and channel 0 data ports.
    unsafe {
        outb(COMMAND, RATE_GENERATOR_LO_HI);
        outb(CHANNEL_0, low);
        outb(CHANNEL_0, high);
    }
}

/// Count one IRQ, returning true only on the tenth tick.
pub(super) fn tick() -> bool {
    // Stop increasing at u64::MAX so the counter never rolls back to zero.
    TICKS.try_update(Ordering::Relaxed, Ordering::Relaxed, |ticks| {
        ticks.checked_add(1)
    }) == Ok(PROOF_TICK - 1)
}
