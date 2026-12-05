//! libparadox: the initial Paradox userspace runtime (PDX-008).
//!
//! No `std`. Provides the process entry point, syscall wrappers for ABI v2,
//! console I/O with `print!`/`println!`, a `brk`-backed global allocator so
//! programs can use `Box`, `Vec` and `String`, argument access, and a panic
//! handler that reports and exits with status 101.

#![no_std]

extern crate alloc;

pub mod alloc_impl;
pub mod io;
pub mod process;
pub mod sys;
pub mod time;

pub use paradox_abi as abi;

/// Define the program's entry: `entry!(main)` with `fn main() -> i32`.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[no_mangle]
        extern "C" fn paradox_main() -> i32 {
            $main()
        }
    };
}

core::arch::global_asm!(
    r#"
    .section .text.entry, "ax"
    .global _start
_start:
    and rsp, -16
    call {start}
    ud2
    "#,
    start = sym start,
);

extern "C" {
    fn paradox_main() -> i32;
}

extern "C" fn start() -> ! {
    // SAFETY: every program defines paradox_main through `entry!`.
    let status = unsafe { paradox_main() };
    io::flush();
    sys::exit(status.clamp(0, 255) as u8)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    io::flush();
    eprintln!("panic: {}", info);
    sys::exit(101)
}

/// Arguments passed by the parent, argv[0] being the program name.
pub fn args() -> impl Iterator<Item = &'static str> {
    let base = abi::layout::ARGS_BASE as *const u8;
    // SAFETY: the kernel maps a read-only args page at ARGS_BASE for every
    // registry program: a u64 length followed by NUL-separated UTF-8.
    let bytes: &'static [u8] = unsafe {
        let len = (base as *const u64).read() as usize;
        core::slice::from_raw_parts(base.add(8), len.min(4088))
    };
    bytes
        .split(|&byte| byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| core::str::from_utf8(part).unwrap_or("?"))
}
