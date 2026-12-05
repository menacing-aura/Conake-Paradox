# Paradox processes and userspace (PDX-007)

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
| `0x0000008000000000` | 4 KiB | executable, ring 3, read/execute, NX |
| `0x0000008000001000` | 4 KiB | data, ring 3, read/write, NX |
| `0x0000008000002000` | 4 KiB | unmapped guard |
| `0x0000008000003000` | 4 KiB | user stack, read/write, NX |

Each address space shares P4 slots for kernel high mappings and supervisor-only
bootstrap identity mappings, while P4 slot 1 is private to userspace. Kernel
heap, kernel stacks, kernel code/data, page tables, physical-memory window, and
bootstrap identity mappings never receive `USER` permissions in the process
address space.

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

- Fixed-page process layout and one initial thread.
- No userspace loader or dynamic executable format.
- No FPU/SSE state save/restore.
- No general userspace heap or process creation ABI.
- Single CPU only.
