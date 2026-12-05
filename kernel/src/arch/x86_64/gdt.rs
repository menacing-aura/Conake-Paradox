//! Kernel segment descriptors and task-state stacks for the bootstrap CPU.

use core::arch::asm;
use core::mem::size_of;

pub(super) const CODE_SELECTOR: u16 = 0x08;
pub(super) const DOUBLE_FAULT_IST: u8 = 1;
const DATA_SELECTOR: u16 = 0x10;
const TSS_SELECTOR: u16 = 0x18;
const STACK_SIZE: usize = 16 * 1024;

#[repr(C, packed)]
pub(super) struct TablePointer {
    limit: u16,
    base: u64,
}

impl TablePointer {
    pub(super) fn new<T>(table: *const T) -> Self {
        Self {
            limit: (size_of::<T>() - 1) as u16,
            base: table as u64,
        }
    }
}

// The CPU's 64-bit TSS places RSP0 at byte 4 and IST1 at byte 36.
#[repr(C, packed(4))]
struct TaskStateSegment {
    reserved0: u32,
    rsp: [u64; 3],
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    io_map_base: u16,
}

const _: () = assert!(size_of::<TaskStateSegment>() == 104);
const _: () = assert!(core::mem::offset_of!(TaskStateSegment, ist) == 36);

#[repr(align(16))]
struct Stack([u8; STACK_SIZE]);

static mut PRIVILEGE_STACK: Stack = Stack([0; STACK_SIZE]);
static mut DOUBLE_FAULT_STACK: Stack = Stack([0; STACK_SIZE]);
static mut TSS: TaskStateSegment = TaskStateSegment {
    reserved0: 0,
    rsp: [0; 3],
    reserved1: 0,
    ist: [0; 7],
    reserved2: 0,
    reserved3: 0,
    // Past the descriptor limit, so there is no I/O permission bitmap.
    io_map_base: size_of::<TaskStateSegment>() as u16,
};

// Null, ring-0 long-mode code, ring-0 data, then the two-slot TSS descriptor.
// The CPU sets the TSS descriptor's busy bit during LTR, so the GDT is writable.
static mut GDT: [u64; 5] = [0, 0x00af_9b00_0000_ffff, 0x00cf_9300_0000_ffff, 0, 0];

/// Load once on the bootstrap CPU, with maskable interrupts disabled.
pub(super) unsafe fn load() {
    let rsp0 = (&raw mut PRIVILEGE_STACK.0).cast::<u8>().add(STACK_SIZE) as u64;
    let ist1 = (&raw mut DOUBLE_FAULT_STACK.0).cast::<u8>().add(STACK_SIZE) as u64;
    TSS.rsp = [rsp0, 0, 0];
    TSS.ist = [ist1, 0, 0, 0, 0, 0, 0];

    let base = (&raw const TSS) as u64;
    let limit = size_of::<TaskStateSegment>() as u64 - 1;
    GDT[3] = limit
        | ((base & 0x00ff_ffff) << 16)
        | (0x89 << 40) // Present, ring-0 available 64-bit TSS.
        | ((base & 0xff00_0000) << 32);
    GDT[4] = base >> 32;

    let pointer = TablePointer::new(&raw const GDT);
    // The far return refreshes CS using the new GDT. LTR activates RSP0 and IST1.
    asm!(
        "lgdt [{pointer}]",
        "push {code}",
        "lea rax, [rip + 2f]",
        "push rax",
        "retfq",
        "2:",
        "mov ax, {data}",
        "mov ds, ax",
        "mov es, ax",
        "mov ss, ax",
        "mov ax, {tss}",
        "ltr ax",
        pointer = in(reg) &pointer,
        code = const CODE_SELECTOR,
        data = const DATA_SELECTOR,
        tss = const TSS_SELECTOR,
        out("rax") _,
    );
}
