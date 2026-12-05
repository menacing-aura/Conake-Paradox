//! PDX-006 preemptive round-robin scheduler for kernel threads.
//!
//! Model: every thread runs in ring 0 in the single kernel address space and
//! owns a guarded kernel stack (`stack.rs`). There are no processes, user
//! mode, or syscalls yet (PDX-007). The bootstrap context becomes thread 0,
//! the idle thread, which only runs when nothing else is ready.
//!
//! Preemption: the PIT timer IRQ calls [`timer_tick`] after EOI. It wakes
//! sleepers and, when the running thread has used its quantum (or idle is
//! running and work is ready), switches threads from inside the IRQ. The
//! interrupted thread resumes later inside the same IRQ and returns with
//! IRETQ. Threads may also block voluntarily with [`yield_now`],
//! [`sleep_ticks`], [`join`] and [`exit`].
//!
//! Locking: all scheduler state is behind one `IrqLock`. Every path that
//! switches runs with interrupts disabled and releases the lock before the
//! switch, so a thread never sleeps holding it.

pub mod selftest;
pub mod stack;
pub mod wait;

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::x86_64::{self as arch, context};
use crate::process::Process;
use crate::serial::Serial;
use crate::sync::IrqLock;
use stack::{KernelStack, StackError};

/// Timer ticks (PIT, ~100 Hz) a thread may run before it is preempted.
pub const QUANTUM_TICKS: u32 = 2;
/// Upper bound on live threads, including idle.
pub const MAX_THREADS: usize = 32;

pub type ThreadId = u64;
pub type ThreadEntry = fn(usize);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Ready,
    Running,
    Sleeping {
        until: u64,
    },
    /// Waiting on a `WaitQueue` (PDX-008).
    Blocked,
    Exited,
}

struct Thread {
    id: ThreadId,
    name: &'static str,
    state: State,
    /// Saved stack pointer while not running.
    saved_rsp: u64,
    /// Owned for its `Drop` (unmap + free). `None` for idle, which keeps
    /// running on the bootstrap stack.
    _stack: Option<KernelStack>,
    process: Option<Arc<Process>>,
    /// Times this thread was switched in.
    switch_ins: u64,
    /// Times this thread was switched out by the timer (not voluntarily).
    preemptions: u64,
    /// Timer ticks during which this thread was running.
    cpu_ticks: u64,
    /// Set by `kill_process`; the thread exits at its next kernel exit point.
    killed: bool,
}

struct Scheduler {
    threads: Vec<Option<Box<Thread>>>,
    current: usize,
    next_id: ThreadId,
    slice_left: u32,
    switches: u64,
    /// Sleeping threads ordered by wake-up tick (the sleep timer queue).
    sleepers: Vec<(u64, ThreadId)>,
}

static SCHEDULER: IrqLock<Option<Scheduler>> = IrqLock::new(None);
static STARTED: AtomicBool = AtomicBool::new(false);
static TICKS: AtomicU64 = AtomicU64::new(0);
/// Serializes whole lines from threads so preemption cannot split them.
static PRINT_LOCK: IrqLock<()> = IrqLock::new(());

/// Print one line atomically with respect to preemption and IRQ output.
pub fn print_line(args: core::fmt::Arguments<'_>) {
    let _guard = PRINT_LOCK.lock();
    let _ = Serial.write_fmt(args);
    crate::serial::write_str("\n");
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpawnError {
    NotInitialized,
    TooManyThreads,
    Stack(StackError),
}

/// Adopt the current (bootstrap) context as thread 0, "idle".
/// Call once with interrupts disabled, after the heap is ready.
pub fn init() {
    let mut threads = Vec::with_capacity(MAX_THREADS);
    threads.push(Some(Box::new(Thread {
        id: 0,
        name: "idle",
        state: State::Running,
        saved_rsp: 0,
        _stack: None,
        process: None,
        switch_ins: 1,
        preemptions: 0,
        cpu_ticks: 0,
        killed: false,
    })));
    *SCHEDULER.lock() = Some(Scheduler {
        threads,
        current: 0,
        next_id: 1,
        slice_left: QUANTUM_TICKS,
        switches: 0,
        sleepers: Vec::with_capacity(MAX_THREADS),
    });
    STARTED.store(true, Ordering::Release);
    crate::serial::write_str(
        "[paradox] scheduler initialized (round-robin, quantum=2 ticks, 16 KiB stacks + 16 KiB guard)\n",
    );
}

/// Create a ready kernel thread running `entry(arg)`.
pub fn spawn(name: &'static str, entry: ThreadEntry, arg: usize) -> Result<ThreadId, SpawnError> {
    if !STARTED.load(Ordering::Acquire) {
        return Err(SpawnError::NotInitialized);
    }
    let stack = KernelStack::new().map_err(SpawnError::Stack)?;
    // SAFETY: the stack is freshly mapped, writable and unused.
    let saved_rsp = unsafe { context::prepare_stack(stack.top(), entry as usize, arg) };
    let mut thread = Some(Box::new(Thread {
        id: 0,
        name,
        state: State::Ready,
        saved_rsp,
        _stack: Some(stack),
        process: None,
        switch_ins: 0,
        preemptions: 0,
        cpu_ticks: 0,
        killed: false,
    }));

    let mut guard = SCHEDULER.lock();
    let scheduler = guard.as_mut().ok_or(SpawnError::NotInitialized)?;
    let id = scheduler.next_id;
    if let Some(new) = thread.as_mut() {
        new.id = id;
    }
    if let Some(slot) = scheduler.threads.iter_mut().find(|slot| slot.is_none()) {
        *slot = thread.take();
    } else if scheduler.threads.len() < MAX_THREADS {
        scheduler.threads.push(thread.take());
    }
    if thread.is_some() {
        drop(guard);
        return Err(SpawnError::TooManyThreads); // `thread` drops its stack here.
    }
    scheduler.next_id += 1;
    Ok(id)
}

/// Create a scheduled ring-3 thread owned by `process`.
pub fn spawn_user(
    name: &'static str,
    process: Arc<Process>,
    entry: u64,
    user_stack_top: u64,
) -> Result<ThreadId, SpawnError> {
    if !STARTED.load(Ordering::Acquire) {
        return Err(SpawnError::NotInitialized);
    }
    let stack = KernelStack::new().map_err(SpawnError::Stack)?;
    // SAFETY: the stack is freshly mapped and unused.
    let saved_rsp =
        unsafe { context::prepare_user_stack(stack.top(), entry, user_stack_top, process.root()) };
    let mut thread = Some(Box::new(Thread {
        id: 0,
        name,
        state: State::Ready,
        saved_rsp,
        _stack: Some(stack),
        process: Some(process),
        switch_ins: 0,
        preemptions: 0,
        cpu_ticks: 0,
        killed: false,
    }));

    let mut guard = SCHEDULER.lock();
    let scheduler = guard.as_mut().ok_or(SpawnError::NotInitialized)?;
    let id = scheduler.next_id;
    if let Some(new) = thread.as_mut() {
        new.id = id;
    }
    if let Some(slot) = scheduler.threads.iter_mut().find(|slot| slot.is_none()) {
        *slot = thread.take();
    } else if scheduler.threads.len() < MAX_THREADS {
        scheduler.threads.push(thread.take());
    }
    if thread.is_some() {
        drop(guard);
        return Err(SpawnError::TooManyThreads);
    }
    scheduler.next_id += 1;
    Ok(id)
}

/// Pick the next thread and switch to it. Interrupts must be disabled.
/// `preempted` records that the outgoing thread did not give up the CPU.
fn schedule(preempted: bool) {
    let (save, next, next_root, next_rsp0) = {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            return;
        };
        let current = scheduler.current;
        let count = scheduler.threads.len();
        // Round-robin after the current slot; idle (slot 0) only as fallback.
        let candidate = (1..=count)
            .map(|offset| (current + offset) % count)
            .find(|&index| {
                index != 0
                    && matches!(
                        scheduler.threads[index].as_ref().map(|thread| thread.state),
                        Some(State::Ready) | Some(State::Running)
                    )
            });
        let next = candidate.unwrap_or(0); // Slot 0 is idle.

        if let Some(outgoing) = scheduler.threads[current].as_mut() {
            if outgoing.state == State::Running {
                outgoing.state = State::Ready;
                if preempted && next != current {
                    outgoing.preemptions += 1;
                }
            }
        }
        scheduler.slice_left = QUANTUM_TICKS;
        if next == current {
            if let Some(thread) = scheduler.threads[current].as_mut() {
                thread.state = State::Running;
            }
            return;
        }

        scheduler.current = next;
        scheduler.switches += 1;
        let incoming = scheduler.threads[next]
            .as_mut()
            .unwrap_or_else(|| panic!("scheduler picked an empty slot"));
        incoming.state = State::Running;
        incoming.switch_ins += 1;
        let next_rsp = incoming.saved_rsp;
        let next_root = incoming
            .process
            .as_ref()
            .map_or(crate::arch::x86_64::paging::kernel_root_phys(), |process| {
                process.root()
            });
        let next_rsp0 = incoming._stack.as_ref().map(|stack| stack.top());
        let save: *mut u64 = match scheduler.threads[current].as_mut() {
            Some(outgoing) => &mut outgoing.saved_rsp,
            None => panic!("current thread slot is empty"),
        };
        (save, next_rsp, next_root, next_rsp0)
    };
    crate::arch::x86_64::paging::switch_root(next_root);
    // SAFETY: the incoming kernel stack belongs to the selected thread and is
    // mapped supervisor-only. None selects the idle bootstrap fallback.
    unsafe { crate::arch::x86_64::set_rsp0(next_rsp0) };
    // SAFETY: interrupts are disabled (caller contract); the lock is
    // released; `save` points into a boxed Thread that cannot be reaped while
    // it is current; `next` was saved by a switch or by prepare_stack.
    unsafe { context::switch(save, next) };
}

/// Run `f` with interrupts disabled, then restore the previous state.
fn without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    let enabled = arch::disable_interrupts_saved();
    let result = f();
    arch::restore_interrupts(enabled);
    result
}

/// Called from the timer IRQ after EOI, with interrupts disabled.
pub fn timer_tick() {
    let now = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    if !STARTED.load(Ordering::Acquire) {
        return;
    }
    let preempt = {
        let mut guard = SCHEDULER.lock();
        let Some(scheduler) = guard.as_mut() else {
            return;
        };
        let current = scheduler.current;
        if let Some(thread) = scheduler.threads[current].as_mut() {
            thread.cpu_ticks += 1;
        }
        // Expired sleepers sit at the front of the deadline-ordered queue.
        let expired = scheduler
            .sleepers
            .partition_point(|&(until, _)| until <= now);
        for (_, id) in scheduler.sleepers.drain(..expired).collect::<Vec<_>>() {
            if let Some(thread) = find_mut(scheduler, id) {
                if matches!(thread.state, State::Sleeping { .. }) {
                    thread.state = State::Ready;
                }
            }
        }
        if scheduler.current == 0 {
            any_ready(scheduler)
        } else {
            scheduler.slice_left = scheduler.slice_left.saturating_sub(1);
            scheduler.slice_left == 0
        }
    };
    if preempt {
        schedule(true);
    }
}

fn any_ready(scheduler: &Scheduler) -> bool {
    scheduler
        .threads
        .iter()
        .flatten()
        .any(|thread| thread.id != 0 && thread.state == State::Ready)
}

fn find_mut(scheduler: &mut Scheduler, id: ThreadId) -> Option<&mut Thread> {
    scheduler
        .threads
        .iter_mut()
        .flatten()
        .find(|thread| thread.id == id)
        .map(|thread| &mut **thread)
}

/// From an IRQ handler after EOI: if idle is running and a wake-up made a
/// thread ready, switch now instead of waiting for the next timer tick.
pub fn reschedule_if_idle() {
    if !STARTED.load(Ordering::Acquire) {
        return;
    }
    let switch = {
        let guard = SCHEDULER.lock();
        guard
            .as_ref()
            .is_some_and(|scheduler| scheduler.current == 0 && any_ready(scheduler))
    };
    if switch {
        schedule(false);
    }
}

/// Make a blocked or sleeping thread ready (wait-queue wake-up).
pub(crate) fn wake(id: ThreadId) {
    let mut guard = SCHEDULER.lock();
    if let Some(thread) = guard.as_mut().and_then(|scheduler| find_mut(scheduler, id)) {
        if thread.state == State::Blocked {
            thread.state = State::Ready;
        }
    }
}

/// Mark the current thread blocked; the caller must have interrupts
/// disabled and call `block_current_and_switch` next (see `wait.rs`).
fn block_current_and_switch() {
    with_current(|thread| thread.state = State::Blocked);
    schedule(false);
}

/// Whether the current thread has been asked to terminate.
pub fn current_killed() -> bool {
    with_current(|thread| thread.killed)
}

/// Ask every thread of process `pid` to terminate: blocked and sleeping
/// threads are woken so they notice. Returns how many threads were marked.
pub(crate) fn kill_process_threads(pid: u64) -> usize {
    let mut guard = SCHEDULER.lock();
    let Some(scheduler) = guard.as_mut() else {
        return 0;
    };
    let mut marked = 0;
    for thread in scheduler.threads.iter_mut().flatten() {
        if thread
            .process
            .as_ref()
            .is_some_and(|process| process.id() == pid)
            && thread.state != State::Exited
        {
            thread.killed = true;
            if matches!(thread.state, State::Blocked | State::Sleeping { .. }) {
                thread.state = State::Ready;
            }
            marked += 1;
        }
    }
    marked
}

/// Snapshot of every live thread for THREAD_LIST: (tid, pid, state, switches, ticks, name).
pub(crate) fn thread_snapshot(out: &mut Vec<(ThreadId, u64, State, u64, u64, &'static str)>) {
    let guard = SCHEDULER.lock();
    if let Some(scheduler) = guard.as_ref() {
        for thread in scheduler.threads.iter().flatten() {
            if out.len() == out.capacity() {
                break;
            }
            out.push((
                thread.id,
                thread.process.as_ref().map_or(0, |process| process.id()),
                thread.state,
                thread.switch_ins,
                thread.cpu_ticks,
                thread.name,
            ));
        }
    }
}

/// Ticks since the scheduler's timer hook first ran.
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

pub fn current_id() -> ThreadId {
    with_current(|thread| thread.id)
}

pub fn current_process() -> Option<Arc<Process>> {
    with_current(|thread| thread.process.clone())
}

fn with_current<R>(f: impl FnOnce(&mut Thread) -> R) -> R {
    let mut guard = SCHEDULER.lock();
    let scheduler = guard
        .as_mut()
        .unwrap_or_else(|| panic!("scheduler not initialized"));
    let current = scheduler.current;
    let thread = scheduler.threads[current]
        .as_mut()
        .unwrap_or_else(|| panic!("current thread slot is empty"));
    f(thread)
}

/// Give up the CPU to the next ready thread, if any.
pub fn yield_now() {
    without_interrupts(|| schedule(false));
}

/// Block the current thread for at least `ticks` timer ticks. Returns early
/// (false) only if the thread was killed while sleeping.
pub fn sleep_ticks(ticks: u64) -> bool {
    without_interrupts(|| {
        let until = TICKS.load(Ordering::Relaxed) + ticks.max(1);
        {
            let mut guard = SCHEDULER.lock();
            let scheduler = guard
                .as_mut()
                .unwrap_or_else(|| panic!("scheduler not initialized"));
            let current = scheduler.current;
            let thread = scheduler.threads[current]
                .as_mut()
                .unwrap_or_else(|| panic!("current thread slot is empty"));
            if thread.killed {
                return false;
            }
            thread.state = State::Sleeping { until };
            let id = thread.id;
            let at = scheduler.sleepers.partition_point(|&(due, _)| due <= until);
            scheduler.sleepers.insert(at, (until, id));
        }
        schedule(false);
        TICKS.load(Ordering::Relaxed) >= until
    })
}

/// Terminate the current thread. Its stack is freed later by [`reap`].
pub fn exit() -> ! {
    arch::disable_interrupts_saved();
    with_current(|thread| {
        assert!(thread.id != 0, "idle thread cannot exit");
        thread.state = State::Exited;
    });
    wait::THREAD_EXIT.wake_all();
    schedule(false);
    unreachable!("exited thread was scheduled again");
}

/// Block until thread `id` has exited (or been reaped).
pub fn join(id: ThreadId) {
    let _ =
        wait::THREAD_EXIT.wait_until(|| state_of(id).is_none_or(|state| state == State::Exited));
}

/// State of thread `id`, or `None` once it has been reaped.
pub fn state_of(id: ThreadId) -> Option<State> {
    let guard = SCHEDULER.lock();
    guard.as_ref().and_then(|scheduler| {
        scheduler
            .threads
            .iter()
            .flatten()
            .find(|thread| thread.id == id)
            .map(|thread| thread.state)
    })
}

#[derive(Clone, Copy, Debug)]
pub struct ThreadStats {
    pub switch_ins: u64,
    pub preemptions: u64,
}

pub fn stats_of(id: ThreadId) -> Option<ThreadStats> {
    let guard = SCHEDULER.lock();
    guard.as_ref().and_then(|scheduler| {
        scheduler
            .threads
            .iter()
            .flatten()
            .find(|thread| thread.id == id)
            .map(|thread| ThreadStats {
                switch_ins: thread.switch_ins,
                preemptions: thread.preemptions,
            })
    })
}

/// Free every exited thread other than the current one; returns how many.
pub fn reap() -> usize {
    let mut reaped = 0;
    loop {
        let dead = {
            let mut guard = SCHEDULER.lock();
            let Some(scheduler) = guard.as_mut() else {
                return reaped;
            };
            let current = scheduler.current;
            let found = scheduler
                .threads
                .iter()
                .enumerate()
                .position(|(index, slot)| {
                    index != current
                        && slot
                            .as_ref()
                            .is_some_and(|thread| thread.state == State::Exited)
                });
            match found {
                Some(index) => scheduler.threads[index].take(),
                None => return reaped,
            }
        };
        // Unmapping the stack and freeing the box happen outside the lock.
        // A process whose last thread is gone releases its address space.
        if let Some(mut thread) = dead {
            if let Some(process) = thread.process.take() {
                crate::process::thread_reaped(process, thread.cpu_ticks);
            }
        }
        reaped += 1;
    }
}

/// Number of live (not yet reaped) threads, including idle.
pub fn live_threads() -> usize {
    let guard = SCHEDULER.lock();
    guard
        .as_ref()
        .map_or(0, |scheduler| scheduler.threads.iter().flatten().count())
}

/// Name of thread `id` (diagnostics).
pub fn name_of(id: ThreadId) -> Option<&'static str> {
    let guard = SCHEDULER.lock();
    guard.as_ref().and_then(|scheduler| {
        scheduler
            .threads
            .iter()
            .flatten()
            .find(|thread| thread.id == id)
            .map(|thread| thread.name)
    })
}

/// First Rust code of every new thread (called by the arch trampoline with
/// interrupts disabled).
pub fn thread_entry(entry: usize, arg: usize) -> ! {
    arch::restore_interrupts(true);
    // SAFETY: `entry` was produced from a `ThreadEntry` in `spawn`.
    let entry: ThreadEntry = unsafe { core::mem::transmute::<usize, ThreadEntry>(entry) };
    entry(arg);
    exit()
}

/// The idle thread's loop: reclaim exited threads, then halt until the next
/// interrupt. The timer IRQ switches away whenever another thread is ready.
pub fn run_idle() -> ! {
    // PDX-008H: leave the bootstrap stack for a guarded kernel stack so the
    // bootstrap stack can be reclaimed. The idle thread keeps it forever.
    // Interrupts stay off until the reclaim is done, so no other thread can
    // run (and sample frame counts) in the middle of it (PDX-008HH fix of a
    // rare scheduler self-test race).
    arch::disable_interrupts_saved();
    let stack = KernelStack::new().unwrap_or_else(|error| panic!("idle stack: {error:?}"));
    let top = stack.top();
    {
        let mut guard = SCHEDULER.lock();
        if let Some(idle) = guard
            .as_mut()
            .and_then(|scheduler| scheduler.threads[0].as_mut())
        {
            idle._stack = Some(stack);
        }
    }
    // SAFETY: `top` belongs to a mapped stack owned by the idle thread for
    // the rest of the kernel's life; nothing on the bootstrap stack is used
    // after this call.
    unsafe { arch::switch_stack_and_call(top, idle_loop) }
}

extern "C" fn idle_loop() -> ! {
    crate::memory::kspace::reclaim_boot_stack();
    arch::restore_interrupts(true);
    loop {
        reap();
        arch::wait_for_interrupt();
    }
}

/// Context switches performed so far.
pub fn switch_count() -> u64 {
    let guard = SCHEDULER.lock();
    guard.as_ref().map_or(0, |scheduler| scheduler.switches)
}
