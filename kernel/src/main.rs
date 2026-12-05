#![no_std]
#![no_main]

extern crate alloc;

mod arch;
mod boot;
mod console;
mod heap;
mod keyboard;
mod memory;
mod process;
mod sched;
mod serial;
mod storage;
mod sync;
mod syscall;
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

    // Memory management runs after the IDT is live so any fault is diagnosed,
    // and before interrupts are enabled.
    match memory::init(magic, info) {
        Ok(summary) => {
            memory::run_selftest();
            let mut line = [0u8; 40];
            let text = format_usable(&mut line, summary.usable);
            vga::write_line(8, text, vga::Color::DarkGray);
        }
        Err(error) => panic!("memory init failed: {error:?}"),
    }

    #[cfg(feature = "test-unmapped-access")]
    memory::selftest::touch_unmapped_scratch();

    // SAFETY: PDX-004 initialized the frame allocator and paging. This is the
    // only caller, on the bootstrap CPU before interrupts or heap users exist.
    unsafe { heap::init() }.unwrap_or_else(|error| panic!("heap init failed: {error:?}"));
    heap::selftest::run();

    #[cfg(feature = "test-heap-oom")]
    heap::selftest::trigger_oom();

    // PDX-008H: retire the bootstrap identity map. From here on the kernel
    // reaches physical memory only through the higher-half direct map.
    if let Err(error) = memory::kspace::harden() {
        panic!("address-space hardening failed: {error:?}");
    }
    memory::kspace::selftest();

    #[cfg(feature = "test-identity-access")]
    memory::kspace::touch_old_identity();

    // The bootstrap context becomes the idle thread. Test threads start
    // running on the first timer tick after interrupts are enabled.
    sched::init();
    spawn_or_panic("sched-test", scheduler_and_process_tests);
    #[cfg(feature = "test-stack-overflow")]
    spawn_or_panic("overflow", sched::selftest::overflow);

    serial::write_str("[paradox] idle: interrupts enabled\n");
    sched::run_idle()
}

fn scheduler_and_process_tests(arg: usize) {
    sched::selftest::run(arg);
    if !cfg!(feature = "test-stack-overflow") {
        process::demo::run();
        storage::init();
        start_userspace();
    }
}

/// PDX-008: after the boot self-tests, hand the screen to the console and
/// start PID 1. Boot flow: memory -> heap -> interrupts -> scheduler ->
/// storage -> process subsystem -> init -> shell.
fn start_userspace() {
    console::init();
    let mut line = [0u8; 64];
    console::kernel_line("CONAKE PARADOX OS");
    console::kernel_line("");
    console::kernel_line("Paradox Kernel v0.0.1 (x86_64)");
    console::kernel_line("Kernel entered successfully.");
    console::kernel_line(format_into(
        &mut line,
        format_args!(
            "Memory initialized: {} MiB usable",
            memory::usable_bytes() >> 20
        ),
    ));
    console::kernel_line("Heap initialized");
    console::kernel_line("Interrupts initialized");
    console::kernel_line("Scheduler initialized");
    console::kernel_line(format_into(
        &mut line,
        format_args!(
            "Userspace initialized ({} programs)",
            process::image::names().count()
        ),
    ));
    console::kernel_line("");
    console::kernel_line("Starting paradox-init...");
    serial::write_str("[paradox] userspace: starting paradox-init\n");
    if let Err(error) = process::start_init() {
        panic!("starting paradox-init failed: errno {error}");
    }
}

/// Final step of a shutdown or reboot requested through init.
pub(crate) fn power_off(kind: u64) -> ! {
    let reboot = kind == paradox_abi::power::REBOOT;
    let _ = writeln!(
        serial::Serial,
        "[paradox] power: {}",
        if reboot { "reboot" } else { "shutdown" }
    );
    console::kernel_line(if reboot {
        "Rebooting..."
    } else {
        "Powering off..."
    });
    arch::x86_64::disable_interrupts_saved();
    if reboot {
        arch::x86_64::power::reboot();
    }
    arch::x86_64::power::shutdown();
    console::kernel_line("System halted.");
    serial::write_str("[paradox] power: halted (no ACPI power-off)\n");
    arch::x86_64::halt_forever()
}

fn format_into<'a>(buffer: &'a mut [u8; 64], args: core::fmt::Arguments<'_>) -> &'a str {
    struct Cursor<'a> {
        buffer: &'a mut [u8],
        len: usize,
    }
    impl Write for Cursor<'_> {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            let end = (self.len + text.len()).min(self.buffer.len());
            let take = end - self.len;
            self.buffer[self.len..end].copy_from_slice(&text.as_bytes()[..take]);
            self.len = end;
            Ok(())
        }
    }
    let mut cursor = Cursor { buffer, len: 0 };
    let _ = cursor.write_fmt(args);
    let len = cursor.len;
    core::str::from_utf8(&buffer[..len]).unwrap_or("")
}

fn spawn_or_panic(name: &'static str, entry: sched::ThreadEntry) {
    if let Err(error) = sched::spawn(name, entry, 0) {
        panic!("spawn {name} failed: {error:?}");
    }
}

/// "Memory: N MiB usable" without a heap.
fn format_usable(buffer: &mut [u8; 40], usable: u64) -> &str {
    struct Cursor<'a> {
        buffer: &'a mut [u8],
        len: usize,
    }
    impl Write for Cursor<'_> {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            let end = self.len + text.len();
            let slot = self.buffer.get_mut(self.len..end).ok_or(core::fmt::Error)?;
            slot.copy_from_slice(text.as_bytes());
            self.len = end;
            Ok(())
        }
    }
    let mut cursor = Cursor { buffer, len: 0 };
    let _ = write!(cursor, "Memory: {} MiB usable.", usable >> 20);
    let len = cursor.len;
    core::str::from_utf8(&buffer[..len]).unwrap_or("Memory: online.")
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    vga::write_line(24, "KERNEL PANIC", vga::Color::LightRed);
    let _ = writeln!(serial::Serial, "[paradox] KERNEL PANIC: {}", info);
    arch::x86_64::halt_forever()
}
