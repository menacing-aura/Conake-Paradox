//! paradox-init: PID 1. Starts the shell, reaps every child (orphans are
//! re-parented to init), restarts the shell if it exits, and carries out
//! shutdown/reboot requests by terminating all processes first.

#![no_std]
#![no_main]

use libparadox::abi::{errno, power, privilege, proc_state, ExitInfo, ProcInfo};
use libparadox::process::{self, Command};
use libparadox::{println, sys};

libparadox::entry!(main);

const MAX_SHELL_RESTARTS: u32 = 3;

fn start_shell() -> Option<u64> {
    println!("Starting Paradox Shell...");
    let mut command = Command::new("shell");
    command.privileges = privilege::ALL;
    match command.spawn() {
        Ok(pid) => {
            let _ = sys::set_foreground(pid);
            Some(pid)
        }
        Err(error) => {
            println!("paradox-init: cannot start shell: {}", errno::name(error));
            None
        }
    }
}

fn terminate_everything() {
    let mut list = [ProcInfo::default(); 32];
    for _ in 0..5 {
        let count = sys::proc_list(&mut list).unwrap_or(0);
        let mut alive = 0;
        for info in &list[..count] {
            if info.pid != 1 && info.state == proc_state::RUNNING {
                alive += 1;
                let _ = sys::kill(info.pid);
            }
        }
        // Reap whatever has ended (our children and adopted orphans).
        while let Ok(Some(_)) = process::try_wait(0) {}
        if alive == 0 {
            return;
        }
        let _ = sys::sleep_ms(20);
    }
}

fn main() -> i32 {
    let (pid, _) = sys::ids();
    println!("paradox-init: running as PID {pid}");
    let _ = sys::debug_log("paradox-init started");
    let mut shell = start_shell();
    let mut restarts = 0;
    loop {
        let mut info = ExitInfo::default();
        match sys::wait(0, &mut info, false) {
            Ok(_) => {
                if Some(info.pid) == shell {
                    println!("paradox-init: shell ended ({})", process::describe(&info));
                    shell = None;
                    if restarts < MAX_SHELL_RESTARTS {
                        restarts += 1;
                        shell = start_shell();
                    }
                }
            }
            Err(errno::EPOWER) => {
                // The kernel reports the requested power action in `status`.
                let reboot = info.status == power::REBOOT;
                println!(
                    "paradox-init: {} requested, stopping processes...",
                    if reboot { "reboot" } else { "shutdown" }
                );
                terminate_everything();
                println!("paradox-init: all processes stopped");
                let _ = sys::power(if reboot {
                    power::REBOOT
                } else {
                    power::SHUTDOWN
                });
                println!("paradox-init: power request failed");
            }
            Err(errno::ECHILD) => {
                if shell.is_none() {
                    println!("paradox-init: no shell left; idling");
                }
                let _ = sys::sleep_ms(1000);
            }
            Err(error) => {
                println!("paradox-init: wait failed: {}", errno::name(error));
                let _ = sys::sleep_ms(100);
            }
        }
    }
}
