//! uptime: time since boot from the monotonic PIT clock.

#![no_std]
#![no_main]

use libparadox::time::Duration;
use libparadox::{println, sys};

libparadox::entry!(main);

fn main() -> i32 {
    let (ms, ticks) = sys::uptime();
    println!("up {} ({ticks} ticks)", Duration(ms));
    0
}
