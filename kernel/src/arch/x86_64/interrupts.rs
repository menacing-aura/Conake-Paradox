//! IDT and Rust handlers for the bootstrap CPU.

use core::arch::{asm, global_asm};
use core::fmt::Write;
use core::mem::size_of;

use super::{gdt, halt_forever, pic, pit, ps2};
use crate::{keyboard, serial};

global_asm!(
    include_str!("interrupts.s"),
    timer = const pic::TIMER_VECTOR,
    syscall_vector = const 0x80,
    keyboard = const pic::KEYBOARD_VECTOR,
    master_spurious = const pic::SPURIOUS_MASTER_VECTOR,
    slave_spurious = const pic::SPURIOUS_SLAVE_VECTOR,
    dispatch = sym dispatch,
    options(att_syntax),
);

extern "C" {
    fn paradox_divide_error();
    fn paradox_nmi();
    fn paradox_breakpoint();
    fn paradox_invalid_opcode();
    fn paradox_double_fault();
    fn paradox_invalid_tss();
    fn paradox_segment_not_present();
    fn paradox_stack_fault();
    fn paradox_general_protection();
    fn paradox_page_fault();
    fn paradox_syscall();
    fn paradox_timer_irq();
    fn paradox_keyboard_irq();
    fn paradox_pic_master_spurious();
    fn paradox_pic_slave_spurious();
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Gate {
    offset_low: u16,
    selector: u16,
    ist: u8,
    attributes: u8,
    offset_middle: u16,
    offset_high: u32,
    reserved: u32,
}

const _: () = assert!(size_of::<Gate>() == 16);

impl Gate {
    const MISSING: Self = Self {
        offset_low: 0,
        selector: 0,
        ist: 0,
        attributes: 0,
        offset_middle: 0,
        offset_high: 0,
        reserved: 0,
    };

    fn interrupt(handler: unsafe extern "C" fn(), ist: u8) -> Self {
        let address = handler as usize;
        Self {
            offset_low: address as u16,
            selector: gdt::CODE_SELECTOR,
            ist,
            attributes: 0x8e, // Present, ring 0, 64-bit interrupt gate (clears IF).
            offset_middle: (address >> 16) as u16,
            offset_high: (address >> 32) as u32,
            reserved: 0,
        }
    }

    fn user_interrupt(handler: unsafe extern "C" fn()) -> Self {
        let address = handler as usize;
        Self {
            offset_low: address as u16,
            selector: gdt::CODE_SELECTOR,
            ist: 0,
            attributes: 0xee,
            offset_middle: (address >> 16) as u16,
            offset_high: (address >> 32) as u32,
            reserved: 0,
        }
    }
}

#[repr(C, align(16))]
struct Idt([Gate; 256]);

static mut IDT: Idt = Idt([Gate::MISSING; 256]);

/// Load once on the bootstrap CPU after the kernel GDT, with IF clear.
pub(super) unsafe fn load() {
    let entries: &[(u8, unsafe extern "C" fn(), u8)] = &[
        (0, paradox_divide_error, 0),
        (2, paradox_nmi, 0),
        (3, paradox_breakpoint, 0),
        (6, paradox_invalid_opcode, 0),
        (8, paradox_double_fault, gdt::DOUBLE_FAULT_IST),
        (10, paradox_invalid_tss, 0),
        (11, paradox_segment_not_present, 0),
        (12, paradox_stack_fault, 0),
        (13, paradox_general_protection, 0),
        (14, paradox_page_fault, 0),
        (0x80, paradox_syscall, 0),
        (pic::TIMER_VECTOR, paradox_timer_irq, 0),
        (pic::KEYBOARD_VECTOR, paradox_keyboard_irq, 0),
        (pic::SPURIOUS_MASTER_VECTOR, paradox_pic_master_spurious, 0),
        (pic::SPURIOUS_SLAVE_VECTOR, paradox_pic_slave_spurious, 0),
    ];
    let table = (&raw mut IDT.0).cast::<Gate>();
    for &(vector, handler, ist) in entries {
        table
            .add(usize::from(vector))
            .write(Gate::interrupt(handler, ist));
    }
    let table = (&raw mut IDT.0).cast::<Gate>();
    // SAFETY: IDT is writable during load and 0x80 is the ring-3 syscall gate.
    unsafe {
        table.add(0x80).write(Gate::user_interrupt(paradox_syscall));
    }

    let pointer = gdt::TablePointer::new(&raw const IDT);
    asm!("lidt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags));
}

pub(super) fn test_breakpoint() {
    // SAFETY: the ring-0 #BP gate is installed and returns past INT3.
    unsafe { asm!("int3") };
    serial::write_str("[paradox] breakpoint test: PASS\n");
}

#[cfg(feature = "test-fatal-exception")]
pub(super) fn trigger_test_fault() {
    // SAFETY: selector 0xfff8 is beyond the kernel GDT limit. This raises
    // a genuine #GP with a selector error code and cannot modify DS.
    unsafe { asm!("mov ds, ax", in("ax") 0xfff8_u16, options(nostack, preserves_flags)) };
}

/// Layout established by interrupts.s: ten pushed GPRs, then vector/error,
/// and the hardware interrupt frame.
#[repr(C)]
pub struct InterruptFrame {
    pub rbx: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

impl InterruptFrame {
    pub fn cpl(&self) -> u64 {
        self.cs & 3
    }
}

extern "C" fn dispatch(frame: &mut InterruptFrame) {
    let vector = frame.vector as u8;
    match vector {
        0x80 => crate::syscall::dispatch(frame),
        3 => serial::write_str("[paradox] breakpoint handler entered\n"),
        pic::TIMER_VECTOR => {
            let alive = pit::tick();
            pic::end_of_interrupt(vector);
            if alive {
                serial::write_str("[paradox] timer alive\n");
            }
            // May switch threads; the interrupted thread resumes here later.
            crate::sched::timer_tick();
        }
        pic::KEYBOARD_VECTOR => {
            let scancode = ps2::read_scancode();
            pic::end_of_interrupt(vector);
            if let Some(key) = scancode.and_then(keyboard::decode_scancode) {
                let _ = writeln!(serial::Serial, "[paradox] key: {key}");
            }
            // PDX-008: the same scancode also feeds the console line discipline.
            if let Some(key) = scancode.and_then(|code| CONSOLE_KEYS.lock().feed(code)) {
                crate::console::key(key);
                crate::sched::reschedule_if_idle();
            }
        }
        pic::SPURIOUS_MASTER_VECTOR | pic::SPURIOUS_SLAVE_VECTOR => pic::handle_spurious(vector),
        _ if frame.cpl() == 3 => {
            let fault_address = if vector == 14 {
                let address: u64;
                // SAFETY: reading CR2 in ring 0 is valid for a page fault.
                unsafe {
                    asm!("mov {}, cr2", out(reg) address, options(nomem, nostack, preserves_flags))
                };
                Some(address)
            } else {
                None
            };
            crate::syscall::user_fault(frame, fault_address)
        }
        _ => fatal_exception(frame),
    }
    // Returning to ring 3: a killed process ends here instead.
    if frame.cpl() == 3 {
        crate::process::exit_if_killed();
    }
}

static CONSOLE_KEYS: crate::sync::IrqLock<keyboard::Decoder> =
    crate::sync::IrqLock::new(keyboard::Decoder::new());

fn fatal_exception(frame: &InterruptFrame) -> ! {
    let name = match frame.vector {
        0 => "divide error",
        2 => "non-maskable interrupt",
        6 => "invalid opcode",
        8 => "double fault",
        10 => "invalid TSS",
        11 => "segment not present",
        12 => "stack fault",
        13 => "general protection fault",
        14 => "page fault",
        _ => "unknown",
    };

    let fault_address = if frame.vector == 14 {
        let address: u64;
        // SAFETY: reading CR2 in ring 0 records the page-fault linear address.
        unsafe { asm!("mov {}, cr2", out(reg) address, options(nomem, nostack, preserves_flags)) };
        Some(address)
    } else {
        None
    };

    let _ = write!(
        serial::Serial,
        "[paradox] fatal exception: {name} vector={}",
        frame.vector
    );
    if frame.error != u64::MAX {
        let _ = write!(serial::Serial, " error={:#x}", frame.error);
    }
    let _ = write!(serial::Serial, " rip={:#x}", frame.rip);
    if let Some(address) = fault_address {
        let _ = write!(serial::Serial, " cr2={address:#x}");
    }
    serial::write_str("\n[paradox] fatal exception: halted\n");
    let address = fault_address.unwrap_or(0);
    crate::diag::fatal_screen(
        "FATAL CPU EXCEPTION - Paradox halted",
        format_args!(
            "{name} vec={} err={:#x} rip={:#x} cr2={address:#x}",
            frame.vector,
            if frame.error == u64::MAX {
                0
            } else {
                frame.error
            },
            frame.rip
        ),
    );
    halt_forever()
}
