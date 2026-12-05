//! bench: tiny CPU, syscall and heap micro-benchmarks (QEMU numbers only).

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;

use libparadox::{println, sys, time};

libparadox::entry!(main);

fn main() -> i32 {
    let start = time::uptime_ms();
    let mut acc: u64 = 0x9e37_79b9_7f4a_7c15;
    for index in 0..2_000_000u64 {
        acc = acc.rotate_left(5) ^ index.wrapping_mul(0x2545_f491_4f6c_dd1d);
    }
    let cpu = time::uptime_ms() - start;

    let start = time::uptime_ms();
    for _ in 0..2000 {
        let _ = sys::ids();
    }
    let calls = time::uptime_ms() - start;

    let start = time::uptime_ms();
    let mut total = 0usize;
    for round in 0..200 {
        let block: Vec<u8> = Vec::with_capacity(64 + round * 16);
        total += block.capacity();
    }
    let heap = time::uptime_ms() - start;

    println!(
        "bench: 2M integer mix   {cpu} ms (checksum {:#x})",
        acc & 0xffff
    );
    println!("bench: 2000 syscalls    {calls} ms");
    println!("bench: 200 heap allocs  {heap} ms ({total} bytes)");
    println!("bench: timings are ~10 ms resolution (PIT) under QEMU");
    0
}
