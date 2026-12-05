//! meminfo: physical memory, kernel heap and per-process page usage, plus a
//! userspace heap exercise (Box, Vec, String on the brk heap).

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use libparadox::{eprintln, println, sys};

libparadox::entry!(main);

fn main() -> i32 {
    let Ok(before) = sys::meminfo() else {
        eprintln!("meminfo: MEMINFO failed");
        return 1;
    };
    println!("Physical memory  {} KiB usable", before.usable_bytes / 1024);
    println!(
        "Frames           {} free of {} tracked",
        before.free_frames, before.total_frames
    );
    println!(
        "Zones free       DMA {} KiB, DMA32 {} MiB, Normal {} MiB (managed {} MiB, highest {} MiB)",
        before.dma_free_frames * 4,
        (before.dma32_free_frames * 4) >> 10,
        (before.normal_free_frames * 4) >> 10,
        before.managed_bytes >> 20,
        before.highest_managed_mib
    );
    println!(
        "Kernel heap      {} of {} bytes in use",
        before.kernel_heap_used, before.kernel_heap_size
    );
    println!(
        "User pages       {} across all processes, {} in meminfo",
        before.process_pages, before.caller_pages
    );

    // Exercise the userspace heap: allocate, grow, verify and free.
    let boxed = Box::new(0x5041_5241_444f_5821u64);
    let mut numbers: Vec<u64> = Vec::new();
    for index in 0..20_000u64 {
        numbers.push(index * 3);
    }
    let mut text = String::new();
    for index in 0..200 {
        let _ = write!(text, "{index},");
    }
    let sum: u64 = numbers.iter().sum();
    let ok = *boxed == 0x5041_5241_444f_5821
        && sum == 3 * 19_999 * 20_000 / 2
        && text.starts_with("0,1,2,");
    drop(numbers);
    let after = sys::meminfo().unwrap_or(before);
    println!(
        "User heap test   Box+Vec(20000)+String: {} (heap {} KiB, {} pages now)",
        if ok { "PASS" } else { "FAIL" },
        after.caller_heap_bytes / 1024,
        after.caller_pages
    );
    if ok {
        0
    } else {
        1
    }
}
