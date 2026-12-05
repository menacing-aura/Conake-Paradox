//! Userspace heap: a first-fit free list over memory obtained with BRK.
//! Processes are single-threaded (PDX-008 limit), so no locking is needed.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr;

use crate::sys;

const ALIGN: usize = 16;
const HEADER: usize = 16; // size of the block, including the header
const PAGE: usize = 4096;

struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

struct Heap {
    free: *mut FreeBlock,
    end: usize,
}

pub struct BrkAllocator(UnsafeCell<Heap>);

// SAFETY: Paradox processes have exactly one thread in PDX-008.
unsafe impl Sync for BrkAllocator {}

#[global_allocator]
static ALLOCATOR: BrkAllocator = BrkAllocator(UnsafeCell::new(Heap {
    free: ptr::null_mut(),
    end: 0,
}));

fn round_up(value: usize, align: usize) -> usize {
    value.div_ceil(align) * align
}

impl Heap {
    unsafe fn grow(&mut self, at_least: usize) -> bool {
        if self.end == 0 {
            match sys::brk(0) {
                Ok(end) => self.end = end as usize,
                Err(_) => return false,
            }
        }
        let bytes = round_up(at_least.max(4 * PAGE), PAGE);
        let Ok(new_end) = sys::brk((self.end + bytes) as u64) else {
            return false;
        };
        let start = self.end;
        self.end = new_end as usize;
        unsafe { self.insert(start as *mut FreeBlock, new_end as usize - start) };
        true
    }

    /// Insert a free block, keeping address order and merging neighbours.
    unsafe fn insert(&mut self, block: *mut FreeBlock, size: usize) {
        unsafe {
            let mut previous: *mut FreeBlock = ptr::null_mut();
            let mut current = self.free;
            while !current.is_null() && (current as usize) < block as usize {
                previous = current;
                current = (*current).next;
            }
            (*block).size = size;
            (*block).next = current;
            if !current.is_null() && block as usize + size == current as usize {
                (*block).size += (*current).size;
                (*block).next = (*current).next;
            }
            if previous.is_null() {
                self.free = block;
            } else if previous as usize + (*previous).size == block as usize {
                (*previous).size += (*block).size;
                (*previous).next = (*block).next;
            } else {
                (*previous).next = block;
            }
        }
    }

    unsafe fn allocate(&mut self, layout: Layout) -> *mut u8 {
        let align = layout.align().max(ALIGN);
        let needed = round_up(layout.size().max(1) + HEADER + align - ALIGN, ALIGN);
        for _ in 0..2 {
            unsafe {
                let mut previous: *mut FreeBlock = ptr::null_mut();
                let mut current = self.free;
                while !current.is_null() {
                    let size = (*current).size;
                    if size >= needed {
                        let next = (*current).next;
                        let remainder = size - needed;
                        let taken = if remainder >= 64 {
                            let rest = (current as usize + needed) as *mut FreeBlock;
                            (*rest).size = remainder;
                            (*rest).next = next;
                            if previous.is_null() {
                                self.free = rest
                            } else {
                                (*previous).next = rest
                            }
                            needed
                        } else {
                            if previous.is_null() {
                                self.free = next
                            } else {
                                (*previous).next = next
                            }
                            size
                        };
                        let base = current as usize;
                        let user = round_up(base + HEADER, align);
                        // Block start and size live just below the user pointer.
                        ((user - 16) as *mut usize).write(base);
                        ((user - 8) as *mut usize).write(taken);
                        return user as *mut u8;
                    }
                    previous = current;
                    current = (*current).next;
                }
                if !self.grow(needed) {
                    return ptr::null_mut();
                }
            }
        }
        ptr::null_mut()
    }

    unsafe fn deallocate(&mut self, pointer: *mut u8) {
        unsafe {
            let user = pointer as usize;
            let base = ((user - 16) as *const usize).read();
            let size = ((user - 8) as *const usize).read();
            self.insert(base as *mut FreeBlock, size);
        }
    }
}

unsafe impl GlobalAlloc for BrkAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { (*self.0.get()).allocate(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, _layout: Layout) {
        unsafe { (*self.0.get()).deallocate(pointer) }
    }
}

/// Bytes of address space the heap has obtained so far.
pub fn heap_bytes() -> u64 {
    let end = sys::brk(0).unwrap_or(paradox_abi::layout::HEAP_BASE);
    end - paradox_abi::layout::HEAP_BASE
}
