//! x86_64 boot handoff and bootstrap CPU setup.

pub(crate) mod ata;
pub mod context;
pub mod cpu;
mod gdt;
mod interrupts;
pub mod paging;
mod pic;
mod pit;
pub mod platform;
pub mod port;
pub mod power;
mod ps2;
pub mod tlb;

pub use interrupts::InterruptFrame;

// The 32-bit -> 64-bit entry trampoline. See boot.s for details.
core::arch::global_asm!(include_str!("boot.s"), options(att_syntax));

extern "C" {
    static paradox_mb2_magic: u32;
    static paradox_mb2_info: u32;
    static __paradox_kernel_start: u8;
    static __paradox_kernel_end: u8;
    static paradox_boot_page_tables_start: u8;
    static paradox_boot_page_tables_end: u8;
    static paradox_boot_stack_bottom: u8;
    static paradox_boot_stack_top: u8;
    static __paradox_text_start: u8;
    static __paradox_rodata_start: u8;
    static __paradox_writable_start: u8;
}

/// Base of the kernel's link window (PDX-008HH): kernel virtual address =
/// physical address + `KERNEL_VMA` for everything except the low `.boot`
/// trampoline. The top 2 GiB (P4 slot 511, P3 slots 510-511), x86_64
/// kernel code model.
pub const KERNEL_VMA: u64 = 0xffff_ffff_8000_0000;

/// Physical address of a higher-half kernel symbol.
pub const fn kernel_phys(virt: u64) -> u64 {
    virt - KERNEL_VMA
}

/// Physical ranges of the loaded kernel and its bootstrap state (loaded at
/// 1 MiB). All fields are physical addresses except `entry`, which is
/// `_start`'s higher-half virtual address. The kernel's virtual address for
/// a physical image address `p` is `p + KERNEL_VMA`.
#[derive(Clone, Copy, Debug)]
pub struct KernelLayout {
    pub image: (u64, u64),
    pub boot_page_tables: (u64, u64),
    pub boot_stack: (u64, u64),
    /// Page-aligned section starts (linker.ld): boot header/trampoline,
    /// text, rodata, then data+bss until the image end.
    pub text_start: u64,
    pub rodata_start: u64,
    pub writable_start: u64,
    pub entry: u64,
}

pub fn kernel_layout() -> KernelLayout {
    KernelLayout {
        // `__paradox_kernel_start` is in the low `.boot` section: physical.
        image: (
            (&raw const __paradox_kernel_start) as u64,
            kernel_phys((&raw const __paradox_kernel_end) as u64),
        ),
        boot_page_tables: (
            kernel_phys((&raw const paradox_boot_page_tables_start) as u64),
            kernel_phys((&raw const paradox_boot_page_tables_end) as u64),
        ),
        boot_stack: (
            kernel_phys((&raw const paradox_boot_stack_bottom) as u64),
            kernel_phys((&raw const paradox_boot_stack_top) as u64),
        ),
        text_start: kernel_phys((&raw const __paradox_text_start) as u64),
        rodata_start: kernel_phys((&raw const __paradox_rodata_start) as u64),
        writable_start: kernel_phys((&raw const __paradox_writable_start) as u64),
        entry: crate::_start as *const () as u64,
    }
}

/// CPUID leaf `leaf`, subleaf 0: (eax, ebx, ecx, edx).
pub fn cpuid(leaf: u32) -> (u32, u32, u32, u32) {
    let result = core::arch::x86_64::__cpuid_count(leaf, 0);
    (result.eax, result.ebx, result.ecx, result.edx)
}

/// Disable maskable interrupts and report whether they were enabled.
pub fn disable_interrupts_saved() -> bool {
    let flags: u64;
    // SAFETY: reads RFLAGS and clears IF on this CPU only.
    unsafe { core::arch::asm!("pushfq", "pop {}", "cli", out(reg) flags, options(nomem)) };
    flags & (1 << 9) != 0
}

/// Re-enable maskable interrupts if `enabled` (pairs with the above).
pub fn restore_interrupts(enabled: bool) {
    if enabled {
        // SAFETY: restores the interrupt state saved by `disable_interrupts_saved`.
        unsafe { core::arch::asm!("sti", options(nomem, nostack)) };
    }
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

static PS2_OK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// False when the PS/2 controller did not initialize (no keyboard input).
pub fn ps2_ok() -> bool {
    PS2_OK.load(core::sync::atomic::Ordering::Relaxed)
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
    // PDX-008H: a machine without a working i8042 (USB-only, no legacy
    // emulation) still boots to the shell so the checkpoint can record it.
    if let Err(error) = ps2::init() {
        PS2_OK.store(false, core::sync::atomic::Ordering::Relaxed);
        let _ = core::fmt::Write::write_fmt(
            &mut crate::serial::Serial,
            format_args!(
                "[paradox] PS/2 initialization failed: {error}; continuing without keyboard\n"
            ),
        );
    }
    pic::enable_timer_and_keyboard();
    crate::serial::write_str("[paradox] interrupts initialized\n");
}

/// Set RSP0 in the TSS for the incoming thread.
///
/// # Safety
/// Call on the bootstrap CPU while interrupts are disabled. `top`, when
/// supplied, must point to the top of that thread's mapped kernel stack.
pub unsafe fn set_rsp0(top: Option<u64>) {
    // SAFETY: the caller provides a valid mapped kernel stack or None for idle.
    unsafe { gdt::set_rsp0(top) };
}

/// Switch to the stack ending at `top` and call `entry` there; never returns.
/// Used once to move the idle thread off the bootstrap stack (PDX-008H).
///
/// # Safety
/// `top` must be the 16-byte-aligned top of a mapped, writable, unused
/// kernel stack that stays alive forever; nothing on the old stack may be
/// referenced afterwards.
pub unsafe fn switch_stack_and_call(top: u64, entry: extern "C" fn() -> !) -> ! {
    unsafe {
        core::arch::asm!(
            "mov rsp, {top}",
            "xor ebp, ebp",
            "call {entry}",
            "ud2",
            top = in(reg) top,
            entry = in(reg) entry,
            options(noreturn)
        )
    }
}

/// Enable maskable interrupts and halt until the next one arrives.
/// STI's one-instruction shadow makes `sti; hlt` free of lost wakeups.
pub fn wait_for_interrupt() {
    // SAFETY: only enables interrupts on this CPU and halts until one is taken.
    unsafe { core::arch::asm!("sti", "hlt", options(nomem, nostack)) };
}

/// Disable interrupts and halt the CPU forever.
pub fn halt_forever() -> ! {
    loop {
        // SAFETY: `cli; hlt` only stops this CPU; no memory is touched.
        unsafe { core::arch::asm!("cli", "hlt", options(nomem, nostack)) };
    }
}
