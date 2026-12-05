//! Deterministic PDX-006 scheduler checks, run by a kernel thread at boot.
//!
//! 1. Cooperative interleaving: threads A, B and C each print three ticks,
//!    sleeping between them; the order must be A1 B1 C1 A2 B2 C2 A3 B3 C3.
//! 2. Preemption: threads D and E spin without ever yielding for a fixed
//!    number of timer ticks; both must make progress and be preempted.
//! 3. Lifecycle: all test threads exit, are reaped, and their stacks'
//!    frames return to the frame allocator; guard pages stay unmapped.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::stack::{KernelStack, GUARD_SIZE, STACK_SIZE};
use super::{join, print_line, reap, sleep_ticks, spawn, stats_of, ticks, ThreadId};
use crate::memory::{
    self,
    vm::{self, PageFlags, Translation, PAGE_SIZE},
};

const COOPERATIVE: [&str; 3] = ["A", "B", "C"];
const ROUNDS: u64 = 3;
const SPIN_TICKS: u64 = 20;

static SPIN_WORK: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static SELFTEST_PASSED: AtomicBool = AtomicBool::new(false);
static SPIN_END: AtomicU64 = AtomicU64::new(0);
/// (switch-ins, preemptions) each spinner read for itself just before exit.
static SPIN_SWITCH_INS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static SPIN_PREEMPTIONS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

macro_rules! check {
    ($condition:expr, $($message:tt)+) => {
        if !$condition {
            panic!("scheduler test failed: {}", format_args!($($message)+));
        }
    };
}

fn report(args: core::fmt::Arguments<'_>) {
    print_line(format_args!("[paradox] scheduler test: {args}"));
}

fn cooperative(index: usize) {
    let name = COOPERATIVE[index];
    for round in 1..=ROUNDS {
        print_line(format_args!("[thread {name}] tick {round}"));
        sleep_ticks(2);
    }
}

fn spinner(index: usize) {
    let end = SPIN_END.load(Ordering::Relaxed);
    // Busy work that never yields, sleeps, or blocks: only the timer can
    // take the CPU away from this loop.
    while ticks() < end {
        SPIN_WORK[index].fetch_add(1, Ordering::Relaxed);
        core::hint::spin_loop();
    }
    if let Some(stats) = stats_of(super::current_id()) {
        SPIN_SWITCH_INS[index].store(stats.switch_ins, Ordering::Relaxed);
        SPIN_PREEMPTIONS[index].store(stats.preemptions, Ordering::Relaxed);
    }
}

fn spawn_checked(name: &'static str, entry: fn(usize), arg: usize) -> ThreadId {
    match spawn(name, entry, arg) {
        Ok(id) => id,
        Err(error) => panic!("scheduler test failed: spawn {name}: {error:?}"),
    }
}

fn check_stack_layout() {
    let stack = match KernelStack::new() {
        Ok(stack) => stack,
        Err(error) => panic!("scheduler test failed: stack: {error:?}"),
    };
    let (guard_start, guard_end) = stack.guard();
    let mut page = guard_start;
    while page < guard_end {
        check!(
            vm::translate(page) == Translation::NotMapped,
            "guard page {page:#x} is mapped"
        );
        page += PAGE_SIZE;
    }
    let mut page = stack.bottom();
    while page < stack.top() {
        match vm::translate(page) {
            Translation::Mapped { flags, .. } => check!(
                flags.contains(PageFlags::WRITABLE)
                    && !flags.contains(PageFlags::EXECUTABLE)
                    && !flags.contains(PageFlags::USER),
                "stack page {page:#x} is not RW/NX/supervisor"
            ),
            Translation::NotMapped => {
                panic!("scheduler test failed: stack page {page:#x} unmapped")
            }
        }
        page += PAGE_SIZE;
    }
    report(format_args!(
        "stack layout: {} KiB RW/NX/supervisor + {} KiB unmapped guard: PASS",
        STACK_SIZE / 1024,
        GUARD_SIZE / 1024
    ));
}

/// Body of the "sched-test" thread spawned by `main`.
pub fn run(_: usize) {
    let me = super::current_id();
    super::yield_now(); // Nothing else is ready yet: must return immediately.
    check!(
        super::current_id() == me,
        "yield_now resumed the wrong thread"
    );
    report(format_args!(
        "running as thread {me} ({}), yield_now: PASS",
        super::name_of(me).unwrap_or("?")
    ));
    check_stack_layout();
    let frames_before = memory::frame_stats().free;

    let ids = [0, 1, 2].map(|index| spawn_checked(COOPERATIVE[index], cooperative, index));
    for id in ids {
        join(id);
    }
    report(format_args!(
        "cooperative interleave: 3 threads x {ROUNDS} ticks done"
    ));

    SPIN_END.store(ticks() + SPIN_TICKS, Ordering::Relaxed);
    let spinners = [
        spawn_checked("D", spinner, 0),
        spawn_checked("E", spinner, 1),
    ];
    for id in spinners {
        join(id);
    }
    let work = [0, 1].map(|index| SPIN_WORK[index].load(Ordering::Relaxed));
    let switch_ins = [0, 1].map(|index| SPIN_SWITCH_INS[index].load(Ordering::Relaxed));
    let preemptions = [0, 1].map(|index| SPIN_PREEMPTIONS[index].load(Ordering::Relaxed));
    check!(
        work[0] > 0 && work[1] > 0,
        "a spinning thread made no progress"
    );
    check!(
        preemptions[0] >= 2 && preemptions[1] >= 2,
        "spinners were not preempted (D={} E={})",
        preemptions[0],
        preemptions[1]
    );
    report(format_args!(
        "preemption: D switched in {} times, preempted {}; E switched in {} times, preempted {}: PASS",
        switch_ins[0], preemptions[0], switch_ins[1], preemptions[1]
    ));

    sleep_ticks(1); // Idle may reap first; reap anything left ourselves.
    reap();
    for id in ids.iter().chain(&spinners) {
        check!(super::state_of(*id).is_none(), "thread {id} was not reaped");
    }
    let frames_after = memory::frame_stats().free;
    check!(
        frames_after == frames_before,
        "stack frames leaked: {frames_before} free before, {frames_after} after"
    );
    report(format_args!(
        "lifecycle: 5 threads exited and reaped, stack frames returned ({frames_after} free): PASS"
    ));
    report(format_args!(
        "{} context switches so far, {} live threads",
        super::switch_count(),
        super::live_threads()
    ));
    print_line(format_args!("[paradox] scheduler test: PASS"));
    SELFTEST_PASSED.store(true, Ordering::Release);
}

/// Fault-path test (feature `test-stack-overflow`): once the self-test has
/// passed, recurse until the guard page is hit. Expected: #PF that cannot be delivered on the same stack,
/// escalating to #DF on the IST1 stack, reported on COM1.
#[cfg(feature = "test-stack-overflow")]
pub fn overflow(_: usize) {
    // Run after the normal scheduler self-test so it is exercised too.
    while !SELFTEST_PASSED.load(Ordering::Acquire) {
        sleep_ticks(1);
    }
    // Intentional: the recursion only ends at the guard-page fault.
    #[allow(unconditional_recursion)]
    fn recurse(depth: u64) -> u64 {
        let buffer = [depth; 64];
        core::hint::black_box(&buffer);
        recurse(depth + 1) + core::hint::black_box(buffer[0])
    }
    print_line(format_args!(
        "[paradox] scheduler test: overflowing a thread stack"
    ));
    let value = recurse(0);
    panic!("scheduler test failed: recursion returned {value}");
}
