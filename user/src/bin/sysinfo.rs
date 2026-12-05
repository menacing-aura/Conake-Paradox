//! sysinfo: system information through the SYSINFO syscall.

#![no_std]
#![no_main]

use libparadox::abi::name_str;
use libparadox::time::Duration;
use libparadox::{eprintln, println, sys};

libparadox::entry!(main);

fn main() -> i32 {
    let Ok(info) = sys::sysinfo() else {
        eprintln!("sysinfo: SYSINFO failed");
        return 1;
    };
    println!("Paradox OS      {}", name_str(&info.version));
    println!("Architecture    {}", name_str(&info.arch));
    println!("Build           {}", name_str(&info.build_id));
    println!("Syscall ABI     v{}", info.abi_version);
    println!(
        "Uptime          {} ({} ticks @ {} Hz)",
        Duration(info.uptime_ms),
        info.ticks,
        info.tick_hz
    );
    println!(
        "Memory          {} MiB usable, {} MiB free",
        info.usable_bytes >> 20,
        (info.free_frames * 4096) >> 20
    );
    if let Ok(memory) = sys::meminfo() {
        println!(
            "Physical RAM    {} MiB discovered, {} MiB managed (DMA32 {} MiB, Normal {} MiB free)",
            memory.discovered_ram_bytes >> 20,
            memory.managed_bytes >> 20,
            (memory.dma32_free_frames * 4) >> 10,
            (memory.normal_free_frames * 4) >> 10
        );
    }
    println!("Processes       {}", info.processes);
    println!("Threads         {}", info.threads);
    println!("Context switches {}", info.context_switches);
    0
}
