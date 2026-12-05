//! Deterministic boot checks for the kernel heap and Rust allocation types.

use alloc::alloc::{alloc, alloc_zeroed, dealloc, Layout};
use alloc::{boxed::Box, string::String, vec::Vec};
use core::{hint::black_box, ptr::NonNull, slice};

use super::{HEAP_SIZE, HEAP_START};
use crate::memory::vm::{translate, PageFlags, PageSize, Translation, PAGE_SIZE};
use crate::serial;

const PAGE_BYTES: usize = PAGE_SIZE as usize;

pub(crate) fn run() {
    check_mappings();
    serial::write_str("[paradox] heap test: mappings: PASS\n");
    check_alloc_types();
    serial::write_str("[paradox] heap test: alloc types: PASS\n");
    check_reuse();
    serial::write_str("[paradox] heap test: reuse: PASS\n");
    check_stress();
    serial::write_str("[paradox] heap test: stress: PASS\n");
    check_large_and_oom();
    serial::write_str("[paradox] heap test: large + OOM recovery: PASS\n");
    serial::write_str("[paradox] heap test: PASS\n");
}

fn check_mappings() {
    let mut phys_pages = [0; HEAP_SIZE / PAGE_BYTES];
    for index in 0..phys_pages.len() {
        let virt = (HEAP_START + index * PAGE_BYTES) as u64;
        let Translation::Mapped { phys, size, flags } = translate(virt) else {
            panic!("heap page {virt:#x} is unmapped");
        };
        assert_eq!(size, PageSize::Size4K);
        assert_eq!(flags, PageFlags::WRITABLE);
        assert!(phys.is_multiple_of(PAGE_SIZE));
        assert!(!phys_pages[..index].contains(&phys), "heap frame aliased");
        phys_pages[index] = phys;
    }
    assert_eq!(
        translate((HEAP_START - PAGE_BYTES) as u64),
        Translation::NotMapped
    );
    assert_eq!(
        translate((HEAP_START + HEAP_SIZE) as u64),
        Translation::NotMapped
    );
}

fn assert_in_heap(address: usize, size: usize) {
    assert!(
        address >= HEAP_START
            && address
                .checked_add(size)
                .is_some_and(|end| end <= HEAP_START + HEAP_SIZE),
        "allocation outside heap"
    );
}

fn check_alloc_types() {
    let boxed = Box::new(black_box(0x0123_4567_89ab_cdef_u64));
    assert_in_heap(black_box(&*boxed as *const u64).addr(), size_of::<u64>());
    assert_eq!(*boxed, 0x0123_4567_89ab_cdef);

    let mut values = Vec::<u32>::new();
    values.push(0);
    let mut text = String::from(black_box("Paradox"));
    text.push_str(" kernel heap");
    for value in 1..512 {
        values.push(value * 7);
    }
    assert_in_heap(
        black_box(values.as_ptr()).addr(),
        size_of_val(values.as_slice()),
    );
    for (index, &value) in values.iter().enumerate() {
        assert_eq!(value, index as u32 * 7);
    }
    assert_in_heap(black_box(text.as_ptr()).addr(), text.len());
    assert_eq!(text, "Paradox kernel heap");
    assert_eq!(*boxed, 0x0123_4567_89ab_cdef);
}

/// Owns a non-empty allocation whose bytes all contain `pattern`.
struct TestBlock {
    pointer: NonNull<u8>,
    layout: Layout,
    pattern: u8,
}

impl TestBlock {
    fn new(size: usize, align: usize, pattern: u8) -> Self {
        let layout = Layout::from_size_align(size, align).unwrap();
        assert_ne!(size, 0);
        // SAFETY: the heap is ready and the layout requests nonzero storage.
        let pointer =
            NonNull::new(black_box(unsafe { alloc(layout) })).expect("heap test allocation");
        assert_in_heap(pointer.as_ptr().addr(), size);
        assert!(pointer.as_ptr().addr().is_multiple_of(align));
        // SAFETY: the successful allocation is owned by this block and `size`
        // is exactly the requested allocation size. This initializes all bytes.
        unsafe { pointer.as_ptr().write_bytes(pattern, size) };
        Self {
            pointer,
            layout,
            pattern,
        }
    }

    fn start(&self) -> usize {
        self.pointer.as_ptr().addr()
    }

    fn end(&self) -> usize {
        self.start() + self.layout.size()
    }

    fn check(&self) {
        // SAFETY: the owner is live and the constructor initialized each byte.
        let bytes = unsafe { slice::from_raw_parts(self.pointer.as_ptr(), self.layout.size()) };
        assert!(
            bytes.iter().all(|&byte| byte == self.pattern),
            "heap data changed"
        );
    }
}

impl Drop for TestBlock {
    fn drop(&mut self) {
        // SAFETY: the block owns this live allocation and retains its layout.
        unsafe { dealloc(self.pointer.as_ptr(), self.layout) };
    }
}

fn check_reuse() {
    let before = TestBlock::new(PAGE_BYTES, PAGE_BYTES, 0x11);
    let first = TestBlock::new(PAGE_BYTES, PAGE_BYTES, 0x22);
    let second = TestBlock::new(PAGE_BYTES, PAGE_BYTES, 0x33);
    let after = TestBlock::new(PAGE_BYTES, PAGE_BYTES, 0x44);
    assert_eq!(before.end(), first.start());
    assert_eq!(first.end(), second.start());
    assert_eq!(second.end(), after.start());
    let hole = first.start();
    drop(first);

    let layout = Layout::from_size_align(PAGE_BYTES, PAGE_BYTES).unwrap();
    // SAFETY: the heap is ready and the layout requests one page.
    let zeroed = black_box(unsafe { alloc_zeroed(layout) });
    assert_eq!(zeroed.addr(), hole);
    // SAFETY: zeroed is a live non-null allocation containing PAGE_BYTES
    // initialized bytes. The slice is only used while the block is live.
    let bytes = unsafe { slice::from_raw_parts(zeroed, PAGE_BYTES) };
    assert!(bytes.iter().all(|&byte| byte == 0));
    // SAFETY: the allocation is live with the original layout.
    unsafe { dealloc(zeroed, layout) };

    drop(second);
    let combined = TestBlock::new(2 * PAGE_BYTES, PAGE_BYTES, 0x55);
    assert_eq!(combined.start(), hole);
    before.check();
    combined.check();
    after.check();
}

fn check_stress() {
    let mut live: [Option<TestBlock>; 24] = [const { None }; 24];
    let mut seed = 0x5eb9_77ab_u32;
    for step in 0..256 {
        // Fixed-seed xorshift32, independent of the allocator and timer.
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let index = seed as usize % live.len();
        if let Some(block) = live[index].take() {
            block.check();
        } else {
            let size = 1 + ((seed >> 8) as usize & 0x1fff);
            let align = 1 << ((seed >> 22) % 14);
            let block = TestBlock::new(size, align, step as u8);
            for other in live.iter().flatten() {
                assert!(
                    block.end() <= other.start() || other.end() <= block.start(),
                    "live heap allocations overlap"
                );
            }
            live[index] = Some(block);
        }
        for block in live.iter().flatten() {
            block.check();
        }
    }
}

fn check_large_and_oom() {
    let too_large = Layout::from_size_align(HEAP_SIZE + 1, 1).unwrap();
    // SAFETY: the heap is ready and the requested layout is valid and nonzero.
    let failure = black_box(unsafe { alloc(too_large) });
    assert!(failure.is_null());

    let full = TestBlock::new(HEAP_SIZE, PAGE_BYTES, 0xef);
    assert_eq!(full.start(), HEAP_START);
    let mut bytes = Vec::<u8>::new();
    assert!(bytes.try_reserve(black_box(1)).is_err());
    full.check();
    drop(full);

    bytes
        .try_reserve_exact(HEAP_SIZE)
        .expect("heap OOM recovery");
    assert_eq!(black_box(bytes.as_ptr()).addr(), HEAP_START);
    bytes.push(0x5a);
    assert_eq!(bytes.as_slice(), &[0x5a]);
}

#[cfg(feature = "test-heap-oom")]
pub(crate) fn trigger_oom() {
    serial::write_str("[paradox] heap test: forcing infallible OOM\n");
    let allocation = black_box(Vec::<u8>::with_capacity(black_box(HEAP_SIZE + 1)));
    drop(allocation);
    panic!("heap test allocation unexpectedly succeeded");
}
