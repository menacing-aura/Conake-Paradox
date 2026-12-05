# Paradox scheduler and kernel threads (PDX-006 + PDX-007)

Status: PDX-006 implemented and tested in QEMU (`-machine pc`, BIOS, one CPU)
in debug and release. PDX-007 adds process/thread integration and ring-3
execution. Not tested on real hardware.

## Model

- A **kernel thread** is the unit of scheduling: an id, a name, a state
  (`Ready`, `Running`, `Sleeping { until }`, `Exited`), a saved stack pointer,
  and its own guarded kernel stack. All threads run in ring 0 in the single
  kernel address space.
- Thread 0 is **idle**: the bootstrap context adopted by `sched::init()`. It
  keeps the bootstrap stack, reaps exited threads, and executes `sti; hlt`.
  It runs only when no other thread is ready.
- Policy: **round-robin**, quantum `QUANTUM_TICKS = 2` PIT ticks (~20 ms at
  ~100 Hz). The next thread is the first `Ready` slot after the current one;
  idle is the fallback.

API (`kernel/src/sched/mod.rs`): `init`, `spawn(name, fn(usize), arg)`,
`yield_now`, `sleep_ticks`, `exit`, `join`, `reap`, `state_of`, `stats_of`,
`current_id`, `ticks`, `print_line`.

## Preemption and context switch

```text
PIT IRQ0 -> interrupt stub (saves caller-saved GPRs + CPU frame on the
            current thread's stack) -> dispatch -> pit::tick, EOI
         -> sched::timer_tick: wake sleepers; if quantum used up (or idle
            is running and work is ready) -> schedule(preempted)
         -> context::switch(&old.saved_rsp, new.saved_rsp)
```

`arch/x86_64/context.rs` saves only RFLAGS and the SysV callee-saved registers
(RBX, RBP, R12-R15) because the switch is always entered through a normal
call; the interrupt stub has already saved everything else for a preempted
thread. The preempted thread later resumes inside `schedule`, returns through
the IRQ path and IRETQs. A new thread's stack is pre-built so the first switch
"returns" into `paradox_thread_trampoline`, which calls `sched::thread_entry`
(enables interrupts, runs the entry function, then `exit()`).

The kernel target is soft-float and uses no FP/SIMD registers, so no FPU/SSE
state is saved. When user mode arrives (PDX-007) user FPU state must be saved
(XSAVE or lazy) on switch.

## Locking and interrupt rules

- All scheduler state sits behind one `IrqLock` (interrupts off while held).
  Every switch happens with interrupts disabled and with the lock released,
  so no thread ever blocks while holding it.
- Lock order: scheduler lock may be held while taking the heap lock (thread
  table `Vec` is pre-sized to `MAX_THREADS = 32`, so it does not grow).
  Stacks are created before, and freed after, the scheduler lock is held.
- `print_line` writes a whole line with interrupts disabled so preemption and
  IRQ output cannot split it. At 38400 baud a long line keeps interrupts off
  for milliseconds; a buffered console is future work.

## Kernel stacks

`sched/stack.rs`: region `0xffff_e000_0000_0000`, 64 slots of 32 KiB. Each
slot = 16 KiB unmapped guard (low) + 16 KiB stack (4 frames, RW, NX,
supervisor, zeroed). Overflow touches the guard, the #PF cannot be pushed on
the same stack and escalates to #DF on the PDX-003 IST1 stack, which reports
on COM1 and halts. Exited threads' stacks are unmapped and their frames
returned to the PDX-004 allocator by `reap` (from idle, or any thread).
Intermediate page tables of the region are retained (PDX-004 behavior).

## Verification

Boot self-test thread `sched-test` (`sched/selftest.rs`) and
`tools/test-scheduler.py` (3 boots per run by default):

1. `yield_now` with nothing else ready returns to the same thread.
2. Stack layout: guard pages unmapped, stack pages RW/NX/supervisor.
3. Cooperative: A, B, C print `[thread X] tick N` and sleep 2 ticks; the
   order must be exactly A1 B1 C1 A2 B2 C2 A3 B3 C3.
4. Preemption: D and E spin for 20 ticks without yielding; both must make
   progress and each must be preempted at least twice by the timer.
5. Lifecycle: all 5 threads exit and are reaped; free-frame count returns to
   its value before they were spawned.
6. Kernel stays alive: HLT idle with IF=1, keyboard IRQ still decoded.

`--stack-overflow` (image built with `--stack-overflow`): after the self-test
passes, a thread recurses into its guard page; expected
`fatal exception: double fault vector=8 error=0x0` and halt with IF=0.

## PDX-008 additions

- `State::Blocked` and `sched::wait::WaitQueue` (block/wake without lost
  wake-ups); `join` now blocks on the thread-exit queue instead of polling.
- Sleeping threads sit in a deadline-ordered sleep queue drained by the timer.
- Per-thread CPU ticks; `kill_process_threads` marks a process's threads and
  wakes blocked/sleeping ones; they exit at the next return to ring 3.
- `reschedule_if_idle` lets the keyboard IRQ switch straight to a woken
  thread instead of waiting for the next tick.

## Intended process model (input to PDX-007; implemented there, see docs/processes.md)

Recorded now per the critic backlog so the scheduler does not harden around
the wrong shape:

- A **process** will be an isolated address space (its own P4 sharing the
  kernel's higher half), a capability/handle table, and one or more threads.
  Threads stay the only scheduled entity; the scheduler will switch CR3 when
  the incoming thread belongs to a different process.
- Every thread, user or kernel, keeps its own kernel stack. On switch to a
  user thread the TSS RSP0 must be set to that thread's kernel stack top
  (today RSP0 is a single static stack and is unused because nothing runs in
  ring 3).
- User mappings use `PageFlags::USER`; kernel mappings never do. The
  bootstrap identity alias below 1 GiB must be removed from user address
  spaces before any user code runs (PDX-004 migration plan).
- Syscall entry (SYSCALL/SYSRET or an interrupt gate) is a narrow, versioned
  boundary; arguments are validated against the caller's address space and
  handles. The ABI is to be designed in PDX-007, not inferred from today's
  kernel-internal APIs, which are not a stable interface.

## Limitations and QEMU-specific assumptions

- Single CPU: no per-CPU run queues, no IPIs, no SMP-safe locking proof.
- PIT/8259 timer at ~100 Hz is the only preemption source (no APIC timer,
  no tickless idle). Sleep granularity is one tick.
- No priorities, no blocking primitives beyond sleep/join (no wait queues,
  mutexes, or condition variables yet); `join` polls once per tick.
- Fixed limits: 32 threads, 64 stack slots, 16 KiB stacks.
- Threads are not killable from outside; a thread ends by returning or
  calling `exit`.
- Thread `Box`es live on the 1 MiB PDX-005 heap.
