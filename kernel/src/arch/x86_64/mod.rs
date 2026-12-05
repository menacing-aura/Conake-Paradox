//! x86_64 boot handoff and bootstrap CPU setup.

mod gdt;
mod interrupts;
mod pic;
mod pit;
pub mod port;
mod ps2;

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

/// Initialize the bootstrap CPU and the QEMU PC interrupt devices.
///
/// # Safety
/// Call once on the bootstrap CPU with interrupts disabled and COM1 ready.
pub unsafe fn init_interrupts() {
    // The kernel GDT supplies the IDT's code selector.
    unsafe {
        gdt::load();
        interrupts::load();
    }
    crate::serial::write_str("[paradox] IDT loaded\n");
    interrupts::test_breakpoint();

    #[cfg(feature = "test-fatal-exception")]
    interrupts::trigger_test_fault();

    pic::init();
    pit::init();
    if let Err(error) = ps2::init() {
        panic!("PS/2 initialization failed: {error}");
    }
    pic::enable_timer_and_keyboard();
    crate::serial::write_str("[paradox] interrupts initialized\n");
}

/// Enable maskable interrupts and wait for them on the bootstrap CPU.
///
/// # Safety
/// The IDT and interrupt devices must be initialized on this CPU.
pub unsafe fn idle() -> ! {
    // STI defers delivery until after the first HLT. IRETQ resumes the loop.
    unsafe { core::arch::asm!("sti", "2:", "hlt", "jmp 2b", options(noreturn)) };
}

/// Disable interrupts and halt the CPU forever.
pub fn halt_forever() -> ! {
    loop {
        // SAFETY: `cli; hlt` only stops this CPU; no memory is touched.
        unsafe { core::arch::asm!("cli", "hlt", options(nomem, nostack)) };
    }
}
