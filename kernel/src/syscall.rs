//! Paradox syscall ABI v1 for 64-bit ring-3 threads.

use core::fmt::Write;

use crate::arch::x86_64::InterruptFrame;
use crate::{process::Process, sched, serial};

pub(crate) const ABI_VERSION: u64 = 1;
pub(crate) const VERSION: u64 = 0;
pub(crate) const WRITE: u64 = 1;
pub(crate) const YIELD: u64 = 2;
pub(crate) const EXIT: u64 = 3;
pub(crate) const IDS: u64 = 4;
pub(crate) const MAX_WRITE: usize = 128;

pub(crate) const BAD_ADDRESS: i64 = -14;
pub(crate) const INVALID_ARGUMENT: i64 = -22;
pub(crate) const NO_SYSCALL: i64 = -38;

/// The CPU has entered ring 0 on the calling thread's kernel stack. Maskable
/// interrupts remain disabled until IRETQ, except on another scheduled thread.
pub(crate) fn dispatch(frame: &mut InterruptFrame) {
    let process = sched::current_process().expect("syscall without a process");
    let pid = process.id();
    let tid = sched::current_id();

    frame.rax = match frame.rax {
        VERSION => ABI_VERSION,
        WRITE => write_debug(&process, frame.rdi, frame.rsi),
        IDS => {
            frame.rdx = tid;
            pid
        }
        YIELD => {
            // The thread owns the process while suspended. No extra
            // reference needs to live on a possibly abandoned stack.
            drop(process);
            sched::print_line(format_args!(
                "[paradox] syscall: yield pid={pid} tid={tid} cpl={}",
                frame.cs & 3
            ));
            sched::yield_now();
            0
        }
        EXIT => {
            let Ok(status) = u8::try_from(frame.rdi) else {
                frame.rax = INVALID_ARGUMENT as u64;
                return;
            };
            drop(process);
            sched::print_line(format_args!(
                "[paradox] process exit: pid={pid} tid={tid} status={status}"
            ));
            sched::exit();
        }
        _ => NO_SYSCALL as u64,
    };
}

fn write_debug(process: &Process, address: u64, length: u64) -> u64 {
    if length == 0 || length > MAX_WRITE as u64 {
        return INVALID_ARGUMENT as u64;
    }

    let mut buffer = [0; MAX_WRITE];
    let bytes = &mut buffer[..length as usize];
    if process.copy_from_user(address, bytes).is_err() {
        return BAD_ADDRESS as u64;
    }

    // A bounded printable line keeps the serial stream distinguishable from
    // kernel diagnostics and avoids passing terminal control bytes through.
    let Ok(text) = core::str::from_utf8(bytes) else {
        return INVALID_ARGUMENT as u64;
    };
    if !text.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
        return INVALID_ARGUMENT as u64;
    }
    sched::print_line(format_args!("[user pid={}] {text}", process.id()));
    length
}

pub(crate) fn user_fault(frame: &InterruptFrame, fault_address: Option<u64>) -> ! {
    let (pid, tid) = current_ids();
    // The interrupt gate has disabled preemption throughout this diagnostic.
    let _ = write!(
        serial::Serial,
        "[paradox] process fault: pid={pid} tid={tid} vector={}",
        frame.vector
    );
    if frame.error != u64::MAX {
        let _ = write!(serial::Serial, " error={:#x}", frame.error);
    }
    let _ = write!(serial::Serial, " rip={:#x}", frame.rip);
    if let Some(address) = fault_address {
        let _ = write!(serial::Serial, " cr2={address:#x}");
    }
    serial::write_str("\n");
    sched::exit()
}

pub(crate) fn bad_return(frame: &InterruptFrame) -> ! {
    let (pid, tid) = current_ids();
    sched::print_line(format_args!(
        "[paradox] process rejected return: pid={pid} tid={tid} vector={} rip={:#x} rsp={:#x}",
        frame.vector, frame.rip, frame.rsp,
    ));
    sched::exit()
}

fn current_ids() -> (u64, u64) {
    let process = sched::current_process().expect("user fault without a process");
    (process.id(), sched::current_id())
}
