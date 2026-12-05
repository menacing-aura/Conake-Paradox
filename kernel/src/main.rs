#![no_std]
#![no_main]

mod arch;
mod keyboard;
mod serial;
mod vga;

use core::fmt::Write;
use core::panic::PanicInfo;

/// Rust kernel entry point. Called by the Multiboot2 trampoline in
/// `arch/x86_64/boot.s` once the CPU is in 64-bit long mode.
#[no_mangle]
pub extern "C" fn _start() -> ! {
    serial::init();
    serial::write_str("[paradox] _start() reached: Paradox Kernel v0.0.1 (x86_64 long mode)\n");

    let (magic, info) = arch::x86_64::multiboot2_handoff();
    let _ = writeln!(
        serial::Serial,
        "[paradox] multiboot2 magic={:#010x} info={:#010x}",
        magic,
        info
    );

    vga::clear_screen();
    vga::write_line(0, "CONAKE PARADOX OS", vga::Color::Cyan);
    vga::write_line(2, "Paradox Kernel v0.0.1", vga::Color::LightGray);
    vga::write_line(4, "Kernel entered successfully.", vga::Color::LightGreen);
    vga::write_line(6, "Interrupt diagnostics on COM1.", vga::Color::DarkGray);
    serial::write_str("[paradox] VGA text output written\n");

    // SAFETY: the trampoline enters once with interrupts disabled on the
    // bootstrap CPU. COM1 is ready.
    unsafe { arch::x86_64::init_interrupts() };
    serial::write_str("[paradox] idle: interrupts enabled\n");
    // SAFETY: the IDT and interrupt devices are now initialized.
    unsafe { arch::x86_64::idle() }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    vga::write_line(24, "KERNEL PANIC", vga::Color::LightRed);
    let _ = writeln!(serial::Serial, "[paradox] KERNEL PANIC: {}", info);
    arch::x86_64::halt_forever()
}
