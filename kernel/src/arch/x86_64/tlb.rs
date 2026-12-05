//! PDX-008M: TLB and paging-structure-cache invalidation, in one place.
//!
//! Every kernel path that changes a live translation goes through
//! [`invalidate_page`]. Freeing a page-table frame goes through
//! [`Gather`]: the caller first unlinks the table from its parent entry and
//! queues the frame, then flushes, and only [`Gather::finish`] returns the
//! frames to the frame allocator. On a single CPU the flush is INVLPG (which
//! also drops paging-structure-cache entries for the address); SMP will turn
//! `Gather::flush` into a shootdown that waits for every CPU before `finish`
//! frees anything, without changing callers.

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::memory::frame::PhysFrame;

/// Incremented by every invalidation; a queued frame records the value at
/// unlink time and may only be freed once it has moved on.
static FLUSH_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static FREED_AFTER_FLUSH: AtomicU64 = AtomicU64::new(0);

/// Drop cached translations (TLB and paging-structure caches) for `virt`.
pub fn invalidate_page(virt: u64) {
    // SAFETY: INVLPG only drops cached translations for `virt`.
    unsafe { asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags)) };
    FLUSH_SEQUENCE.fetch_add(1, Ordering::Release);
}

/// Page-table frames freed so far, each strictly after its invalidation.
pub fn frames_freed_after_flush() -> u64 {
    FREED_AFTER_FLUSH.load(Ordering::Relaxed)
}

const CAPACITY: usize = 4;

/// Page-table frames unlinked but not yet safe to free.
pub struct Gather {
    frames: [(u64, u64); CAPACITY],
    count: usize,
    flushed: bool,
}

impl Gather {
    pub const fn new() -> Self {
        Self {
            frames: [(0, 0); CAPACITY],
            count: 0,
            flushed: false,
        }
    }

    /// Queue a table frame whose parent entry has already been cleared.
    pub fn defer_free(&mut self, frame: PhysFrame) {
        assert!(self.count < CAPACITY, "tlb gather full");
        self.frames[self.count] = (frame.start(), FLUSH_SEQUENCE.load(Ordering::Acquire));
        self.count += 1;
        self.flushed = false;
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Invalidate `virt` on every CPU that may cache it (one CPU today).
    pub fn flush(&mut self, virt: u64) {
        invalidate_page(virt);
        self.flushed = true;
    }

    /// Return the queued frames to the allocator. Panics if any frame was
    /// queued after the last flush (that would be a use-after-free of a
    /// paging structure a CPU may still cache).
    pub fn finish(mut self) {
        let now = FLUSH_SEQUENCE.load(Ordering::Acquire);
        for &(start, queued_at) in &self.frames[..self.count] {
            assert!(
                self.flushed && now > queued_at,
                "page-table frame {start:#x} freed before invalidation"
            );
            let frame = PhysFrame::from_start(start).expect("aligned table");
            crate::memory::free_frame(frame).expect("freeing a reclaimed page table");
            FREED_AFTER_FLUSH.fetch_add(1, Ordering::Relaxed);
        }
        self.count = 0;
    }
}

impl Drop for Gather {
    fn drop(&mut self) {
        assert!(self.count == 0, "tlb gather dropped with unfreed frames");
    }
}
