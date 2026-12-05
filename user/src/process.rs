//! Process helpers on top of SPAWN / WAIT.

use paradox_abi::{errno, exit_kind, handle, ExitInfo, SpawnRequest};

use crate::sys;

pub struct Command<'a> {
    pub name: &'a str,
    args: [u8; paradox_abi::limits::MAX_ARGS],
    args_len: usize,
    pub stdin: i64,
    pub stdout: i64,
    pub stderr: i64,
    pub privileges: u64,
}

impl<'a> Command<'a> {
    pub fn new(name: &'a str) -> Self {
        Self {
            name,
            args: [0; paradox_abi::limits::MAX_ARGS],
            args_len: 0,
            stdin: handle::INHERIT,
            stdout: handle::INHERIT,
            stderr: handle::INHERIT,
            privileges: 0,
        }
    }

    /// Append one argument. Fails when the argument block is full.
    pub fn arg(&mut self, arg: &str) -> Result<&mut Self, i64> {
        let needed = arg.len() + 1;
        if self.args_len + needed > self.args.len() || arg.contains('\0') {
            return Err(errno::E2BIG);
        }
        self.args[self.args_len..self.args_len + arg.len()].copy_from_slice(arg.as_bytes());
        self.args_len += needed;
        Ok(self)
    }

    pub fn spawn(&self) -> sys::Result<u64> {
        let request = SpawnRequest {
            name_ptr: self.name.as_ptr() as u64,
            name_len: self.name.len() as u64,
            args_ptr: self.args.as_ptr() as u64,
            args_len: self.args_len as u64,
            stdin: self.stdin,
            stdout: self.stdout,
            stderr: self.stderr,
            privileges: self.privileges,
        };
        sys::spawn(&request)
    }
}

pub fn wait(pid: u64) -> sys::Result<ExitInfo> {
    let mut info = ExitInfo::default();
    sys::wait(pid, &mut info, false)?;
    Ok(info)
}

/// Reap child `pid` (0 = any) if it has already ended.
pub fn try_wait(pid: u64) -> sys::Result<Option<ExitInfo>> {
    let mut info = ExitInfo::default();
    match sys::wait(pid, &mut info, true) {
        Ok(_) => Ok(Some(info)),
        Err(errno::EAGAIN) => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn vector_name(vector: u64) -> &'static str {
    match vector {
        0 => "divide error",
        3 => "breakpoint",
        6 => "invalid opcode",
        13 => "general protection fault",
        14 => "page fault",
        _ => "exception",
    }
}

/// Describe how a child ended, e.g. for the shell.
pub fn describe(info: &ExitInfo) -> DescribeExit<'_> {
    DescribeExit(info)
}

pub struct DescribeExit<'a>(&'a ExitInfo);

impl core::fmt::Display for DescribeExit<'_> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let info = self.0;
        match info.kind {
            exit_kind::CRASHED => {
                write!(
                    formatter,
                    "Process {} crashed: {}",
                    info.pid,
                    vector_name(info.vector)
                )?;
                if info.vector == 14 {
                    write!(formatter, " at {:#x}", info.address)?;
                }
                write!(formatter, " (rip={:#x}", info.rip)?;
                if info.error != u64::MAX {
                    write!(formatter, ", error={:#x}", info.error)?;
                }
                write!(formatter, ")")
            }
            exit_kind::KILLED => write!(formatter, "Process {} was terminated", info.pid),
            _ => write!(
                formatter,
                "Process {} exited with status {}",
                info.pid, info.status
            ),
        }
    }
}
