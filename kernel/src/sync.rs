//! Minimal interrupt-safe spin lock for early single-CPU kernel state.
//!
//! Taking the lock disables maskable interrupts on this CPU and restores the
//! previous interrupt state when the guard drops, so an interrupt handler can
//! never deadlock against code it interrupted. This is sufficient for the
//! current single bootstrap CPU; SMP will need per-CPU review.

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::x86_64::{disable_interrupts_saved, restore_interrupts};

pub struct IrqLock<T> {
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: access to `value` is serialized by `locked`.
unsafe impl<T: Send> Sync for IrqLock<T> {}

impl<T> IrqLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    pub fn lock(&self) -> IrqLockGuard<'_, T> {
        let interrupts_were_enabled = disable_interrupts_saved();
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        IrqLockGuard {
            lock: self,
            interrupts_were_enabled,
        }
    }
}

pub struct IrqLockGuard<'a, T> {
    lock: &'a IrqLock<T>,
    interrupts_were_enabled: bool,
}

impl<T> Deref for IrqLockGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the guard proves exclusive ownership of the lock.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for IrqLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard proves exclusive ownership of the lock.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for IrqLockGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        restore_interrupts(self.interrupts_were_enabled);
    }
}

/// PDX-008M: the memory subsystem's total lock order. A lock may only be
/// taken while every lock already held has a *lower* level:
///
/// `MmioWindow (0) -> MemTypes (1) -> PageTables (2) -> Frames (3)`
///
/// (MMIO/VMA state, then the physical memory-type registry, then page
/// tables / address spaces, then the physical frame allocator). Taking a
/// lock at or below a level already held panics with "lock order
/// violation", in release builds too. Single CPU: the held set is global and
/// only changes with interrupts disabled (inside the IrqLock). SMP will make
/// it per-CPU.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LockLevel {
    MmioWindow = 0,
    MemTypes = 1,
    PageTables = 2,
    Frames = 3,
}

static HELD_LEVELS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Bitmask of memory-subsystem lock levels currently held (diagnostics).
pub fn held_levels() -> u32 {
    HELD_LEVELS.load(Ordering::Relaxed)
}

/// True when taking a lock at `level` now would violate the order (a lock
/// at that level or above is held). Used by the self-test.
pub fn would_violate(level: LockLevel) -> bool {
    HELD_LEVELS.load(Ordering::Relaxed) >> level as u32 != 0
}

/// An [`IrqLock`] with a place in the memory lock order.
pub struct OrderedLock<T> {
    inner: IrqLock<T>,
    level: LockLevel,
}

impl<T> OrderedLock<T> {
    pub const fn new(level: LockLevel, value: T) -> Self {
        Self {
            inner: IrqLock::new(value),
            level,
        }
    }

    pub fn lock(&self) -> OrderedGuard<'_, T> {
        let guard = self.inner.lock();
        // Interrupts are off from here until the guard drops.
        let held = HELD_LEVELS.load(Ordering::Relaxed);
        let bit = 1u32 << self.level as u32;
        if held >> self.level as u32 != 0 {
            panic!(
                "lock order violation: taking {:?} while holding levels {held:#06b}",
                self.level
            );
        }
        HELD_LEVELS.store(held | bit, Ordering::Relaxed);
        OrderedGuard { guard, bit }
    }
}

pub struct OrderedGuard<'a, T> {
    guard: IrqLockGuard<'a, T>,
    bit: u32,
}

impl<T> Deref for OrderedGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for OrderedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T> Drop for OrderedGuard<'_, T> {
    fn drop(&mut self) {
        // Runs before the inner guard releases the lock and restores IF.
        HELD_LEVELS.fetch_and(!self.bit, Ordering::Relaxed);
    }
}
