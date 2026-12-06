# Paradox syscall ABI (v3)

Status: implemented and tested in QEMU. v1 (PDX-007) calls are unchanged;
PDX-008 adds calls 5..22 and `VERSION` reported `2`. PDX-008M appends
physical-memory totals to `MemInfo` (discovered/managed RAM, free frames per
zone, highest managed MiB, MAXPHYADDR; sizes only, no addresses) and
`VERSION` now reports `3`; no call changes number or meaning. PDX-009 adds
`STORAGE_INFO` (23); PDX-010 adds file calls 24..27 as an additive extension.
The single source of truth for numbers, structures and limits is
`abi/src/lib.rs` (`paradox-abi`), used by both the kernel and `libparadox`.

## Calling convention

- `INT 0x80` (interrupt gate, DPL 3). Interrupts stay disabled inside the
  handler except while the caller is blocked or another thread runs.
- `RAX`: number in, result out. `RDI`, `RSI`, `RDX`: arguments.
- `RDX` out: second result for `IDS` (TID) and `UPTIME` (ticks).
- Results `>= 0` succeed; negative results are `-errno`.
- All other registers are preserved.

## Calls

| Nr | Name | Arguments | Result |
|---:|---|---|---|
| 0 | `VERSION` | - | ABI version (3) |
| 1 | `DEBUG_WRITE` | ptr, len | v1 COM1 log `[user pid=N] text`; 1..128 printable bytes |
| 2 | `YIELD` | - | 0 |
| 3 | `EXIT` | status 0..255 | does not return; `EINVAL` if status > 255 |
| 4 | `IDS` | - | PID; `RDX` = TID |
| 5 | `READ` | handle, ptr, len | bytes read (<= 1024); 0 = EOF; blocks |
| 6 | `WRITE` | handle, ptr, len | bytes written (<= 4096); pipes may block |
| 7 | `CLOSE` | handle | 0 |
| 8 | `SLEEP_MS` | ms (<= 600000) | 0, or `EINTR` if killed |
| 9 | `UPTIME` | - | ms since boot; `RDX` = ticks (~100 Hz) |
| 10 | `SPAWN` | `*SpawnRequest` | child PID |
| 11 | `WAIT` | pid (0 = any child), `*ExitInfo`, nonblocking | collected PID; `EAGAIN` (nonblocking), `ECHILD`, `EPOWER` (init) |
| 12 | `PROC_LIST` | `*ProcInfo`, max (<= 32) | count |
| 13 | `THREAD_LIST` | `*ThreadInfo`, max (<= 32) | count |
| 14 | `SYSINFO` | `*SysInfo` | 0 |
| 15 | `BRK` | new end (0 = query) | heap end; `ENOMEM` past 512 pages |
| 16 | `PIPE` | `*[u64; 2]` | 0; writes (read handle, write handle) |
| 17 | `POWER` | 0 shutdown / 1 reboot | 0 (request to init); init: does not return; needs `POWER` |
| 18 | `TTY_MODE` | 0 cooked / 1 raw | 0; needs `TTY_CONTROL` |
| 19 | `KILL` | pid | 0; caller's descendants or self, any with `TTY_CONTROL`; never PID 1 |
| 20 | `SET_FOREGROUND` | pid | 0; needs `TTY_CONTROL` |
| 21 | `MEMINFO` | `*MemInfo` | 0 |
| 22 | `DUP` | handle | new handle to the same object |
| 23 | `STORAGE_INFO` | index, `*StorageInfo` | 0, or `ENODEV` when the index is absent |
| 24 | `OPEN` | path ptr, path length, flags | file/directory handle |
| 25 | `STAT` | path ptr, path length, `*FileStat` | 0 |
| 26 | `MKDIR` | path ptr, path length | 0 |
| 27 | `READDIR` | directory handle, `*DirEntry` | 1 for an entry, 0 at end |

Structures (`repr(C)`, no padding): `SpawnRequest`, `ExitInfo`, `ProcInfo`,
`ThreadInfo`, `SysInfo`, `MemInfo`, `StorageInfo`, `FileStat`, and `DirEntry`
in `abi/src/lib.rs`.
`SpawnRequest` names the program (registry name, 1..32 bytes), NUL-separated arguments
(<= 512 bytes), the parent handles to install as child 0/1/2 (`-1` =
inherit the same number), and requested privileges (masked by the
parent's).

`StorageInfo` is a 64-byte record with `u64 block_count`, `u64 block_size`
(bytes), `u64 flags`, and a 40-byte NUL-padded ASCII model. Flags bit 0 means
read-only and bit 1 means flush is supported. Indices start at zero and
enumeration ends at `ENODEV`. The kernel validates the entire writable
output range before copying the record. All processes can use this call
to access public device metadata.

PDX-010 file and directory handles share the process handle table with
console and pipe handles. `OPEN` flags are `READ=1`, `WRITE=2`, `CREATE=4`,
`EXCLUSIVE=8`, and `TRUNCATE=16`; at least one access flag is required.
`CREATE` and `TRUNCATE` require `WRITE`, and `EXCLUSIVE` requires `CREATE`.
`READ` transfers up to 1,024 bytes from a file, and `WRITE` up to 4,096
bytes; both advance the open description's shared cursor. `CLOSE` releases
a reference and `DUP` shares the same cursor. `READDIR` advances a directory
description by one entry. File size and format limits, fixture requirements,
and persistence behavior are documented in [filesystem.md](filesystem.md).

## Errors

`EPERM 1`, `ENOENT 2` (no such program or path), `ESRCH 3`, `EINTR 4`,
`EIO 5`, `E2BIG 7`, `EBADF 9`, `ECHILD 10`,
`EAGAIN 11` (resource limit / nonblocking), `ENOMEM 12`, `EFAULT 14`,
`EEXIST 17`, `ENODEV 19`, `ENOTDIR 20`, `EISDIR 21`, `EINVAL 22`,
`EMFILE 24`, `EFBIG 27`, `ENOSPC 28`, `EPIPE 32`, `ENAMETOOLONG 36`,
`ENOSYS 38`
(unknown number), `EPOWER 200` (init only).
v1 used `-14`, `-22`, `-38` for the same meanings.

## Pointer rules

Every pointer argument is checked before anything is copied or any effect
happens:

1. `ptr + len` must not overflow and must be canonical;
2. the range must lie in the caller's private user range
   (`0x80_0000_0000..0x100_0000_0000` for registry programs; PDX-007 demo
   processes keep their data/stack-only rule);
3. every page must be present with effective `USER`; outputs also need
   `WRITABLE` (a code or rodata page is rejected as an output buffer);
4. copies go through the kernel physical-window alias of each validated
   frame, never through the raw user pointer.

Failures return `EFAULT`; the kernel never faults on a user pointer.
`utest attack` (bad-pointer) checks kernel addresses, the kernel image,
NULL, wrap-around, unmapped pages and code-page outputs.

## Handles

Integers 0..15 per process; userspace never sees kernel pointers. Kinds:
console input, console output, console error, pipe read end, pipe write end.
Children inherit 0/1/2 unless redirected in `SpawnRequest`. Closing the last
writer of a pipe gives readers EOF; writing with no readers is `EPIPE`.
