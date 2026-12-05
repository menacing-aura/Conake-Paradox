//! hello: the smallest registry program; prints its PID/TID and arguments.

#![no_std]
#![no_main]

use libparadox::{println, sys};

libparadox::entry!(main);

fn main() -> i32 {
    if libparadox::args().nth(1) == Some("--quiet") {
        return 0;
    }
    let (pid, tid) = sys::ids();
    println!("Hello from Paradox userspace! (pid {pid}, tid {tid}, ring 3)");
    let mut extra = libparadox::args().skip(1).peekable();
    if extra.peek().is_some() {
        let mut count = 0;
        for arg in extra {
            count += 1;
            println!("  arg {count}: {arg}");
        }
    }
    0
}
