//! Physical frame allocator.
//!
//! Design: one bit per 4 KiB frame, set = free. Only frames that lie wholly
//! inside a `Usable` region of the Paradox memory map are ever set, so
//! reserved, kernel, bootstrap, boot-info and legacy frames can never be
//! returned. `free` re-validates every frame against the same map, so a caller
//! cannot inject a reserved frame into the pool, and rejects double frees.
//!
//! The bitmap covers physical addresses below [`MAX_TRACKED_PHYS`] (4 GiB,
//! 128 KiB of .bss). Usable RAM above that is reported and left untouched until
//! a later milestone sizes the bitmap from the memory map.

use super::map::{MemoryMap, RegionKind, RegionList};

pub const FRAME_SIZE: u64 = 4096;
pub const MAX_TRACKED_PHYS: u64 = 4 << 30;
const TRACKED_FRAMES: usize = (MAX_TRACKED_PHYS / FRAME_SIZE) as usize;
const WORDS: usize = TRACKED_FRAMES / 64;

/// A 4 KiB-aligned physical frame.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct PhysFrame(u64);

impl PhysFrame {
    /// `None` unless `address` is frame-aligned.
    pub const fn from_start(address: u64) -> Option<Self> {
        if address.is_multiple_of(FRAME_SIZE) {
            Some(Self(address))
        } else {
            None
        }
    }

    pub const fn start(self) -> u64 {
        self.0
    }

    pub const fn end(self) -> u64 {
        self.0 + FRAME_SIZE
    }

    const fn index(self) -> usize {
        (self.0 / FRAME_SIZE) as usize
    }

    const fn from_index(index: usize) -> Self {
        Self(index as u64 * FRAME_SIZE)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FreeError {
    /// The frame is not inside a usable region (reserved, kernel, boot, ...).
    NotAllocatable,
    /// The frame is already free.
    DoubleFree,
}

#[derive(Clone, Copy, Debug)]
pub struct FrameStats {
    /// Frames that entered the pool at init.
    pub allocatable: usize,
    /// Frames currently free.
    pub free: usize,
    /// Usable bytes ignored because they lie at or above `MAX_TRACKED_PHYS`.
    pub untracked_usable_bytes: u64,
}

pub struct FrameAllocator {
    map: MemoryMap,
    free_bits: [u64; WORDS],
    allocatable: usize,
    free: usize,
    next_word: usize,
    untracked_usable_bytes: u64,
}

impl FrameAllocator {
    pub const fn new() -> Self {
        Self {
            map: MemoryMap::EMPTY,
            free_bits: [0; WORDS],
            allocatable: 0,
            free: 0,
            next_word: 0,
            untracked_usable_bytes: 0,
        }
    }

    /// Build the memory map from `inputs` and populate the pool from it.
    /// Works in place: the bitmap (128 KiB) and map must never be moved onto
    /// the bootstrap stack.
    pub fn init(&mut self, inputs: &RegionList) {
        self.map.rebuild(inputs);
        self.free_bits.fill(0);
        self.allocatable = 0;
        self.untracked_usable_bytes = 0;

        for index in 0..self.map.regions().len() {
            let region = self.map.regions()[index];
            if region.kind != RegionKind::Usable {
                continue;
            }
            if region.end > MAX_TRACKED_PHYS {
                self.untracked_usable_bytes += region.end - region.start.max(MAX_TRACKED_PHYS);
            }
            // Round inward so partial frames at either edge are excluded.
            let first = region.start.div_ceil(FRAME_SIZE);
            let last = region.end.min(MAX_TRACKED_PHYS) / FRAME_SIZE;
            for frame in first..last {
                self.set_free(frame as usize);
                self.allocatable += 1;
            }
        }
        self.free = self.allocatable;
        self.next_word = 0;
    }

    fn set_free(&mut self, index: usize) {
        self.free_bits[index / 64] |= 1 << (index % 64);
    }

    fn is_free(&self, index: usize) -> bool {
        self.free_bits[index / 64] & (1 << (index % 64)) != 0
    }

    fn take(&mut self, word: usize, bit: u32) -> PhysFrame {
        self.free_bits[word] &= !(1 << bit);
        self.free -= 1;
        self.next_word = word;
        PhysFrame::from_index(word * 64 + bit as usize)
    }

    /// Lowest-addressed free frame at or after the search hint.
    pub fn allocate(&mut self) -> Option<PhysFrame> {
        if self.free == 0 {
            return None;
        }
        for offset in 0..WORDS {
            let word = (self.next_word + offset) % WORDS;
            let bits = self.free_bits[word];
            if bits != 0 {
                return Some(self.take(word, bits.trailing_zeros()));
            }
        }
        None
    }

    /// Lowest-addressed free frame that ends at or below `limit`.
    pub fn allocate_below(&mut self, limit: u64) -> Option<PhysFrame> {
        let limit_frames = (limit.min(MAX_TRACKED_PHYS) / FRAME_SIZE) as usize;
        for word in 0..limit_frames.div_ceil(64) {
            let mut bits = self.free_bits[word];
            let first_index = word * 64;
            if first_index + 64 > limit_frames {
                bits &= (1u64 << (limit_frames - first_index)) - 1;
            }
            if bits != 0 {
                let saved_hint = self.next_word;
                let frame = self.take(word, bits.trailing_zeros());
                self.next_word = saved_hint;
                return Some(frame);
            }
        }
        None
    }

    pub fn free(&mut self, frame: PhysFrame) -> Result<(), FreeError> {
        if frame.start() >= MAX_TRACKED_PHYS
            || !self.map.is_usable_range(frame.start(), frame.end())
        {
            return Err(FreeError::NotAllocatable);
        }
        let index = frame.index();
        if self.is_free(index) {
            return Err(FreeError::DoubleFree);
        }
        self.set_free(index);
        self.free += 1;
        // Keep reuse deterministic: the lowest freed frame is handed out next.
        self.next_word = self.next_word.min(index / 64);
        Ok(())
    }

    /// PDX-008H: return a boot-only range (`kind` regions inside
    /// `[start, end)`) to the pool. Returns the number of frames added.
    pub fn reclaim(&mut self, kind: RegionKind, start: u64, end: u64) -> usize {
        let mut ranges = [(0u64, 0u64); 4];
        let count = self.map.reclaim(kind, start, end, &mut ranges);
        let mut added = 0;
        for &(first, last) in &ranges[..count] {
            let first = first.div_ceil(FRAME_SIZE);
            let last = last.min(MAX_TRACKED_PHYS) / FRAME_SIZE;
            for frame in first..last {
                if !self.is_free(frame as usize) {
                    self.set_free(frame as usize);
                    self.allocatable += 1;
                    self.free += 1;
                    added += 1;
                }
            }
        }
        self.next_word = 0;
        added
    }

    /// True when `frame` is in the pool (free or allocated) by construction.
    pub fn is_allocatable(&self, frame: PhysFrame) -> bool {
        frame.start() < MAX_TRACKED_PHYS && self.map.is_usable_range(frame.start(), frame.end())
    }

    /// True when the frame's bit is currently set (free).
    pub fn is_free_frame(&self, frame: PhysFrame) -> bool {
        frame.start() < MAX_TRACKED_PHYS && self.is_free(frame.index())
    }

    pub fn stats(&self) -> FrameStats {
        FrameStats {
            allocatable: self.allocatable,
            free: self.free,
            untracked_usable_bytes: self.untracked_usable_bytes,
        }
    }

    pub fn map(&self) -> &MemoryMap {
        &self.map
    }
}
