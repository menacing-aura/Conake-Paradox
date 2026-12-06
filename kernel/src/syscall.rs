//! Paradox syscall ABI for 64-bit ring-3 threads.
//!
//! v1 (PDX-007): VERSION, DEBUG_WRITE, YIELD, EXIT, IDS, unchanged.
//! v2 (PDX-008): handle I/O, time, process spawn/wait/list, system and
//! memory information, BRK, pipes, power, TTY control, KILL and DUP.
//! Numbers, argument and return rules and errors: paradox_abi and
//! docs/syscalls.md. Every pointer is validated against the caller's address
//! space before any copy; kernel pointers never leave the kernel.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt::Write;
use core::mem::size_of;

use paradox_abi::{
    errno, fill_name, fs, limits, nr, privilege, storage_flags, thread_state, ExitInfo, MemInfo,
    ProcInfo, SpawnRequest, StorageInfo, SysInfo, ThreadInfo, ABI_VERSION,
};

use crate::arch::x86_64::InterruptFrame;
use crate::process::{self, handle::Handle, handle::HandleTable, Outcome, Process, Waited};
use crate::{console, sched, serial, vfs};

pub(crate) const MAX_WRITE: usize = 128;
const CHUNK: usize = 512;

/// The CPU has entered ring 0 on the calling thread's kernel stack. Maskable
/// interrupts remain disabled until IRETQ, except while this thread is
/// blocked or another thread is scheduled.
pub(crate) fn dispatch(frame: &mut InterruptFrame) {
    let process = sched::current_process().expect("syscall without a process");
    let pid = process.id();
    let tid = sched::current_id();
    let (a, b, c) = (frame.rdi, frame.rsi, frame.rdx);

    let result: Result<u64, i64> = match frame.rax {
        nr::VERSION => Ok(ABI_VERSION),
        nr::DEBUG_WRITE => Ok(write_debug(&process, a, b)),
        nr::IDS => {
            frame.rdx = tid;
            Ok(pid)
        }
        nr::YIELD => {
            // The thread owns the process while suspended. No extra
            // reference needs to live on a possibly abandoned stack.
            drop(process);
            sched::print_line(format_args!(
                "[paradox] syscall: yield pid={pid} tid={tid} cpl={}",
                frame.cs & 3
            ));
            sched::yield_now();
            Ok(0)
        }
        nr::EXIT => {
            let Ok(status) = u8::try_from(a) else {
                frame.rax = errno::EINVAL.wrapping_neg() as u64;
                return;
            };
            drop(process);
            sched::print_line(format_args!(
                "[paradox] process exit: pid={pid} tid={tid} status={status}"
            ));
            process::exit_current(Outcome::Exited(status));
        }
        nr::READ => read(&process, a, b, c),
        nr::WRITE => write(&process, a, b, c),
        nr::CLOSE => process.close_handle(a).map(|()| 0),
        nr::DUP => dup(&process, a),
        nr::SLEEP_MS => sleep_ms(a),
        nr::UPTIME => {
            let ticks = sched::ticks();
            frame.rdx = ticks;
            Ok(ticks * 10)
        }
        nr::SPAWN => spawn(&process, a),
        nr::WAIT => wait(&process, a, b, c),
        nr::PROC_LIST => proc_list(&process, a, b),
        nr::THREAD_LIST => thread_list(&process, a, b),
        nr::SYSINFO => sysinfo(&process, a),
        nr::MEMINFO => meminfo(&process, a),
        nr::STORAGE_INFO => storage_info(&process, a, b),
        nr::OPEN => open(&process, a, b, c),
        nr::STAT => stat(&process, a, b, c),
        nr::MKDIR => with_path(&process, a, b, |path| vfs::mkdir(path).map(|()| 0)),
        nr::READDIR => readdir(&process, a, b),
        nr::BRK => process.brk(a),
        nr::PIPE => pipe(&process, a),
        nr::POWER => power(&process, a),
        nr::TTY_MODE => tty_mode(&process, a),
        nr::KILL => process::kill(a, Some(&process)).map(|()| 0),
        nr::SET_FOREGROUND => set_foreground(&process, a),
        _ => Err(errno::ENOSYS),
    };
    frame.rax = match result {
        Ok(value) => value,
        Err(error) => error.wrapping_neg() as u64,
    };
}

fn write_debug(process: &Process, address: u64, length: u64) -> u64 {
    if length == 0 || length > MAX_WRITE as u64 {
        return errno::EINVAL.wrapping_neg() as u64;
    }

    let mut buffer = [0; MAX_WRITE];
    let bytes = &mut buffer[..length as usize];
    if process.copy_from_user(address, bytes).is_err() {
        return errno::EFAULT.wrapping_neg() as u64;
    }

    // A bounded printable line keeps the serial stream distinguishable from
    // kernel diagnostics and avoids passing terminal control bytes through.
    let Ok(text) = core::str::from_utf8(bytes) else {
        return errno::EINVAL.wrapping_neg() as u64;
    };
    if !text.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
        return errno::EINVAL.wrapping_neg() as u64;
    }
    sched::print_line(format_args!("[user pid={}] {text}", process.id()));
    length
}

/// Validate a whole user range before touching any of it.
fn validate(process: &Process, address: u64, len: usize, writable: bool) -> Result<(), i64> {
    if len == 0 {
        return Ok(());
    }
    let mut probe = [0u8; 1];
    let end = address.checked_add(len as u64).ok_or(errno::EFAULT)?;
    let mut page = address & !0xfff;
    while page < end {
        let at = page.max(address);
        let ok = if writable {
            // Read the byte and write it back unchanged: proves USER+WRITABLE.
            process.copy_from_user(at, &mut probe).is_ok()
                && process.copy_to_user(at, &probe).is_ok()
        } else {
            process.copy_from_user(at, &mut probe).is_ok()
        };
        if !ok {
            return Err(errno::EFAULT);
        }
        page += 0x1000;
    }
    Ok(())
}

fn read(process: &Process, handle: u64, address: u64, len: u64) -> Result<u64, i64> {
    let target = process.handle(handle).ok_or(errno::EBADF)?;
    let len = (len as usize).min(CHUNK * 2);
    if len == 0 {
        return Ok(0);
    }
    validate(process, address, len, true)?;
    let mut buffer = [0u8; CHUNK * 2];
    let count = match target {
        Handle::ConsoleIn => console::read(&mut buffer[..len]).map_err(|_| errno::EINTR)?,
        Handle::Pipe(end) if !end.is_writer() => end.read(&mut buffer[..len])?,
        Handle::File(file) => file.read(&mut buffer[..len])?,
        _ => return Err(errno::EBADF),
    };
    if count > 0 {
        process
            .copy_to_user(address, &buffer[..count])
            .map_err(|_| errno::EFAULT)?;
    }
    Ok(count as u64)
}

fn write(process: &Process, handle: u64, address: u64, len: u64) -> Result<u64, i64> {
    let target = process.handle(handle).ok_or(errno::EBADF)?;
    let len = (len as usize).min(limits::MAX_IO);
    if len == 0 {
        return Ok(0);
    }
    validate(process, address, len, false)?;
    if let Handle::File(file) = target {
        return write_file(process, &file, address, len);
    }
    let mut written = 0;
    let mut buffer = [0u8; CHUNK];
    while written < len {
        let chunk = (len - written).min(CHUNK);
        process
            .copy_from_user(address + written as u64, &mut buffer[..chunk])
            .map_err(|_| errno::EFAULT)?;
        let done = match &target {
            Handle::ConsoleOut => {
                console::write(&buffer[..chunk], false);
                chunk
            }
            Handle::ConsoleErr => {
                console::write(&buffer[..chunk], true);
                chunk
            }
            Handle::Pipe(end) if end.is_writer() => match end.write(&buffer[..chunk]) {
                Ok(done) => done,
                Err(error) if written == 0 => return Err(error),
                Err(_) => break,
            },
            _ => return Err(errno::EBADF),
        };
        written += done;
        if done < chunk {
            break;
        }
    }
    Ok(written as u64)
}

fn write_file(
    process: &Process,
    file: &vfs::OpenFile,
    address: u64,
    len: usize,
) -> Result<u64, i64> {
    // Take a complete bounded snapshot. A later invalid input page or a
    // capacity failure cannot leave a partially executed syscall on disk.
    let mut buffer = [0; limits::MAX_IO];
    process
        .copy_from_user(address, &mut buffer[..len])
        .map_err(|_| errno::EFAULT)?;
    file.write(&buffer[..len]).map(|count| count as u64)
}

fn with_path(
    process: &Process,
    address: u64,
    len: u64,
    operation: impl FnOnce(&str) -> Result<u64, i64>,
) -> Result<u64, i64> {
    if len > fs::MAX_PATH as u64 {
        return Err(errno::ENAMETOOLONG);
    }
    if len == 0 {
        return Err(errno::EINVAL);
    }
    let mut path = [0; fs::MAX_PATH];
    let bytes = &mut path[..len as usize];
    process
        .copy_from_user(address, bytes)
        .map_err(|_| errno::EFAULT)?;
    operation(core::str::from_utf8(bytes).map_err(|_| errno::EINVAL)?)
}

fn open(process: &Process, address: u64, len: u64, flags: u64) -> Result<u64, i64> {
    with_path(process, address, len, |path| {
        // This syscall does not yield and enters with interrupts disabled on
        // the bootstrap CPU. Check capacity before create/truncate can write.
        if !process.has_free_handle() {
            return Err(errno::EMFILE);
        }
        let file = vfs::open(path, flags)?;
        process.insert_handle(Handle::File(Arc::new(file)))
    })
}

fn stat(process: &Process, address: u64, len: u64, output: u64) -> Result<u64, i64> {
    with_path(process, address, len, |path| {
        write_slice(process, output, &[vfs::stat(path)?])?;
        Ok(0)
    })
}

fn readdir(process: &Process, handle: u64, output: u64) -> Result<u64, i64> {
    let Some(Handle::File(file)) = process.handle(handle) else {
        return Err(errno::EBADF);
    };
    file.readdir(|entry| write_slice(process, output, &[entry]))
}

fn dup(process: &Process, handle: u64) -> Result<u64, i64> {
    let value = process.handle(handle).ok_or(errno::EBADF)?;
    process.insert_handle(value)
}

fn sleep_ms(ms: u64) -> Result<u64, i64> {
    let ticks = ms.min(600_000).div_ceil(10);
    if ticks == 0 {
        sched::yield_now();
        return Ok(0);
    }
    if sched::sleep_ticks(ticks) {
        Ok(0)
    } else {
        Err(errno::EINTR)
    }
}

fn read_struct<T: Copy + Default>(process: &Process, address: u64) -> Result<T, i64> {
    let mut value = T::default();
    // SAFETY: T is a repr(C) ABI struct of integers and byte arrays, so any
    // byte pattern is a valid value; the slice covers exactly `value`.
    let bytes =
        unsafe { core::slice::from_raw_parts_mut((&raw mut value).cast::<u8>(), size_of::<T>()) };
    process
        .copy_from_user(address, bytes)
        .map_err(|_| errno::EFAULT)?;
    Ok(value)
}

fn write_slice<T: Copy>(process: &Process, address: u64, values: &[T]) -> Result<(), i64> {
    // SAFETY: repr(C) ABI structs without padding, viewed as their bytes.
    let bytes = unsafe {
        core::slice::from_raw_parts(values.as_ptr().cast::<u8>(), core::mem::size_of_val(values))
    };
    if bytes.is_empty() {
        return Ok(());
    }
    process
        .copy_to_user(address, bytes)
        .map_err(|_| errno::EFAULT)
}

fn storage_info(process: &Process, index: u64, address: u64) -> Result<u64, i64> {
    let index = usize::try_from(index).map_err(|_| errno::ENODEV)?;
    let device = crate::storage::info(index).ok_or(errno::ENODEV)?;
    let mut flags = 0;
    if device.read_only {
        flags |= storage_flags::READ_ONLY;
    }
    if device.supports_flush {
        flags |= storage_flags::FLUSH;
    }
    let info = StorageInfo {
        block_count: device.block_count,
        block_size: device.block_size,
        flags,
        model: fill_name(device.model_name()),
    };
    // copy_to_user validates every output page before it writes any bytes.
    write_slice(process, address, &[info])?;
    Ok(0)
}

fn spawn(process: &Arc<Process>, request: u64) -> Result<u64, i64> {
    let request: SpawnRequest = read_struct(process, request)?;
    if request.name_len == 0 {
        return Err(errno::EINVAL);
    }
    if request.name_len as usize > limits::MAX_NAME {
        return Err(errno::ENAMETOOLONG);
    }
    if request.args_len as usize > limits::MAX_ARGS {
        return Err(errno::E2BIG);
    }
    let mut name = [0u8; limits::MAX_NAME];
    let name = &mut name[..request.name_len as usize];
    process
        .copy_from_user(request.name_ptr, name)
        .map_err(|_| errno::EFAULT)?;
    let mut args = [0u8; limits::MAX_ARGS];
    let args = &mut args[..request.args_len as usize];
    if !args.is_empty() {
        process
            .copy_from_user(request.args_ptr, args)
            .map_err(|_| errno::EFAULT)?;
    }
    let mut handles = HandleTable::empty();
    for (slot, source) in [request.stdin, request.stdout, request.stderr]
        .into_iter()
        .enumerate()
    {
        let value = process::child_handle(process, source, slot as u64)?;
        handles.set(slot, value);
    }
    process::spawn(process::Spawn {
        name,
        args,
        parent: Some(process),
        handles,
        privileges: request.privileges,
    })
}

fn wait(process: &Arc<Process>, pid: u64, info: u64, nonblocking: u64) -> Result<u64, i64> {
    validate(process, info, size_of::<ExitInfo>(), true)?;
    match process::wait(process, pid, nonblocking != 0)? {
        Waited::Child(exit) => {
            write_slice(process, info, &[exit])?;
            Ok(exit.pid)
        }
        Waited::Power(kind) => {
            let exit = ExitInfo {
                status: kind,
                ..ExitInfo::default()
            };
            write_slice(process, info, &[exit])?;
            Err(errno::EPOWER)
        }
    }
}

fn proc_list(process: &Process, address: u64, max: u64) -> Result<u64, i64> {
    let max = (max as usize).min(limits::MAX_LIST);
    validate(process, address, max * size_of::<ProcInfo>(), true)?;
    let mut list = Vec::with_capacity(max);
    process::list(&mut list);
    write_slice(process, address, &list)?;
    Ok(list.len() as u64)
}

fn thread_list(process: &Process, address: u64, max: u64) -> Result<u64, i64> {
    let max = (max as usize).min(limits::MAX_LIST);
    validate(process, address, max * size_of::<ThreadInfo>(), true)?;
    let mut raw = Vec::with_capacity(max);
    sched::thread_snapshot(&mut raw);
    let list: Vec<ThreadInfo> = raw
        .into_iter()
        .map(|(tid, pid, state, switches, ticks, name)| ThreadInfo {
            tid,
            pid,
            state: match state {
                sched::State::Ready => thread_state::READY,
                sched::State::Running => thread_state::RUNNING,
                sched::State::Sleeping { .. } => thread_state::SLEEPING,
                sched::State::Blocked => thread_state::BLOCKED,
                sched::State::Exited => thread_state::EXITED,
            },
            switch_ins: switches,
            cpu_ticks: ticks,
            name: fill_name(name),
        })
        .collect();
    write_slice(process, address, &list)?;
    Ok(list.len() as u64)
}

fn sysinfo(process: &Process, address: u64) -> Result<u64, i64> {
    validate(process, address, size_of::<SysInfo>(), true)?;
    let ticks = sched::ticks();
    let (processes, _) = process::totals();
    let info = SysInfo {
        abi_version: ABI_VERSION,
        uptime_ms: ticks * 10,
        ticks,
        tick_hz: 100,
        usable_bytes: crate::memory::usable_bytes(),
        free_frames: crate::memory::frame_stats().free as u64,
        processes,
        threads: sched::live_threads() as u64,
        context_switches: sched::switch_count(),
        version: fill_name(concat!("v", env!("CARGO_PKG_VERSION"), " (PDX-008M)")),
        arch: fill_name("x86_64"),
        build_id: fill_name(process::image::BUILD_ID),
    };
    write_slice(process, address, &[info])?;
    Ok(0)
}

fn meminfo(process: &Process, address: u64) -> Result<u64, i64> {
    validate(process, address, size_of::<MemInfo>(), true)?;
    let frames = crate::memory::frame_stats();
    let (heap_size, heap_used) = crate::heap::stats();
    let (_, process_pages) = process::totals();
    let info = MemInfo {
        usable_bytes: crate::memory::usable_bytes(),
        total_frames: frames.allocatable as u64,
        free_frames: frames.free as u64,
        kernel_heap_size: heap_size,
        kernel_heap_used: heap_used,
        process_pages,
        caller_pages: process.pages(),
        caller_heap_bytes: process.heap_bytes(),
        discovered_ram_bytes: crate::memory::firmware_usable_bytes(),
        managed_bytes: frames.allocatable as u64 * 4096,
        dma_free_frames: frames.zone_free[0] as u64,
        dma32_free_frames: frames.zone_free[1] as u64,
        normal_free_frames: frames.zone_free[2] as u64,
        highest_managed_mib: frames.highest_managed >> 20,
        phys_bits: u64::from(crate::arch::x86_64::cpu::caps().phys_bits),
    };
    write_slice(process, address, &[info])?;
    Ok(0)
}

fn pipe(process: &Process, address: u64) -> Result<u64, i64> {
    validate(process, address, 16, true)?;
    let (read_end, write_end) = process::pipe::create().ok_or(errno::ENOMEM)?;
    let read_handle = process.insert_handle(Handle::Pipe(read_end))?;
    let write_handle = match process.insert_handle(Handle::Pipe(write_end)) {
        Ok(handle) => handle,
        Err(error) => {
            let _ = process.close_handle(read_handle);
            return Err(error);
        }
    };
    write_slice(process, address, &[read_handle, write_handle])?;
    Ok(0)
}

fn power(process: &Process, kind: u64) -> Result<u64, i64> {
    if process.privileges() & privilege::POWER == 0 {
        return Err(errno::EPERM);
    }
    if kind != paradox_abi::power::SHUTDOWN && kind != paradox_abi::power::REBOOT {
        return Err(errno::EINVAL);
    }
    if process.id() == process::INIT_PID {
        crate::power_off(kind);
    }
    sched::print_line(format_args!(
        "[paradox] power: pid={} requested {}",
        process.id(),
        if kind == paradox_abi::power::REBOOT {
            "reboot"
        } else {
            "shutdown"
        }
    ));
    process::request_power(kind);
    Ok(0)
}

fn tty_mode(process: &Process, mode: u64) -> Result<u64, i64> {
    if process.privileges() & privilege::TTY_CONTROL == 0 {
        return Err(errno::EPERM);
    }
    if console::set_mode(mode, process.id()) {
        Ok(0)
    } else {
        Err(errno::EINVAL)
    }
}

fn set_foreground(process: &Process, pid: u64) -> Result<u64, i64> {
    if process.privileges() & privilege::TTY_CONTROL == 0 {
        return Err(errno::EPERM);
    }
    console::set_foreground(pid);
    Ok(0)
}

/// A ring-3 exception: report it, record the crash for the parent, and end
/// only the faulting process. The kernel keeps running.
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
    process::exit_current(Outcome::Crashed {
        vector: frame.vector,
        error: frame.error,
        rip: frame.rip,
        address: fault_address.unwrap_or(0),
    })
}

fn current_ids() -> (u64, u64) {
    let process = sched::current_process().expect("user fault without a process");
    (process.id(), sched::current_id())
}
