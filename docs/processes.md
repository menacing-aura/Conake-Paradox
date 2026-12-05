# Paradox processes and userspace (PDX-007, extended by PDX-008)

PDX-008 adds registry-loaded programs, the process table, WAIT, handles,
pipes, BRK heaps, limits and power control; see docs/userspace.md. The
PDX-007 sections below still describe the ring-3 entry, CR3/RSP0 switching
and the fixed-layout demo processes, which are unchanged.

Status: implemented and tested in QEMU (`-machine pc`, BIOS, one CPU) in debug
and release. Not tested on real hardware.

## Model

- A process owns a PID and an independent x86_64 P4 address space.
- A scheduler thread owns a TID, a guarded kernel stack, and an optional
  `Arc<Process>`. Kernel threads continue to have no process.
- Processes may own multiple threads, while every thread remains the scheduled
  unit.
- PIDs and TIDs are unique, nonzero identifiers for userspace-visible output
  and diagnostics.

## Virtual layout

The initial fixed-layout process image is:

| Address | Size | Mapping |
|---|---:|---|
| `0x0000008000000000` | 4 KiB | ring 3, read/execute, NX clear |
| `0x0000008000001000` | 4 KiB | data, ring 3, read/write, NX |
| `0x0000008000002000` | 4 KiB | unmapped guard |
| `0x0000008000003000` | 4 KiB | user stack, read/write, NX |

Each address space shares the kernel's upper-half P4 slots (256..511,
including the supervisor-only kernel image at 0xffffffff80100000 in slot
511), while P4 slot 1 is private to userspace. (Before PDX-008H, slot 0 was
the whole 0..1 GiB bootstrap identity map; PDX-008H reduced it to the kernel
image, and PDX-008HH moved the image to the higher half, so slot 0 is now
empty. See docs/memory.md.) Kernel heap,
kernel stacks, kernel code/data, page tables and the direct map never receive
`USER` permissions in the process address space.

## Ring 3 transition

The GDT contains ring-3 code/data selectors and a 64-bit TSS. A user thread
starts at `IRETQ` with an `RIP`/`RSP` frame and `CS=0x23`, `SS=0x33`. The
thread's scheduler-owned kernel stack is recorded as TSS `RSP0`; the scheduler
updates `RSP0` on every incoming thread switch. Kernel threads restore the
bootstrap `RSP0` fallback.

## CR3 switching

When schedule changes from one thread to another, it selects the incoming
thread's process root or the kernel root, writes `CR3`, updates TSS `RSP0`, then
switches the saved context. TLB entries are invalidated naturally by root
switching for non-global mappings. Switching back to idle restores the kernel
root.

## Fault isolation

Ring-3 exceptions including `#PF`, `#GP`, and `#UD` are detected from the
interrupt frame and terminate only the current user thread through the scheduler.
Kernel faults remain fatal. Recovery threads continue after an intentional
user fault.

Known limitations:

- One thread per process (PDX-008 limit).
- No dynamic executable format (PXI1 registry images only; PDX-011).
- No FPU/SSE state save/restore.
- Single CPU only.
