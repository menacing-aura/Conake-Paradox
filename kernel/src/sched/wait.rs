//! Wait queues: block the current thread until a condition holds (PDX-008).
//!
//! `wait_until` checks the condition with interrupts disabled and, if it is
//! false, enqueues the thread and blocks it in one step, so a wake-up from an
//! IRQ or another thread cannot be lost between the check and the block.
//! Wake-ups only make blocked threads ready; every waiter re-checks its
//! condition, so spurious or stale wake-ups are harmless.

use alloc::vec::Vec;

use super::{block_current_and_switch, current_id, current_killed, wake, ThreadId};
use crate::arch::x86_64 as arch;
use crate::sync::IrqLock;

pub struct WaitQueue {
    waiters: IrqLock<Vec<ThreadId>>,
}

/// The waiting thread was killed; its syscall should unwind and exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interrupted;

/// Woken whenever any thread exits (used by `join`).
pub static THREAD_EXIT: WaitQueue = WaitQueue::new();

impl WaitQueue {
    pub const fn new() -> Self {
        Self {
            waiters: IrqLock::new(Vec::new()),
        }
    }

    /// Block until `ready()` returns true. `ready` runs with interrupts
    /// disabled and may take other `IrqLock`s, but must not block.
    pub fn wait_until(&self, mut ready: impl FnMut() -> bool) -> Result<(), Interrupted> {
        loop {
            let enabled = arch::disable_interrupts_saved();
            if ready() {
                arch::restore_interrupts(enabled);
                return Ok(());
            }
            if current_killed() {
                arch::restore_interrupts(enabled);
                return Err(Interrupted);
            }
            {
                let mut waiters = self.waiters.lock();
                let id = current_id();
                if !waiters.contains(&id) {
                    waiters.push(id);
                }
            }
            block_current_and_switch();
            arch::restore_interrupts(enabled);
        }
    }

    /// Wake every waiter (each re-checks its own condition).
    pub fn wake_all(&self) {
        let waiters = core::mem::take(&mut *self.waiters.lock());
        for id in waiters {
            wake(id);
        }
    }

    /// Wake the longest-waiting thread. Not used by PDX-008's own queues,
    /// which all have re-checking waiters; kept for single-consumer users.
    #[allow(dead_code)]
    pub fn wake_one(&self) {
        let first = {
            let mut waiters = self.waiters.lock();
            (!waiters.is_empty()).then(|| waiters.remove(0))
        };
        if let Some(id) = first {
            wake(id);
        }
    }
}
