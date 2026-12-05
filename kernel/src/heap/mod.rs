//! Fixed kernel heap backed by the PDX-004 frame and page allocators.

pub(crate) mod selftest;

use core::alloc::{GlobalAlloc, Layout};
use core::fmt::Write;
use core::ptr;

use crate::memory::{
    self,
    vm::{self, MapError, MapMode, PageFlags, PAGE_SIZE},
};
use crate::serial::Serial;
use crate::sync::IrqLock;

const HEAP_START: usize = 0xffff_d000_0000_0000;
const HEAP_SIZE: usize = 1024 * 1024;
const HEAP_END: usize = HEAP_START + HEAP_SIZE;
const PAGE_BYTES: usize = PAGE_SIZE as usize;
const HEAP_PAGES: usize = HEAP_SIZE / PAGE_BYTES;

const GRANULE: usize = 16;
const GRANULES: usize = HEAP_SIZE / GRANULE;
const WORD_BITS: usize = u64::BITS as usize;

struct Bitmap {
    ready: bool,
    used: [u64; GRANULES / WORD_BITS],
}

impl Bitmap {
    const fn new() -> Self {
        Self {
            ready: false,
            used: [0; GRANULES / WORD_BITS],
        }
    }

    fn reserve(&mut self, layout: Layout) -> Option<usize> {
        if !self.ready || layout.size() == 0 {
            return None;
        }

        let count = layout.size().div_ceil(GRANULE);
        let last_start = GRANULES.checked_sub(count)?;
        let alignment = layout.align().max(GRANULE);
        let mut cursor = HEAP_START;

        loop {
            let address = cursor.checked_next_multiple_of(alignment)?;
            let first = (address - HEAP_START) / GRANULE;
            if first > last_start {
                return None;
            }

            let end = first + count;
            let occupied = word_masks(first, end).find_map(|(word, mask)| {
                let used = self.used[word] & mask;
                (used != 0).then(|| word * WORD_BITS + used.trailing_zeros() as usize)
            });
            if let Some(blocked) = occupied {
                // Every candidate starting before this occupied granule
                // would overlap it, so resume after it.
                cursor = HEAP_START + (blocked + 1) * GRANULE;
            } else {
                for (word, mask) in word_masks(first, end) {
                    self.used[word] |= mask;
                }
                return Some(address);
            }
        }
    }

    fn release(&mut self, address: usize, layout: Layout) {
        let first = (address - HEAP_START) / GRANULE;
        let end = first + layout.size().div_ceil(GRANULE);
        for (word, mask) in word_masks(first, end) {
            self.used[word] &= !mask;
        }
    }
}

/// Produce masks for a nonempty, in-bounds range of granules.
fn word_masks(first: usize, end: usize) -> impl Iterator<Item = (usize, u64)> {
    (first / WORD_BITS..=(end - 1) / WORD_BITS).map(move |word| {
        let base = word * WORD_BITS;
        let low = first.saturating_sub(base);
        let high = (end - base).min(WORD_BITS);
        let mask = (u64::MAX << low) & (u64::MAX >> (WORD_BITS - high));
        (word, mask)
    })
}

struct KernelHeap(IrqLock<Bitmap>);

#[global_allocator]
static HEAP: KernelHeap = KernelHeap(IrqLock::new(Bitmap::new()));

// SAFETY: the lock serializes the bitmap. A reservation returns a uniquely
// owned, aligned run of mapped bytes. We publish it only after all pages exist.
// Alloc and dealloc only touch the bitmap and never call an allocating API.
unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.0
            .lock()
            .reserve(layout)
            .map_or(ptr::null_mut(), |address| address as *mut u8)
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // The caller supplies a live allocation from this heap and its
        // original layout, as required by GlobalAlloc::dealloc.
        self.0.lock().release(pointer.addr(), layout);
    }
}

/// (heap size, bytes currently allocated in 16-byte granules) for MEMINFO.
pub(crate) fn stats() -> (u64, u64) {
    let bitmap = HEAP.0.lock();
    let used: u32 = bitmap.used.iter().map(|word| word.count_ones()).sum();
    (HEAP_SIZE as u64, u64::from(used) * GRANULE as u64)
}

/// Map and publish the fixed heap before any Rust allocation can occur.
///
/// # Safety
/// Call once on the bootstrap CPU after memory initialization, with no other
/// users or mappers of the reserved heap virtual range.
pub(crate) unsafe fn init() -> Result<(), MapError> {
    for address in (HEAP_START..HEAP_END).step_by(PAGE_BYTES) {
        if let Err(error) = map_heap_page(address) {
            for mapped in (HEAP_START..address).step_by(PAGE_BYTES).rev() {
                let frame = vm::unmap_page(mapped as u64).expect("heap rollback lost a mapping");
                memory::free_frame(frame).expect("heap rollback lost an owned frame");
            }
            return Err(error);
        }

        // SAFETY: this page is newly mapped writable, belongs to the heap,
        // and has not been published to any allocator client.
        unsafe { ptr::write_bytes(address as *mut u8, 0, PAGE_BYTES) };
    }

    HEAP.0.lock().ready = true;
    let _ = writeln!(
        Serial,
        "[paradox] heap: ready {HEAP_START:#x}-{HEAP_END:#x} ({HEAP_PAGES} pages, RW, NX, supervisor)"
    );
    Ok(())
}

fn map_heap_page(address: usize) -> Result<(), MapError> {
    let frame = memory::allocate_frame().ok_or(MapError::OutOfFrames)?;
    let result = vm::map_page(
        address as u64,
        frame,
        PageFlags::WRITABLE,
        MapMode::FailIfMapped,
    );
    if result.is_err() {
        memory::free_frame(frame).expect("heap setup lost an owned frame");
    }
    result
}
