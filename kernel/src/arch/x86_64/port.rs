//! Minimal x86 I/O port access.

/// Write one byte to an I/O port.
///
/// # Safety
/// Writing to an arbitrary port can reconfigure hardware; callers must only
/// target ports they own.
pub unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
}

/// Read one byte from an I/O port.
///
/// # Safety
/// Reading some ports has side effects; callers must only target ports they own.
pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    core::arch::asm!("in al, dx", out("al") value, in("dx") port, options(nomem, nostack, preserves_flags));
    value
}

/// Write one 16-bit word to an I/O port.
///
/// # Safety
/// As for [`outb`].
pub unsafe fn outw(port: u16, value: u16) {
    core::arch::asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack, preserves_flags));
}
