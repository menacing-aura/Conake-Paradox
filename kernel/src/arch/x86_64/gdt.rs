//! Kernel segment descriptors and task-state stacks for the bootstrap CPU.

use core::arch::asm;
use core::mem::size_of;

pub(super) const CODE_SELECTOR: u16 = 0x08;
pub(super) const DOUBLE_FAULT_IST: u8 = 1;
pub(super) const USER_CODE_SELECTOR: u16 = 0x2b;
pub(super) const USER_DATA_SELECTOR: u16 = 0x33;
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

// Null, kernel code/data, two-slot TSS descriptor, then user code/data.
// The CPU sets the TSS descriptor's busy bit during LTR, so the GDT is writable.
static mut GDT: [u64; 7] = [
    0,
    0x00af_9b00_0000_ffff,
    0x00cf_9300_0000_ffff,
    0,
    0,
    0x00af_fb00_0000_ffff,
    0x00cf_f300_0000_ffff,
];

/// Set the ring-0 entry stack for the incoming user thread. Kernel threads
/// keep the bootstrap privilege stack as a fallback.
///
/// # Safety
/// Call on the bootstrap CPU with interrupts disabled. Any supplied stack
/// must have a 16-byte-aligned top and stay mapped through the user entry.
pub(super) unsafe fn set_rsp0(top: Option<u64>) {
    let top = top.unwrap_or_else(|| {
        // SAFETY: the pointer stays within the reserved bootstrap stack.
        unsafe { (&raw mut PRIVILEGE_STACK.0).cast::<u8>().add(STACK_SIZE) as u64 }
    });
    // SAFETY: the TSS RSP array starts at byte 4 and is only 4-byte aligned.
    // This CPU is in ring 0 with IF clear and cannot consume RSP0 here.
    unsafe { (&raw mut TSS.rsp).cast::<u64>().write_unaligned(top) };
}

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
