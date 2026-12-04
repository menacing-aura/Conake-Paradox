#![no_std]
#![no_main]

mod vga;

use core::panic::PanicInfo;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    vga::clear_screen();
    vga::write_line(0, "CONAKE PARADOX OS", vga::Color::Cyan);
    vga::write_line(2, "Paradox Kernel v0.0.1", vga::Color::LightGray);
    vga::write_line(4, "Kernel entered successfully.", vga::Color::LightGreen);
    vga::write_line(6, "Next: boot protocol, interrupts, memory.", vga::Color::DarkGray);

    halt_forever()
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    vga::write_line(24, "KERNEL PANIC", vga::Color::LightRed);
    halt_forever()
}

fn halt_forever() -> ! {
    loop {
        core::hint::spin_loop();
    }
}
