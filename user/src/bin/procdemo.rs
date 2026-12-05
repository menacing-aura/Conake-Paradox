//! procdemo: process spawning, waiting, exit status and pipe IPC.
//! Spawns `hello` with its stdout redirected into a pipe, reads the bytes
//! back, then runs three children concurrently and collects their statuses.

#![no_std]
#![no_main]

use libparadox::abi::errno;
use libparadox::process::{self, Command};
use libparadox::{eprintln, println, sys};

libparadox::entry!(main);

fn main() -> i32 {
    let (pid, _) = sys::ids();
    println!("procdemo: parent pid {pid}");

    let Ok((read_end, write_end)) = sys::pipe() else {
        eprintln!("procdemo: pipe failed");
        return 1;
    };
    let mut child = Command::new("hello");
    let _ = child.arg("via-pipe");
    child.stdout = write_end as i64;
    let child_pid = match child.spawn() {
        Ok(child_pid) => child_pid,
        Err(error) => {
            eprintln!("procdemo: spawn failed: {}", errno::name(error));
            return 1;
        }
    };
    // Only the child holds a writer now, so EOF arrives when it exits.
    let _ = sys::close(write_end);
    let mut buffer = [0u8; 256];
    let mut received = 0;
    loop {
        match sys::read(read_end, &mut buffer[received..]) {
            Ok(0) => break,
            Ok(read) => received += read,
            Err(_) => break,
        }
        if received == buffer.len() {
            break;
        }
    }
    let _ = sys::close(read_end);
    let info = process::wait(child_pid).unwrap_or_default();
    let text = core::str::from_utf8(&buffer[..received]).unwrap_or("?");
    println!(
        "procdemo: pipe carried {received} bytes from pid {child_pid}: {}",
        text.trim_end()
    );
    println!("procdemo: {}", process::describe(&info));

    let mut children = [0u64; 3];
    for (index, slot) in children.iter_mut().enumerate() {
        let mut command = Command::new("utest");
        let _ = command.arg("exit");
        let mut digits = [0u8; 1];
        digits[0] = b'1' + index as u8;
        let _ = command.arg(core::str::from_utf8(&digits).unwrap_or("1"));
        *slot = command.spawn().unwrap_or(0);
    }
    let mut statuses = 0u64;
    for _ in 0..children.len() {
        if let Ok(info) = process::wait(0) {
            statuses += info.status;
        }
    }
    println!("procdemo: 3 concurrent children exited, status sum {statuses}");
    if statuses == 6 && received > 0 {
        0
    } else {
        1
    }
}
