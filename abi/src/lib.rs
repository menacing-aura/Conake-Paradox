//! Paradox syscall ABI, shared verbatim by the kernel and `libparadox`.
//!
//! Calling convention (unchanged from ABI v1, PDX-007): `INT 0x80`,
//! `RAX` = number and return value, `RDI`, `RSI`, `RDX` = arguments,
//! `RDX` = second return value where documented. Negative returns are
//! `-errno`. Numbers 0..=4 are the original v1 calls and keep their meaning.
//! PDX-008 adds calls 5..=22. PDX-008M extends MemInfo and reports ABI version 3.
//! PDX-009 adds STORAGE_INFO (23); PDX-010 adds file calls 24..=27. See docs/syscalls.md.

#![no_std]

/// Value returned by `VERSION`.
pub const ABI_VERSION: u64 = 3;

pub mod nr {
    pub const VERSION: u64 = 0;
    /// v1 debug log write: `(addr, len)` -> COM1 `[user pid=N] text`.
    pub const DEBUG_WRITE: u64 = 1;
    pub const YIELD: u64 = 2;
    pub const EXIT: u64 = 3;
    pub const IDS: u64 = 4;
    pub const READ: u64 = 5;
    pub const WRITE: u64 = 6;
    pub const CLOSE: u64 = 7;
    pub const SLEEP_MS: u64 = 8;
    pub const UPTIME: u64 = 9;
    pub const SPAWN: u64 = 10;
    pub const WAIT: u64 = 11;
    pub const PROC_LIST: u64 = 12;
    pub const THREAD_LIST: u64 = 13;
    pub const SYSINFO: u64 = 14;
    pub const BRK: u64 = 15;
    pub const PIPE: u64 = 16;
    pub const POWER: u64 = 17;
    pub const TTY_MODE: u64 = 18;
    pub const KILL: u64 = 19;
    pub const SET_FOREGROUND: u64 = 20;
    pub const MEMINFO: u64 = 21;
    pub const DUP: u64 = 22;
    /// Public block-device metadata: `(index, *StorageInfo)` -> 0.
    pub const STORAGE_INFO: u64 = 23;
    pub const OPEN: u64 = 24;
    pub const STAT: u64 = 25;
    pub const MKDIR: u64 = 26;
    pub const READDIR: u64 = 27;
    /// One past the highest defined number.
    pub const COUNT: u64 = 28;
}

pub mod errno {
    pub const EPERM: i64 = 1;
    pub const ENOENT: i64 = 2;
    pub const ESRCH: i64 = 3;
    pub const EINTR: i64 = 4;
    pub const EIO: i64 = 5;
    pub const E2BIG: i64 = 7;
    pub const EBADF: i64 = 9;
    pub const ECHILD: i64 = 10;
    pub const EAGAIN: i64 = 11;
    pub const ENOMEM: i64 = 12;
    pub const EFAULT: i64 = 14;
    pub const EEXIST: i64 = 17;
    pub const ENODEV: i64 = 19;
    pub const ENOTDIR: i64 = 20;
    pub const EISDIR: i64 = 21;
    pub const EINVAL: i64 = 22;
    pub const EMFILE: i64 = 24;
    pub const EFBIG: i64 = 27;
    pub const ENOSPC: i64 = 28;
    pub const EPIPE: i64 = 32;
    pub const ENAMETOOLONG: i64 = 36;
    pub const ENOSYS: i64 = 38;
    /// `WAIT` on an init-owned power request (init only).
    pub const EPOWER: i64 = 200;

    pub fn name(errno: i64) -> &'static str {
        match errno {
            EPERM => "operation not permitted",
            ENOENT => "no such program",
            ESRCH => "no such process",
            EINTR => "interrupted",
            EIO => "I/O error",
            E2BIG => "argument list too long",
            EBADF => "bad handle",
            ECHILD => "no child processes",
            EAGAIN => "resource limit reached",
            ENOMEM => "out of memory",
            EFAULT => "bad address",
            EEXIST => "already exists",
            ENODEV => "no such device",
            ENOTDIR => "not a directory",
            EISDIR => "is a directory",
            EINVAL => "invalid argument",
            EMFILE => "too many handles",
            EFBIG => "file too large",
            ENOSPC => "filesystem full",
            EPIPE => "broken pipe",
            ENAMETOOLONG => "name too long",
            ENOSYS => "unknown syscall",
            EPOWER => "power request pending",
            _ => "unknown error",
        }
    }
}

/// Standard handles every process starts with (inherited from the parent).
pub mod handle {
    pub const STDIN: u64 = 0;
    pub const STDOUT: u64 = 1;
    pub const STDERR: u64 = 2;
    /// In `SpawnRequest`: inherit the parent's handle with the same number.
    pub const INHERIT: i64 = -1;
}

/// Process privilege bits. A child gets at most its parent's privileges.
pub mod privilege {
    /// May request shutdown or reboot.
    pub const POWER: u64 = 1 << 0;
    /// May set the console foreground process and kill non-children.
    pub const TTY_CONTROL: u64 = 1 << 1;
    pub const ALL: u64 = POWER | TTY_CONTROL;
}

pub mod tty {
    /// Kernel line editing with echo; `READ` returns whole lines.
    pub const COOKED: u64 = 0;
    /// Bytes as typed, no echo; arrows arrive as `ESC [ A..D`.
    pub const RAW: u64 = 1;
}

pub mod power {
    pub const SHUTDOWN: u64 = 0;
    pub const REBOOT: u64 = 1;
}

/// Kinds in `ExitInfo::kind`.
pub mod exit_kind {
    pub const EXITED: u64 = 0;
    pub const CRASHED: u64 = 1;
    pub const KILLED: u64 = 2;
}

/// Process states in `ProcInfo::state`.
pub mod proc_state {
    pub const RUNNING: u64 = 0;
    pub const ZOMBIE: u64 = 1;
}

/// Thread states in `ThreadInfo::state`.
pub mod thread_state {
    pub const READY: u64 = 0;
    pub const RUNNING: u64 = 1;
    pub const SLEEPING: u64 = 2;
    pub const BLOCKED: u64 = 3;
    pub const EXITED: u64 = 4;
}

/// Limits enforced by the kernel (see docs/syscalls.md).
pub mod limits {
    pub const MAX_PROCESSES: usize = 16;
    pub const MAX_THREADS_PER_PROCESS: usize = 1;
    pub const MAX_HANDLES: usize = 16;
    pub const MAX_IO: usize = 4096;
    pub const MAX_NAME: usize = 32;
    pub const MAX_ARGS: usize = 512;
    pub const PIPE_CAPACITY: usize = 4096;
    pub const MAX_HEAP_PAGES: u64 = 512;
    pub const STACK_PAGES: u64 = 8;
    pub const MAX_LIST: usize = 32;
}

/// Fixed userspace layout for programs loaded from the image registry.
pub mod layout {
    pub const IMAGE_BASE: u64 = 0x0000_0080_0000_0000;
    pub const IMAGE_END: u64 = 0x0000_0080_4000_0000;
    pub const ARGS_BASE: u64 = 0x0000_008f_0000_0000;
    pub const HEAP_BASE: u64 = 0x0000_0090_0000_0000;
    pub const STACK_TOP: u64 = 0x0000_00a0_0000_0000;
    pub const USER_END: u64 = 0x0000_0100_0000_0000;
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SpawnRequest {
    pub name_ptr: u64,
    pub name_len: u64,
    /// NUL-separated arguments (argv[0] is the program name, added by the kernel).
    pub args_ptr: u64,
    pub args_len: u64,
    /// Child handle 0/1/2 sources in the parent, or `handle::INHERIT`.
    pub stdin: i64,
    pub stdout: i64,
    pub stderr: i64,
    /// Requested privileges, masked by the parent's.
    pub privileges: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ExitInfo {
    pub pid: u64,
    pub kind: u64,
    pub status: u64,
    pub vector: u64,
    pub error: u64,
    pub rip: u64,
    pub address: u64,
}

pub const NAME_BYTES: usize = 16;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcInfo {
    pub pid: u64,
    pub parent: u64,
    pub state: u64,
    pub threads: u64,
    pub exit_status: u64,
    pub pages: u64,
    pub cpu_ticks: u64,
    pub privileges: u64,
    pub name: [u8; NAME_BYTES],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ThreadInfo {
    pub tid: u64,
    pub pid: u64,
    pub state: u64,
    pub switch_ins: u64,
    pub cpu_ticks: u64,
    pub name: [u8; NAME_BYTES],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SysInfo {
    pub abi_version: u64,
    pub uptime_ms: u64,
    pub ticks: u64,
    pub tick_hz: u64,
    pub usable_bytes: u64,
    pub free_frames: u64,
    pub processes: u64,
    pub threads: u64,
    pub context_switches: u64,
    pub version: [u8; 32],
    pub arch: [u8; 16],
    pub build_id: [u8; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MemInfo {
    pub usable_bytes: u64,
    pub total_frames: u64,
    pub free_frames: u64,
    pub kernel_heap_size: u64,
    pub kernel_heap_used: u64,
    pub process_pages: u64,
    pub caller_pages: u64,
    pub caller_heap_bytes: u64,
    // ABI v3 (PDX-008M): physical-memory totals. Sizes only, no addresses
    // beyond the highest managed MiB.
    /// RAM the firmware reported as usable.
    pub discovered_ram_bytes: u64,
    /// RAM the frame allocator manages (allocatable frames x 4 KiB).
    pub managed_bytes: u64,
    pub dma_free_frames: u64,
    pub dma32_free_frames: u64,
    pub normal_free_frames: u64,
    /// End of the highest managed frame, in MiB.
    pub highest_managed_mib: u64,
    /// CPU physical-address width (MAXPHYADDR).
    pub phys_bits: u64,
}

/// Bits in [`StorageInfo::flags`].
pub mod storage_flags {
    pub const READ_ONLY: u64 = 1 << 0;
    pub const FLUSH: u64 = 1 << 1;
}

/// Public snapshot of one block device. The model is NUL-padded ASCII.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StorageInfo {
    pub block_count: u64,
    pub block_size: u64,
    pub flags: u64,
    pub model: [u8; 40],
}

impl Default for StorageInfo {
    fn default() -> Self {
        Self {
            block_count: 0,
            block_size: 0,
            flags: 0,
            model: [0; 40],
        }
    }
}

const _: () = assert!(core::mem::size_of::<StorageInfo>() == 64);

/// Open flags, node kinds and limits of the first Paradox filesystem.
pub mod fs {
    pub const READ: u64 = 1;
    pub const WRITE: u64 = 2;
    pub const CREATE: u64 = 4;
    pub const EXCLUSIVE: u64 = 8;
    pub const TRUNCATE: u64 = 16;

    pub const FILE: u64 = 1;
    pub const DIRECTORY: u64 = 2;

    pub const MAX_NAME: usize = 32;
    pub const MAX_PATH: usize = 128;
    pub const MAX_FILE_SIZE: usize = 8192;
    pub const MAX_NODES: usize = 32;
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct FileStat {
    pub kind: u64,
    pub size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub stat: FileStat,
    pub name: [u8; fs::MAX_NAME],
}

const _: () = assert!(core::mem::size_of::<FileStat>() == 16);
const _: () = assert!(core::mem::size_of::<DirEntry>() == 48);

/// Trim a fixed NUL-padded name field.
pub fn name_str(bytes: &[u8]) -> &str {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..end]).unwrap_or("?")
}

/// Copy `text` into a fixed NUL-padded field, truncating.
pub fn fill_name<const N: usize>(text: &str) -> [u8; N] {
    let mut out = [0u8; N];
    let len = text.len().min(N);
    out[..len].copy_from_slice(&text.as_bytes()[..len]);
    out
}

/// Internal Paradox userspace image ("PXI1"), produced at build time from the
/// linked userspace programs. Temporary until PDX-011's executable loader.
pub mod image {
    pub const MAGIC: [u8; 4] = *b"PXI1";
    pub const HEADER_BYTES: usize = 24;
    pub const SEGMENT_BYTES: usize = 32;
    pub const MAX_SEGMENTS: usize = 8;
    pub const FLAG_READ: u32 = 1;
    pub const FLAG_WRITE: u32 = 2;
    pub const FLAG_EXEC: u32 = 4;
    // Header: magic[4] | u32 segment_count | u64 entry | u32 stack_pages | u32 reserved
    // Segment: u64 vaddr | u64 mem_size | u32 file_offset | u32 file_size | u32 flags | u32 reserved
}
