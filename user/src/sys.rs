//! Raw syscall wrappers (INT 0x80, see paradox_abi and docs/syscalls.md).

use core::arch::asm;
use paradox_abi::{
    nr, ExitInfo, MemInfo, ProcInfo, SpawnRequest, StorageInfo, SysInfo, ThreadInfo,
};

pub type Result<T> = core::result::Result<T, i64>;

/// Issue syscall `number` with up to three arguments; returns (RAX, RDX).
///
/// # Safety
/// Pointer arguments are passed to the kernel as-is. The kernel validates
/// them, but a successful call may write through any output pointer given,
/// so callers must pass memory they own for the call's documented outputs.
#[inline(always)]
pub unsafe fn syscall3(number: u64, a: u64, b: u64, c: u64) -> (i64, u64) {
    let rax: u64;
    let rdx: u64;
    unsafe {
        asm!(
            "int 0x80",
            inlateout("rax") number => rax,
            in("rdi") a,
            in("rsi") b,
            inlateout("rdx") c => rdx,
            // The kernel preserves every other register across INT 0x80.
            options(nostack),
        );
    }
    (rax as i64, rdx)
}

fn check(value: i64) -> Result<u64> {
    if value < 0 {
        Err(-value)
    } else {
        Ok(value as u64)
    }
}

fn call(number: u64, a: u64, b: u64, c: u64) -> Result<u64> {
    // SAFETY: syscalls validate every pointer argument themselves.
    check(unsafe { syscall3(number, a, b, c) }.0)
}

pub fn abi_version() -> u64 {
    call(nr::VERSION, 0, 0, 0).unwrap_or(0)
}

pub fn exit(status: u8) -> ! {
    let _ = call(nr::EXIT, status as u64, 0, 0);
    unreachable!("EXIT returned")
}

pub fn yield_now() {
    let _ = call(nr::YIELD, 0, 0, 0);
}

/// (PID, TID) of the caller.
pub fn ids() -> (u64, u64) {
    // SAFETY: IDS takes no pointers.
    let (pid, tid) = unsafe { syscall3(nr::IDS, 0, 0, 0) };
    (pid as u64, tid)
}

pub fn read(handle: u64, buffer: &mut [u8]) -> Result<usize> {
    call(
        nr::READ,
        handle,
        buffer.as_mut_ptr() as u64,
        buffer.len() as u64,
    )
    .map(|n| n as usize)
}

pub fn write(handle: u64, bytes: &[u8]) -> Result<usize> {
    call(nr::WRITE, handle, bytes.as_ptr() as u64, bytes.len() as u64).map(|n| n as usize)
}

/// Open an absolute path and return a handle in the current process.
pub fn open(path: &str, flags: u64) -> Result<u64> {
    call(nr::OPEN, path.as_ptr() as u64, path.len() as u64, flags)
}

pub fn stat(path: &str) -> Result<paradox_abi::FileStat> {
    let mut value = paradox_abi::FileStat::default();
    call(
        nr::STAT,
        path.as_ptr() as u64,
        path.len() as u64,
        &raw mut value as u64,
    )?;
    Ok(value)
}

pub fn mkdir(path: &str) -> Result<()> {
    call(nr::MKDIR, path.as_ptr() as u64, path.len() as u64, 0)?;
    Ok(())
}

pub fn readdir(handle: u64) -> Result<Option<paradox_abi::DirEntry>> {
    let mut value = paradox_abi::DirEntry::default();
    let count = call(nr::READDIR, handle, &raw mut value as u64, 0)?;
    Ok((count != 0).then_some(value))
}

pub fn close(handle: u64) -> Result<()> {
    call(nr::CLOSE, handle, 0, 0).map(|_| ())
}

pub fn dup(handle: u64) -> Result<u64> {
    call(nr::DUP, handle, 0, 0)
}

pub fn sleep_ms(ms: u64) -> Result<()> {
    call(nr::SLEEP_MS, ms, 0, 0).map(|_| ())
}

/// (milliseconds, ticks) since boot.
pub fn uptime() -> (u64, u64) {
    // SAFETY: UPTIME takes no pointers.
    let (ms, ticks) = unsafe { syscall3(nr::UPTIME, 0, 0, 0) };
    (ms as u64, ticks)
}

pub fn spawn(request: &SpawnRequest) -> Result<u64> {
    call(nr::SPAWN, request as *const SpawnRequest as u64, 0, 0)
}

/// Wait for child `pid` (0 = any child). `nonblocking` returns `EAGAIN`
/// instead of blocking when no matching child has ended yet.
pub fn wait(pid: u64, info: &mut ExitInfo, nonblocking: bool) -> Result<u64> {
    call(
        nr::WAIT,
        pid,
        info as *mut ExitInfo as u64,
        nonblocking as u64,
    )
}

pub fn proc_list(out: &mut [ProcInfo]) -> Result<usize> {
    call(nr::PROC_LIST, out.as_mut_ptr() as u64, out.len() as u64, 0).map(|n| n as usize)
}

pub fn thread_list(out: &mut [ThreadInfo]) -> Result<usize> {
    call(
        nr::THREAD_LIST,
        out.as_mut_ptr() as u64,
        out.len() as u64,
        0,
    )
    .map(|n| n as usize)
}

pub fn sysinfo() -> Result<SysInfo> {
    let mut info = SysInfo::default();
    call(nr::SYSINFO, &mut info as *mut SysInfo as u64, 0, 0)?;
    Ok(info)
}

pub fn meminfo() -> Result<MemInfo> {
    let mut info = MemInfo::default();
    call(nr::MEMINFO, &mut info as *mut MemInfo as u64, 0, 0)?;
    Ok(info)
}

/// Read one registered block device's public metadata by index.
pub fn storage_info(index: u64) -> Result<StorageInfo> {
    let mut info = StorageInfo::default();
    call(
        nr::STORAGE_INFO,
        index,
        &mut info as *mut StorageInfo as u64,
        0,
    )?;
    Ok(info)
}

/// Set the heap end (0 queries it). Returns the new end.
pub fn brk(end: u64) -> Result<u64> {
    call(nr::BRK, end, 0, 0)
}

/// Create a pipe: (read handle, write handle).
pub fn pipe() -> Result<(u64, u64)> {
    let mut ends = [0u64; 2];
    call(nr::PIPE, ends.as_mut_ptr() as u64, 0, 0)?;
    Ok((ends[0], ends[1]))
}

pub fn power(kind: u64) -> Result<()> {
    call(nr::POWER, kind, 0, 0).map(|_| ())
}

pub fn tty_mode(mode: u64) -> Result<()> {
    call(nr::TTY_MODE, mode, 0, 0).map(|_| ())
}

pub fn kill(pid: u64) -> Result<()> {
    call(nr::KILL, pid, 0, 0).map(|_| ())
}

pub fn set_foreground(pid: u64) -> Result<()> {
    call(nr::SET_FOREGROUND, pid, 0, 0).map(|_| ())
}

/// The v1 COM1 debug log (printable ASCII, at most 128 bytes).
pub fn debug_log(text: &str) -> Result<usize> {
    call(nr::DEBUG_WRITE, text.as_ptr() as u64, text.len() as u64, 0).map(|n| n as usize)
}

/// Issue an arbitrary syscall (test utilities only).
pub fn raw(number: u64, a: u64, b: u64, c: u64) -> i64 {
    // SAFETY: the kernel validates every argument.
    unsafe { syscall3(number, a, b, c) }.0
}
