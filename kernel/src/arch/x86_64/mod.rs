//! x86_64-specific code: the Multiboot2 boot trampoline and port I/O.

pub mod port;

// The 32-bit -> 64-bit entry trampoline. See boot.s for details.
core::arch::global_asm!(include_str!("boot.s"), options(att_syntax));

extern "C" {
    static paradox_mb2_magic: u32;
    static paradox_mb2_info: u32;
}

/// Multiboot2 magic value and boot-information physical address as handed
/// over by the bootloader (saved by the trampoline before entering Rust).
pub fn multiboot2_handoff() -> (u32, u32) {
    // SAFETY: both statics are written once by the boot trampoline before
    // `_start()` runs and are never written again.
    unsafe {
        (
            core::ptr::read_volatile(&raw const paradox_mb2_magic),
            core::ptr::read_volatile(&raw const paradox_mb2_info),
        )
    }
}

/// Disable interrupts and halt the CPU forever.
pub fn halt_forever() -> ! {
    loop {
        // SAFETY: `cli; hlt` only stops this CPU; no memory is touched.
        unsafe { core::arch::asm!("cli", "hlt", options(nomem, nostack)) };
    }
}
