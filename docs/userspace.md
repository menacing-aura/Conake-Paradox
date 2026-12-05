# Paradox userspace foundation (PDX-008)

Status: implemented and tested in QEMU (`-machine pc`, BIOS, one CPU, 128 MiB)
in debug and release. Not tested on real hardware.

## Boot sequence

```text
GRUB -> kernel -> memory -> heap -> interrupts -> scheduler
     -> boot self-tests (PDX-004..007, unchanged)
     -> console (VGA terminal + COM2 mirror)
     -> process subsystem -> paradox-init (PID 1) -> Paradox Shell
```

Console (VGA and COM2):

```text
CONAKE PARADOX OS

Paradox Kernel v0.0.1 (x86_64)
Kernel entered successfully.
Memory initialized: 126 MiB usable
Heap initialized
Interrupts initialized
Scheduler initialized
Userspace initialized (11 programs)

Starting paradox-init...
paradox-init: running as PID 1
Starting Paradox Shell...

Paradox Shell 0.1
Type "help" for commands.

paradox> _
```

COM1 stays the kernel diagnostic log (all PDX-002..007 markers unchanged).
COM2 mirrors the console byte stream; it is probed at boot and skipped when
absent, so the older single-serial QEMU tests are unaffected.

## Pieces

| Piece | Where | Notes |
|---|---|---|
| ABI constants/structs | `abi/` (`paradox-abi`) | shared verbatim by kernel and userspace |
| Runtime (`libparadox`) | `user/src/lib.rs` | `_start`, syscall wrappers, `print!`, args, brk allocator, panic -> exit 101 |
| Programs | `user/src/bin/*.rs` | init, shell, hello, sysinfo, meminfo, uptime, calc, bench, procdemo, wc, utest |
| Image packer | `kernel/build.rs` | builds `user/` (same profile), ELF -> PXI1, embeds registry |
| Registry + loader | `kernel/src/process/image.rs`, `process/mod.rs` | validates PXI1, maps segments W^X |
| Process table/lifecycle | `kernel/src/process/mod.rs` | PIDs, parents, exit/crash/kill, WAIT, release |
| Handles / pipes | `process/handle.rs`, `process/pipe.rs` | integer handles, bounded blocking pipe |
| Wait queues | `kernel/src/sched/wait.rs` | block/wake without lost wake-ups |
| Console/TTY | `kernel/src/console.rs`, `keyboard.rs` | VGA terminal, COM2, cooked/raw line discipline |
| Power | `arch/x86_64/power.rs` | QEMU ACPI PM1a power-off, 8042 reset |

## Program registry and PXI1 images

Programs are still embedded in the kernel image. `kernel/build.rs` builds
the `user/` workspace for `x86_64-unknown-none` (PIC code linked static, non-PIE, at
`0x80_0000_0000` with `user/link.ld`) and converts each ELF into a PXI1
image: header (magic, segment count, entry, stack pages) plus segments
(vaddr, memory size, file bytes, R/W/X). The build rejects dynamic
executables, unaligned or out-of-range segments and W+X segments; the kernel
re-validates every field before loading. PXI1 is an internal description,
not the future `.pdx` format; PDX-011 replaces it with a real loader.

Building needs a host C toolchain linker for build scripts (`cc`), as any
Cargo build script does.

## Process address space (registry programs)

| Range | Mapping |
|---|---|
| `0x80_0000_0000 ..` | image segments: text R+X, rodata R, data/bss R+W (NX) |
| `0x8f_0000_0000` | args page, read-only: `u64 len` then `name\0arg\0...` |
| `0x90_0000_0000 ..` | heap via BRK, R+W NX, at most 512 pages (2 MiB) |
| `0x9f_ffff_8000 .. 0xa0_0000_0000` | stack, 8 pages R+W NX; the page below stays unmapped |

All of it lives in P4 slot 1, private to the process (PDX-007 design). The
shared kernel slots stay supervisor-only, so user code faults on kernel
image (higher half and old low address), direct-map and retired identity
addresses (`utest attack` proves it).

## Processes

- PID 1 is reserved for `paradox-init`; later PIDs count up from 2.
- A process has: name, parent PID, privileges, address space, handle table,
  live-thread count, exit record, CPU ticks, page count.
- Outcomes: exited (status 0..255), crashed (vector, error, RIP, CR2; status
  128+vector), killed (status 137).
- When its last thread ends the process becomes a zombie: handles close at
  once, the address space (every page and page table) is freed when the
  thread is reaped, and children are re-parented to init. `WAIT` collects the
  zombie and removes it from the table. `utest spawnloop 20` checks that free
  frames and kernel-heap bytes return exactly to baseline.
- PDX-007 demo processes stay outside the table (kernel-owned, no waiter).

## Console / TTY

- Output: full-screen VGA terminal (scrolling, hardware cursor, `\b`, `\r`,
  `\t`, `ESC[2J`, `ESC[H`, `ESC[K`, `ESC[nC/D`, a few colors; stderr in red)
  mirrored to COM2 (115200 8N1).
- Input: keyboard IRQ -> `keyboard::Decoder` (US layout, Shift, Caps Lock,
  Ctrl, arrows/Home/End/Delete) -> line discipline -> READ wait queue.
- COOKED (default): kernel line editing with echo, Backspace, Ctrl+U, Ctrl+D
  (EOF on an empty line); READ returns at most one line.
- RAW: bytes unechoed, arrows as `ESC [ A..D`, Home/End `ESC [ H/F`,
  Delete `ESC [ 3 ~`. The shell uses RAW for its own editor and switches the
  console back to COOKED while a foreground program runs.
- Foreground: the shell marks the program it waits for; Ctrl+C kills the
  foreground process unless that process owns RAW mode (then it gets 0x03).

## Shell (Paradox Shell 0.1)

Line editor: insert at cursor, Backspace, Delete, Left/Right, Home/End
(also Ctrl+A/E), Up/Down history (32 entries), Ctrl+C cancels the line,
Ctrl+L clears. Tokenizer: whitespace, `"double"` (with `\` escapes and `$?`),
`'single'`, `\` escapes, `$?` = last status, `|` pipes two programs.

Builtins: `help echo clear version uname [-a] about pid tid uptime mem diskinfo ps
threads sleep N[ms|s] history programs kill PID run PROGRAM exit [N]
shutdown reboot crash-test`, plus `panic-test` in debug builds. Any other
word runs the registry program of that name in the foreground; the shell
prints crash reports such as
`Process 49 crashed: page fault at 0x0 (rip=0x8000001af2, error=0x5)`.

`diskinfo` reports read-only block-device metadata through ABI v2
`STORAGE_INFO`. See [storage.md](storage.md).

## Init

`paradox-init` (PID 1, all privileges) starts the shell with all privileges,
reaps every child and adopted orphan, restarts the shell up to 3 times, and
carries out power requests: a privileged process calls `POWER`, the kernel
wakes init's `WAIT` with `EPOWER`, init kills every other process, reaps
them, then calls `POWER` itself, which the kernel performs (QEMU ACPI
power-off, or 8042 reset for reboot; halt if neither works).

## Wait queues

`sched::wait::WaitQueue::wait_until(cond)` checks `cond` with interrupts
disabled and blocks in the same critical section, so no wake-up is lost.
Used by console READ, pipe read/write, WAIT, and kernel `join` (which no
longer polls). Sleeps use a deadline-ordered sleep queue in the scheduler.
Killing a process wakes its blocked/sleeping threads; they return `EINTR`
and exit at the next kernel exit to ring 3.

## Limits (enforced)

16 processes, 1 thread per process, 16 handles per process, 4096 bytes per
WRITE call (1024 per READ), 32-byte program names, 512-byte argument blocks,
4096-byte pipe buffers, 512 heap pages, 8 stack pages, 32 entries per list
call. Kernel-wide: 32 threads, 64 kernel stacks (PDX-006).

## Privileges

`POWER` (shutdown/reboot) and `TTY_CONTROL` (console mode, foreground, kill
non-descendants). A child receives at most what its parent asks for and has.
init and the shell hold both; programs the shell runs hold none. No user
process can reach I/O ports (IOPL 0), map physical memory, or change CR3.

## Tests

`tools/test-shell.py` (and `--reboot`); see README. It types through the QMP
PS/2 keyboard and checks COM2. Highlights: PID 1, ring-3 shell, idle HLT with
IF=1 while the shell blocks in READ, quoting, `$?`, registry programs,
pipes, user heap, `utest isolation` (same VA, separate frames), `utest
attack` (17 malicious actions on PDX-008M: kernel read/write, exec stack/heap, write
code, I/O port, CLI, bad syscall, kernel/unmapped pointers, unprivileged
shutdown, heap limit, process bomb, direct-map read, retired identity read, old low image read, VGA MMIO window read), crash report, Ctrl+C on a spinning
program (preemption), line editing and history, `utest spawnloop 20` with
zero frame and heap leak, no zombies after the session, then shutdown or
reboot through init.

## Known limitations

- QEMU only; power-off uses QEMU's PM1a ports without ACPI table parsing.
- One thread per process; no thread-create syscall; no FPU/SSE state
  (userspace is soft-float like the kernel).
- The heap only grows; freed memory is reused inside the process.
- Pipes only between processes started with handle redirection (no named
  pipes); `|` joins exactly two programs.
- No signals beyond kill; Ctrl+C kills rather than notifies.
- COM2 and VGA output hold an `IrqLock` per 128-byte chunk.
- PDX-008H retired the identity window: a userspace null-pointer fault now
  reports `error=0x4` (not present). Since PDX-008HH nothing kernel-owned
  remains in the lower half: the image lives at 0xffffffff80100000,
  supervisor-only (docs/memory.md).
- New top-level kernel mappings created after a process exists would not
  appear in that process's root (kernel P4 entries are copied at creation).
