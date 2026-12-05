//! wc: count lines, words and bytes on stdin (pipe IPC demonstration).

#![no_std]
#![no_main]

use libparadox::abi::handle;
use libparadox::{eprintln, println, sys};

libparadox::entry!(main);

fn main() -> i32 {
    let (mut lines, mut words, mut bytes) = (0u64, 0u64, 0u64);
    let mut in_word = false;
    let mut buffer = [0u8; 256];
    loop {
        match sys::read(handle::STDIN, &mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                for &byte in &buffer[..read] {
                    bytes += 1;
                    if byte == b'\n' {
                        lines += 1;
                    }
                    let space = byte.is_ascii_whitespace();
                    if !space && !in_word {
                        words += 1;
                    }
                    in_word = !space;
                }
            }
            Err(error) => {
                eprintln!("wc: read failed: {}", libparadox::abi::errno::name(error));
                return 1;
            }
        }
    }
    println!("{lines} lines, {words} words, {bytes} bytes");
    0
}
