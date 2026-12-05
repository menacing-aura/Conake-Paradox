//! utest: userspace test utility for PDX-008.
//!
//!   utest exit N        exit with status N
//!   utest crash         dereference a null pointer (crash report test)
//!   utest panic         userspace panic (exits with status 101)
//!   utest spin          spin forever (Ctrl+C / kill / preemption tests)
//!   utest isolation     two concurrent processes, same VA, private data
//!   utest attack        malicious actions, each in its own child
//!   utest spawnloop N   launch `hello` N times; frames must return to baseline
//!   utest diskinfo      check metadata output, invalid indices and user buffers
//!   utest do KIND       perform one malicious action (used by `attack`)

#![no_std]
#![no_main]

use core::arch::asm;
use core::ptr;

use libparadox::abi::{errno, exit_kind, nr, power, StorageInfo};
use libparadox::process::{self, Command};
use libparadox::{eprintln, println, sys};

libparadox::entry!(main);

static mut SHARED_VA: u64 = 0;

fn parse(text: Option<&str>, default: u64) -> u64 {
    text.and_then(|t| t.parse().ok()).unwrap_or(default)
}

fn main() -> i32 {
    let mut args = libparadox::args().skip(1);
    match args.next() {
        Some("exit") => parse(args.next(), 0) as i32,
        Some("crash") => {
            // SAFETY: deliberately invalid; the kernel must contain the fault.
            unsafe { ptr::read_volatile(ptr::null::<u64>()) as i32 }
        }
        Some("panic") => panic!("utest panic requested"),
        Some("spin") => loop {
            core::hint::spin_loop();
        },
        Some("isolation") => isolation(),
        Some("isolate") => isolate(parse(args.next(), 0)),
        Some("attack") => attack(),
        Some("spawnloop") => spawnloop(parse(args.next(), 10)),
        Some("diskinfo") => diskinfo(),
        Some("do") => action(args.next().unwrap_or("")),
        _ => {
            eprintln!("usage: utest exit N|crash|panic|spin|isolation|attack|spawnloop N|diskinfo");
            2
        }
    }
}

fn isolate(value: u64) -> i32 {
    let address = &raw mut SHARED_VA;
    // SAFETY: single-threaded process writing its own static.
    unsafe { address.write_volatile(value) };
    for _ in 0..5 {
        let _ = sys::sleep_ms(10);
        sys::yield_now();
    }
    // SAFETY: as above.
    let seen = unsafe { address.read_volatile() };
    let (pid, _) = sys::ids();
    println!(
        "utest: pid {pid} wrote {value:#x} at {:#x}, read back {seen:#x}",
        address as u64
    );
    if seen == value {
        0
    } else {
        1
    }
}

fn isolation() -> i32 {
    let mut pids = [0u64; 2];
    for (index, value) in ["4141414141414141", "4242424242424242"].iter().enumerate() {
        let mut command = Command::new("utest");
        let _ = command.arg("isolate");
        let decimal = u64::from_str_radix(value, 16).unwrap_or(0);
        let mut digits = [0u8; 20];
        let text = format_u64(decimal, &mut digits);
        let _ = command.arg(text);
        pids[index] = command.spawn().unwrap_or(0);
    }
    let mut failures = 0;
    for pid in pids {
        match process::wait(pid) {
            Ok(info) if info.kind == exit_kind::EXITED && info.status == 0 => {}
            _ => failures += 1,
        }
    }
    let ok = failures == 0 && pids.iter().all(|&pid| pid != 0);
    println!(
        "utest isolation: same VA, separate memory: {}",
        if ok { "PASS" } else { "FAIL" }
    );
    if ok {
        0
    } else {
        1
    }
}

fn format_u64(mut value: u64, buffer: &mut [u8; 20]) -> &str {
    let mut at = buffer.len();
    loop {
        at -= 1;
        buffer[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    core::str::from_utf8(&buffer[at..]).unwrap_or("0")
}

/// Expected outcome of one malicious action.
enum Expect {
    Crash(u64),
    Status(u64),
}

fn attack() -> i32 {
    let cases: [(&str, &str, Expect); 17] = [
        (
            "kernel-read",
            "read kernel image 0xffffffff80100000",
            Expect::Crash(14),
        ),
        (
            "old-image",
            "read the old low kernel image 0x100000",
            Expect::Crash(14),
        ),
        (
            "kernel-write",
            "write kernel heap 0xffffd00000000000",
            Expect::Crash(14),
        ),
        (
            "exec-stack",
            "execute from the user stack",
            Expect::Crash(14),
        ),
        ("exec-heap", "execute from the user heap", Expect::Crash(14)),
        ("write-code", "write to own code page", Expect::Crash(14)),
        ("io-port", "read keyboard port 0x60", Expect::Crash(13)),
        ("cli", "disable interrupts", Expect::Crash(13)),
        ("bad-syscall", "invalid syscall number", Expect::Status(0)),
        (
            "bad-pointer",
            "syscalls with kernel/unmapped pointers",
            Expect::Status(0),
        ),
        ("power", "unprivileged shutdown", Expect::Status(0)),
        ("heap-limit", "grow heap past the limit", Expect::Status(0)),
        ("spawn-bomb", "exceed the process limit", Expect::Status(0)),
        ("crash", "null dereference", Expect::Crash(14)),
        (
            "direct-map",
            "read the kernel direct map 0xffff800000100000",
            Expect::Crash(14),
        ),
        (
            "old-identity",
            "read retired identity address 0x30000000",
            Expect::Crash(14),
        ),
        (
            "mmio",
            "read the kernel's VGA MMIO mapping 0xffffc00040000000",
            Expect::Crash(14),
        ),
    ];
    let mut failures = 0;
    for (kind, what, expect) in cases {
        let mut command = Command::new("utest");
        let _ = command.arg("do");
        let _ = command.arg(kind);
        let outcome = command.spawn().and_then(process::wait);
        let pass = match (&outcome, &expect) {
            (Ok(info), Expect::Crash(vector)) => {
                info.kind == exit_kind::CRASHED && info.vector == *vector
            }
            (Ok(info), Expect::Status(status)) => {
                info.kind == exit_kind::EXITED && info.status == *status
            }
            _ => false,
        };
        if !pass {
            failures += 1;
        }
        match outcome {
            Ok(info) => println!(
                "utest attack: {kind:<12} {what}: {} -> {}",
                if pass { "PASS" } else { "FAIL" },
                process::describe(&info)
            ),
            Err(error) => println!(
                "utest attack: {kind:<12} spawn failed: {}",
                errno::name(error)
            ),
        }
    }
    println!(
        "utest attack: {}",
        if failures == 0 { "PASS" } else { "FAIL" }
    );
    if failures == 0 {
        0
    } else {
        1
    }
}

fn action(kind: &str) -> i32 {
    // SAFETY (all arms): these are deliberate violations the kernel must
    // turn into a contained process crash or an error return.
    unsafe {
        match kind {
            "kernel-read" => ptr::read_volatile(0xffff_ffff_8010_0000u64 as *const u64) as i32,
            "old-image" => ptr::read_volatile(0x10_0000 as *const u64) as i32,
            "kernel-write" => {
                ptr::write_volatile(0xffff_d000_0000_0000u64 as *mut u64, 1);
                0
            }
            "exec-stack" => {
                let code = [0xc3u8; 16];
                let function: extern "C" fn() = core::mem::transmute(code.as_ptr());
                function();
                0
            }
            "exec-heap" => {
                let code = alloc_code();
                let function: extern "C" fn() = core::mem::transmute(code);
                function();
                0
            }
            "write-code" => {
                ptr::write_volatile(main as *const () as *mut u8, 0x90);
                0
            }
            "io-port" => {
                let value: u8;
                asm!("in al, 0x60", out("al") value, options(nomem, nostack));
                value as i32
            }
            "cli" => {
                asm!("cli", options(nomem, nostack));
                0
            }
            "bad-syscall" => expect_error(sys::raw(nr::COUNT + 100, 0, 0, 0), errno::ENOSYS),
            "bad-pointer" => bad_pointers(),
            "power" => expect_error(sys::raw(nr::POWER, power::SHUTDOWN, 0, 0), errno::EPERM),
            "heap-limit" => {
                let limit = libparadox::abi::layout::HEAP_BASE
                    + (libparadox::abi::limits::MAX_HEAP_PAGES + 1) * 4096;
                expect_error(sys::raw(nr::BRK, limit, 0, 0), errno::ENOMEM)
            }
            "spawn-bomb" => spawn_bomb(),
            "crash" => ptr::read_volatile(ptr::null::<u64>()) as i32,
            "direct-map" => ptr::read_volatile(0xffff_8000_0010_0000u64 as *const u64) as i32,
            "old-identity" => ptr::read_volatile(0x3000_0000 as *const u64) as i32,
            "mmio" => ptr::read_volatile(0xffff_c000_4000_0000u64 as *const u64) as i32,
            _ => 2,
        }
    }
}

fn alloc_code() -> *const u8 {
    extern crate alloc;
    let block = alloc::vec![0xc3u8; 64];
    alloc::boxed::Box::leak(block.into_boxed_slice()).as_ptr()
}

fn expect_error(result: i64, errno: i64) -> i32 {
    if result == -errno {
        0
    } else {
        1
    }
}

fn diskinfo() -> i32 {
    let first = sys::storage_info(0);
    let permissions_ok = match first {
        Ok(info) => info.block_count > 0 && info.block_size > 0 && storage_bad_outputs(),
        Err(errno::ENODEV) => sys::raw(nr::STORAGE_INFO, 0, 0, 0) == -errno::ENODEV,
        Err(_) => false,
    };
    let before = sys::meminfo();
    let mut marker = StorageInfo {
        block_count: 7,
        ..StorageInfo::default()
    };
    let output = &mut marker as *mut StorageInfo as u64;
    let repeated = (0..32).all(|_| {
        sys::storage_info(0) == first
            && sys::raw(nr::STORAGE_INFO, u64::MAX, output, 0) == -errno::ENODEV
            && (first.is_err() || sys::raw(nr::STORAGE_INFO, 0, 0, 0) == -errno::EFAULT)
    });
    let after = sys::meminfo();
    let leak_free = matches!((before, after), (Ok(a), Ok(b))
        if a.free_frames == b.free_frames
            && a.kernel_heap_used == b.kernel_heap_used
            && a.process_pages == b.process_pages);
    let pass = permissions_ok && repeated && leak_free && marker.block_count == 7;
    println!(
        "utest diskinfo: metadata boundary: {}",
        if pass { "PASS" } else { "FAIL" }
    );
    i32::from(!pass)
}

fn storage_bad_outputs() -> bool {
    // Add one page for a canary just before the first unmapped heap page.
    let Ok(start) = sys::brk(0) else {
        return false;
    };
    let end = start + 4096;
    if sys::brk(end) != Ok(end) {
        return false;
    }
    let edge = (end - 8) as *mut u64;
    const CANARY: u64 = 0x5a4b_3c2d_1e0f_7896;
    // SAFETY: BRK just mapped this aligned word in the caller's own heap.
    unsafe { edge.write_volatile(CANARY) };
    let bad = [
        0,
        0x10_0000,
        u64::MAX - 4,
        main as *const () as u64,
        edge as u64,
    ];
    let rejected = bad
        .into_iter()
        .all(|address| sys::raw(nr::STORAGE_INFO, 0, address, 0) == -errno::EFAULT);
    // SAFETY: the canary remains in the caller's mapped heap page. It
    // must be intact even though the first bytes of the output would fit.
    rejected && (unsafe { edge.read_volatile() }) == CANARY
}

fn bad_pointers() -> i32 {
    let kernel = 0xffff_d000_0000_0000u64;
    let checks = [
        sys::raw(nr::WRITE, 1, kernel, 16),
        sys::raw(nr::WRITE, 1, 0x10_0000, 16),
        sys::raw(nr::WRITE, 1, 0xffff_ffff_8010_0000, 16),
        sys::raw(nr::WRITE, 1, 0, 1),
        sys::raw(nr::WRITE, 1, u64::MAX - 4, 16),
        sys::raw(nr::READ, 0, kernel, 16),
        sys::raw(nr::SYSINFO, kernel, 0, 0),
        sys::raw(nr::WAIT, 0, kernel, 0),
        sys::raw(nr::PIPE, 0x10_0000, 0, 0),
        sys::raw(nr::SPAWN, kernel, 0, 0),
        // The code page is user-readable but not writable: reject output there.
        sys::raw(nr::SYSINFO, main as *const () as u64, 0, 0),
    ];
    let failures = checks
        .iter()
        .filter(|&&result| result != -errno::EFAULT)
        .count();
    let bad_handle = sys::raw(nr::WRITE, 9, 0, 0) == -errno::EBADF;
    if failures == 0 && bad_handle {
        0
    } else {
        1
    }
}

fn spawn_bomb() -> i32 {
    let mut pids = [0u64; 32];
    let mut spawned = 0;
    let mut limited = false;
    for slot in pids.iter_mut() {
        let mut command = Command::new("utest");
        let _ = command.arg("spin");
        match command.spawn() {
            Ok(pid) => {
                *slot = pid;
                spawned += 1;
            }
            Err(errno::EAGAIN) => {
                limited = true;
                break;
            }
            Err(_) => break,
        }
    }
    for &pid in &pids[..spawned] {
        let _ = sys::kill(pid);
        let _ = process::wait(pid);
    }
    if limited {
        0
    } else {
        1
    }
}

fn spawnloop(count: u64) -> i32 {
    // Warm up once so lazily created kernel structures exist before the baseline.
    let _ = Command::new("hello").spawn().and_then(process::wait);
    let before = sys::meminfo().unwrap_or_default();
    let mut ok = 0;
    for _ in 0..count {
        let mut command = Command::new("hello");
        let _ = command.arg("--quiet");
        if let Ok(info) = command.spawn().and_then(process::wait) {
            if info.kind == exit_kind::EXITED && info.status == 0 {
                ok += 1;
            }
        }
    }
    let after = sys::meminfo().unwrap_or_default();
    let pass = ok == count
        && after.free_frames == before.free_frames
        && after.kernel_heap_used == before.kernel_heap_used;
    println!(
        "utest spawnloop: {ok}/{count} launches, free frames {} -> {}, kernel heap {} -> {} bytes: {}",
        before.free_frames,
        after.free_frames,
        before.kernel_heap_used,
        after.kernel_heap_used,
        if pass { "PASS" } else { "FAIL" }
    );
    if pass {
        0
    } else {
        1
    }
}
