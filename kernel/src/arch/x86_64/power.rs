//! Power-off and reset (PDX-008 groundwork). QEMU-specific for now: no ACPI
//! table parsing yet, so shutdown writes SLP_EN to the PM1a control ports
//! QEMU's PIIX4 (0x604) and older Bochs/QEMU (0xB004) use. Real hardware
//! needs FADT/DSDT parsing (planned with the device manager / UEFI work).

use super::port::{inb, outb, outw};

/// Power off, or return if no known mechanism worked (the caller halts).
/// The emulated PM1a ports are only written under QEMU/KVM: on real
/// hardware those I/O ports may belong to other devices (PDX-008H).
pub fn shutdown() {
    if super::platform::detect() != super::platform::Platform::Qemu {
        return;
    }
    // SAFETY: final shutdown path with interrupts disabled; these ports are
    // the emulated ACPI PM1a control registers on the reference machine.
    unsafe {
        outw(0x604, 0x2000);
        outw(0xb004, 0x2000);
    }
}

/// Reset through the 8042 controller, then by forcing a triple fault.
pub fn reboot() -> ! {
    // SAFETY: final reset path with interrupts disabled.
    unsafe {
        for _ in 0..100_000 {
            if inb(0x64) & 0x02 == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        outb(0x64, 0xfe);
        // Fallback: an empty IDT turns the next exception into a triple fault.
        let empty: [u8; 10] = [0; 10];
        core::arch::asm!("lidt [{}]", "int3", in(reg) &empty, options(nostack));
    }
    super::halt_forever()
}
