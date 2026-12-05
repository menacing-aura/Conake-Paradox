//! Physical frame allocator (PDX-004, redesigned in PDX-008M).
//!
//! Design: **per-segment bitmaps**. After the memory map is normalized, every
//! frame-aligned run of pool-capable RAM below the managed limit becomes a
//! [`Segment`] (split at the 16 MiB and 4 GiB zone boundaries, so a segment
//! lies in exactly one [`Zone`]). Each segment owns a slice of one shared
//! bitmap, one bit per 4 KiB frame, set = free. Metadata is therefore
//! proportional to the RAM the map actually describes (1 bit per managed
//! frame, 32 KiB per GiB), not to the theoretical physical-address space.
//!
//! The bitmap lives in RAM carved out of the map itself: `init` picks a
//! frame-aligned usable range below the early physical window, marks it
//! [`RegionKind::AllocatorMetadata`], rebuilds the map and only then builds
//! the segments, so the metadata can never be handed out. It is reached
//! through `memory::phys_to_virt` on every access, so it moves with the
//! physical window at the PDX-008H address-space switch.
//!
//! Only frames inside `Usable` regions are ever set. `free` re-validates a
//! frame against the map, so a caller cannot inject a reserved frame, and
//! rejects double frees. Segments are also created (with no bits set) for
//! boot-only regions (boot stack, boot page tables, boot info) so `reclaim`
//! can later return them without resizing anything.
//!
//! Allocation order is deterministic: within a segment the lowest free frame
//! is taken (a per-segment hint never passes a free frame), and the generic
//! allocator prefers Normal, then DMA32, then DMA memory.

use super::map::{MemoryMap, RegionKind, RegionList};

pub const FRAME_SIZE: u64 = 4096;
/// End of the ISA DMA zone.
pub const DMA_LIMIT: u64 = 16 << 20;
/// End of the DMA32 zone (32-bit device addressing).
pub const DMA32_LIMIT: u64 = 1 << 32;
/// Maximum segments (map regions plus zone splits).
pub const MAX_SEGMENTS: usize = super::map::MAX_MAP_REGIONS + 8;
/// Spare bitmap words reserved when carving metadata, covering the extra
/// rounding of segments split by the carve itself.
const SLACK_WORDS: usize = 8;

/// Physical-memory zones.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Zone {
    /// Below 16 MiB (legacy ISA DMA). Used only when nothing else is left.
    Dma = 0,
    /// 16 MiB .. 4 GiB: reachable by 32-bit DMA engines.
    Dma32 = 1,
    /// 4 GiB and above.
    Normal = 2,
}

impl Zone {
    /// Generic allocation preference.
    const PREFERENCE: [Zone; 3] = [Zone::Normal, Zone::Dma32, Zone::Dma];

    pub const fn of(address: u64) -> Self {
        if address < DMA_LIMIT {
            Self::Dma
        } else if address < DMA32_LIMIT {
            Self::Dma32
        } else {
            Self::Normal
        }
    }

    /// Physical range `[start, end)` the zone covers.
    pub const fn range(self) -> (u64, u64) {
        match self {
            Self::Dma => (0, DMA_LIMIT),
            Self::Dma32 => (DMA_LIMIT, DMA32_LIMIT),
            Self::Normal => (DMA32_LIMIT, u64::MAX),
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Dma => "DMA",
            Self::Dma32 => "DMA32",
            Self::Normal => "Normal",
        }
    }
}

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
}

/// `count` physically contiguous frames starting at `start`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PhysRange {
    pub start: u64,
    pub frames: u64,
}

impl PhysRange {
    pub const fn end(&self) -> u64 {
        self.start + self.frames * FRAME_SIZE
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FreeError {
    /// The frame is not inside a usable region (reserved, kernel, boot, ...).
    NotAllocatable,
    /// The frame is already free.
    DoubleFree,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ContiguousError {
    /// Zero frames, or the byte size overflows.
    BadCount,
    /// Alignment is not a power of two of at least 4 KiB, or larger than the
    /// managed physical range.
    BadAlignment,
    /// Boundary is not a power of two, or smaller than the request.
    BadBoundary,
    /// `min_phys` >= `max_phys`.
    BadRange,
    /// No suitable free run exists (nothing was allocated).
    NoSpace,
}

/// PDX-008M: constraints for a physically contiguous allocation, shaped for
/// future device DMA (no IOMMU): every frame in `[min_phys, max_phys)`,
/// start aligned to `alignment`, and the run never crosses a multiple of
/// `boundary` (0 = no boundary).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ContiguousRequest {
    pub frames: u64,
    pub alignment: u64,
    pub min_phys: u64,
    pub max_phys: u64,
    pub boundary: u64,
}

impl ContiguousRequest {
    /// `frames` frames, 4 KiB aligned, anywhere, no boundary.
    pub const fn new(frames: u64) -> Self {
        Self {
            frames,
            alignment: FRAME_SIZE,
            min_phys: 0,
            max_phys: u64::MAX,
            boundary: 0,
        }
    }

    pub const fn align(mut self, alignment: u64) -> Self {
        self.alignment = alignment;
        self
    }

    pub const fn below(mut self, max_phys: u64) -> Self {
        self.max_phys = max_phys;
        self
    }

    pub const fn above(mut self, min_phys: u64) -> Self {
        self.min_phys = min_phys;
        self
    }

    pub const fn no_cross(mut self, boundary: u64) -> Self {
        self.boundary = boundary;
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InitError {
    /// More pool-capable segments than [`MAX_SEGMENTS`].
    TooManySegments,
    /// No usable range below the early window can hold the bitmap.
    NoMetadataSpace,
    /// The metadata overlay did not fit in the input list.
    TooManyRegions,
    /// Supplied external storage is too small.
    StorageTooSmall,
}

/// Where the bitmap lives.
pub enum Metadata {
    /// Carve it from usable RAM ending at or below `window_limit` (must be
    /// reachable through the physical window now and after the switch).
    Carve { window_limit: u64 },
    /// Caller-owned storage of `words` u64s (synthetic self-tests only).
    External { pointer: *mut u64, words: usize },
}

#[derive(Clone, Copy, Debug)]
pub struct FrameStats {
    /// Frames that entered the pool (init plus reclaims).
    pub allocatable: usize,
    /// Frames currently free.
    pub free: usize,
    /// Pool frames per zone (indexed by `Zone as usize`).
    pub zone_total: [usize; 3],
    /// Free frames per zone.
    pub zone_free: [usize; 3],
    /// Usable bytes at or above the managed limit (not allocatable;
    /// reported, never silently dropped).
    pub unmanaged_usable_bytes: u64,
    /// End of the highest pool frame (0 when empty).
    pub highest_managed: u64,
    /// The managed physical limit (min of MAXPHYADDR and direct-map capacity).
    pub managed_limit: u64,
    /// Bitmap metadata range `[start, end)` (0, 0 for external storage).
    pub metadata: (u64, u64),
    pub segments: usize,
    /// End of the highest frame ever handed out since boot.
    pub highest_allocated: u64,
}

#[derive(Clone, Copy)]
struct Segment {
    start: u64,
    frames: u64,
    /// First bitmap word of this segment.
    word: usize,
    /// Free bits in this segment.
    free: u64,
    /// Bits that have ever been made available (pool frames).
    pool: u64,
    /// No free bit lies in a word below `hint`.
    hint: usize,
    zone: Zone,
    kind: RegionKind,
}

impl Segment {
    const EMPTY: Self = Self {
        start: 0,
        frames: 0,
        word: 0,
        free: 0,
        pool: 0,
        hint: 0,
        zone: Zone::Dma,
        kind: RegionKind::Usable,
    };

    const fn end(&self) -> u64 {
        self.start + self.frames * FRAME_SIZE
    }

    const fn words(&self) -> usize {
        self.frames.div_ceil(64) as usize
    }
}

const fn pool_capable(kind: RegionKind) -> bool {
    matches!(
        kind,
        RegionKind::Usable
            | RegionKind::BootstrapStack
            | RegionKind::BootstrapPageTables
            | RegionKind::BootInfo
    )
}

pub struct FrameAllocator {
    map: MemoryMap,
    segments: [Segment; MAX_SEGMENTS],
    count: usize,
    /// Bitmap location: physical (carved) or a raw pointer (external).
    bitmap_phys: u64,
    bitmap_pointer: usize,
    bitmap_words: usize,
    metadata: (u64, u64),
    managed_limit: u64,
    allocatable: usize,
    free: usize,
    zone_total: [usize; 3],
    zone_free: [usize; 3],
    unmanaged_usable_bytes: u64,
    highest_allocated: u64,
}

// SAFETY: the external bitmap pointer is only used by its single owner
// (self-tests); the carved bitmap is reached through the physical window.
unsafe impl Send for FrameAllocator {}

impl FrameAllocator {
    pub const fn new() -> Self {
        Self {
            map: MemoryMap::EMPTY,
            segments: [Segment::EMPTY; MAX_SEGMENTS],
            count: 0,
            bitmap_phys: 0,
            bitmap_pointer: 0,
            bitmap_words: 0,
            metadata: (0, 0),
            managed_limit: 0,
            allocatable: 0,
            free: 0,
            zone_total: [0; 3],
            zone_free: [0; 3],
            unmanaged_usable_bytes: 0,
            highest_allocated: 0,
        }
    }

    /// Build the memory map from `inputs`, place the bitmap, and populate the
    /// pool from every usable frame below `managed_limit`. Works in place
    /// (the allocator is ~15 KiB; keep it off the bootstrap stack).
    pub fn init(
        &mut self,
        inputs: &mut RegionList,
        managed_limit: u64,
        metadata: Metadata,
    ) -> Result<(), InitError> {
        self.managed_limit = managed_limit & !(FRAME_SIZE - 1);
        self.map.rebuild(inputs);
        let mut words = self.build_segments()?;
        match metadata {
            Metadata::Carve { window_limit } => {
                let capacity = words + SLACK_WORDS;
                let bytes = (capacity as u64 * 8).next_multiple_of(FRAME_SIZE);
                let start = self
                    .find_metadata_spot(bytes, window_limit.min(self.managed_limit))
                    .ok_or(InitError::NoMetadataSpace)?;
                inputs
                    .push(start, start + bytes, RegionKind::AllocatorMetadata)
                    .map_err(|_| InitError::TooManyRegions)?;
                self.map.rebuild(inputs);
                words = self.build_segments()?;
                if words > capacity {
                    return Err(InitError::NoMetadataSpace);
                }
                self.bitmap_phys = start;
                self.bitmap_pointer = 0;
                self.bitmap_words = capacity;
                self.metadata = (start, start + bytes);
            }
            Metadata::External {
                pointer,
                words: available,
            } => {
                if available < words {
                    return Err(InitError::StorageTooSmall);
                }
                self.bitmap_phys = 0;
                self.bitmap_pointer = pointer as usize;
                self.bitmap_words = available;
                self.metadata = (0, 0);
            }
        }
        // Zero the bitmap, then set every usable segment.
        let bitmap = self.bitmap();
        for index in 0..self.bitmap_words {
            // SAFETY: `bitmap` points to `bitmap_words` owned words.
            unsafe { bitmap.add(index).write(0) };
        }
        self.allocatable = 0;
        self.free = 0;
        self.zone_total = [0; 3];
        self.zone_free = [0; 3];
        for index in 0..self.count {
            if self.segments[index].kind == RegionKind::Usable {
                self.fill_segment(index);
            }
        }
        self.unmanaged_usable_bytes = self
            .map
            .regions()
            .iter()
            .filter(|region| region.kind == RegionKind::Usable && region.end > self.managed_limit)
            .map(|region| region.end - region.start.max(self.managed_limit))
            .sum();
        Ok(())
    }

    /// Split pool-capable regions into zone-pure, frame-aligned segments
    /// below the managed limit. Returns the bitmap words needed.
    fn build_segments(&mut self) -> Result<usize, InitError> {
        self.count = 0;
        let mut words = 0;
        for region in self.map.regions() {
            if !pool_capable(region.kind) {
                continue;
            }
            // Round inward so partial frames at either edge are excluded.
            let mut start = region.start.next_multiple_of(FRAME_SIZE);
            let end = (region.end & !(FRAME_SIZE - 1)).min(self.managed_limit);
            while start < end {
                let zone = Zone::of(start);
                let piece_end = end.min(zone.range().1);
                let segment = self
                    .segments
                    .get_mut(self.count)
                    .ok_or(InitError::TooManySegments)?;
                *segment = Segment {
                    start,
                    frames: (piece_end - start) / FRAME_SIZE,
                    word: words,
                    free: 0,
                    pool: 0,
                    hint: 0,
                    zone,
                    kind: region.kind,
                };
                words += segment.words();
                self.count += 1;
                start = piece_end;
            }
        }
        Ok(words)
    }

    /// Highest frame-aligned usable range of `bytes` ending at or below
    /// `limit`, preferring addresses at or above 16 MiB.
    fn find_metadata_spot(&self, bytes: u64, limit: u64) -> Option<u64> {
        for floor in [DMA_LIMIT, 0] {
            let mut best = None;
            for region in self.map.regions() {
                if region.kind != RegionKind::Usable {
                    continue;
                }
                let start = region.start.next_multiple_of(FRAME_SIZE).max(floor);
                let end = (region.end & !(FRAME_SIZE - 1)).min(limit);
                if end > start && end - start >= bytes {
                    best = Some(end - bytes);
                }
            }
            if best.is_some() {
                return best;
            }
        }
        None
    }

    fn bitmap(&self) -> *mut u64 {
        if self.bitmap_pointer != 0 {
            return self.bitmap_pointer as *mut u64;
        }
        match super::phys_to_virt(self.bitmap_phys, self.bitmap_words as u64 * 8) {
            Some(pointer) => pointer.cast(),
            None => panic!("frame bitmap outside the physical window"),
        }
    }

    fn word(&self, index: usize) -> u64 {
        debug_assert!(index < self.bitmap_words);
        // SAFETY: index < bitmap_words (segment words were sized at init).
        unsafe { self.bitmap().add(index).read() }
    }

    fn set_word(&mut self, index: usize, value: u64) {
        debug_assert!(index < self.bitmap_words);
        // SAFETY: as in `word`.
        unsafe { self.bitmap().add(index).write(value) };
    }

    fn bit(&self, segment: usize, frame: u64) -> bool {
        let seg = &self.segments[segment];
        self.word(seg.word + (frame / 64) as usize) & (1 << (frame % 64)) != 0
    }

    /// Set every bit of a segment that is not yet free (pool entry).
    fn fill_segment(&mut self, index: usize) -> usize {
        let mut added = 0;
        let seg = self.segments[index];
        for word in 0..seg.words() {
            let first = word as u64 * 64;
            let valid = if first + 64 <= seg.frames {
                u64::MAX
            } else {
                (1u64 << (seg.frames - first)) - 1
            };
            let old = self.word(seg.word + word);
            added += (valid & !old).count_ones() as usize;
            self.set_word(seg.word + word, old | valid);
        }
        let zone = seg.zone as usize;
        let seg = &mut self.segments[index];
        seg.free += added as u64;
        seg.pool += added as u64;
        seg.hint = 0;
        self.allocatable += added;
        self.free += added;
        self.zone_total[zone] += added;
        self.zone_free[zone] += added;
        added
    }

    fn take(&mut self, segment: usize, frame: u64) -> PhysFrame {
        let seg = self.segments[segment];
        let word = seg.word + (frame / 64) as usize;
        let value = self.word(word) & !(1 << (frame % 64));
        self.set_word(word, value);
        self.segments[segment].free -= 1;
        self.free -= 1;
        self.zone_free[seg.zone as usize] -= 1;
        let address = seg.start + frame * FRAME_SIZE;
        self.highest_allocated = self.highest_allocated.max(address + FRAME_SIZE);
        PhysFrame(address)
    }

    /// Lowest free frame of `segment` whose end is at or below `limit`.
    fn lowest_in(&mut self, segment: usize, limit: u64) -> Option<PhysFrame> {
        let seg = self.segments[segment];
        if seg.free == 0 || seg.start + FRAME_SIZE > limit {
            return None;
        }
        let frames = seg.frames.min((limit - seg.start) / FRAME_SIZE);
        let words = frames.div_ceil(64) as usize;
        for index in seg.hint..words {
            let mut bits = self.word(seg.word + index);
            let first = index as u64 * 64;
            if first + 64 > frames {
                bits &= (1u64 << (frames - first)) - 1;
            }
            if bits != 0 {
                if frames == seg.frames {
                    // Only an unconstrained scan may advance the hint.
                    self.segments[segment].hint = index;
                }
                return Some(self.take(segment, first + u64::from(bits.trailing_zeros())));
            }
        }
        None
    }

    /// Generic allocation: lowest free frame in the most preferred zone
    /// (Normal, then DMA32, then DMA).
    pub fn allocate(&mut self) -> Option<PhysFrame> {
        self.allocate_within(u64::MAX)
    }

    /// Generic preference, restricted to frames ending at or below `limit`
    /// (the physical window before the address-space switch).
    pub fn allocate_within(&mut self, limit: u64) -> Option<PhysFrame> {
        if self.free == 0 {
            return None;
        }
        for zone in Zone::PREFERENCE {
            if self.zone_free[zone as usize] == 0 {
                continue;
            }
            for index in 0..self.count {
                if self.segments[index].zone == zone {
                    if let Some(frame) = self.lowest_in(index, limit) {
                        return Some(frame);
                    }
                }
            }
        }
        None
    }

    /// Lowest-addressed free frame that ends at or below `limit`.
    pub fn allocate_below(&mut self, limit: u64) -> Option<PhysFrame> {
        for index in 0..self.count {
            if let Some(frame) = self.lowest_in(index, limit) {
                return Some(frame);
            }
        }
        None
    }

    /// Lowest free frame of `zone`.
    pub fn allocate_from_zone(&mut self, zone: Zone) -> Option<PhysFrame> {
        if self.zone_free[zone as usize] == 0 {
            return None;
        }
        for index in 0..self.count {
            if self.segments[index].zone == zone {
                if let Some(frame) = self.lowest_in(index, u64::MAX) {
                    return Some(frame);
                }
            }
        }
        None
    }

    fn segment_of(&self, address: u64) -> Option<usize> {
        let segments = &self.segments[..self.count];
        let index = segments.partition_point(|seg| seg.end() <= address);
        (index < self.count && segments[index].start <= address).then_some(index)
    }

    fn validate_allocated(&self, frame: PhysFrame) -> Result<(usize, u64), FreeError> {
        let segment = self
            .segment_of(frame.start())
            .ok_or(FreeError::NotAllocatable)?;
        if !self.map.is_usable_range(frame.start(), frame.end()) {
            return Err(FreeError::NotAllocatable);
        }
        let index = (frame.start() - self.segments[segment].start) / FRAME_SIZE;
        if self.bit(segment, index) {
            return Err(FreeError::DoubleFree);
        }
        Ok((segment, index))
    }

    fn release(&mut self, segment: usize, index: u64) {
        let seg = self.segments[segment];
        let word = seg.word + (index / 64) as usize;
        let value = self.word(word) | 1 << (index % 64);
        self.set_word(word, value);
        let seg = &mut self.segments[segment];
        seg.free += 1;
        // Keep reuse deterministic: the lowest freed frame is handed out next.
        seg.hint = seg.hint.min((index / 64) as usize);
        self.free += 1;
        self.zone_free[seg.zone as usize] += 1;
    }

    pub fn free(&mut self, frame: PhysFrame) -> Result<(), FreeError> {
        let (segment, index) = self.validate_allocated(frame)?;
        self.release(segment, index);
        Ok(())
    }

    /// Allocate physically contiguous frames per `request`. All or nothing.
    /// Without a DMA32-or-lower `max_phys`, Normal memory is preferred, then
    /// DMA32, then DMA.
    pub fn allocate_contiguous(
        &mut self,
        request: ContiguousRequest,
    ) -> Result<PhysRange, ContiguousError> {
        let count = request.frames;
        let alignment = request.alignment;
        let bytes = count
            .checked_mul(FRAME_SIZE)
            .filter(|&bytes| count > 0 && bytes <= self.managed_limit)
            .ok_or(ContiguousError::BadCount)?;
        if !alignment.is_power_of_two()
            || alignment < FRAME_SIZE
            || alignment > self.managed_limit.max(FRAME_SIZE)
        {
            return Err(ContiguousError::BadAlignment);
        }
        if request.boundary != 0
            && (!request.boundary.is_power_of_two() || request.boundary < bytes)
        {
            return Err(ContiguousError::BadBoundary);
        }
        let limit = request.max_phys.min(self.managed_limit);
        if request.min_phys >= limit {
            return Err(ContiguousError::BadRange);
        }
        if bytes > self.free as u64 * FRAME_SIZE {
            return Err(ContiguousError::NoSpace);
        }
        for floor in [DMA32_LIMIT, DMA_LIMIT, 0] {
            let floor = floor.max(request.min_phys);
            if let Some(start) = self.find_run(bytes, alignment, request.boundary, floor, limit) {
                let mut segment = self.segment_of(start).expect("run start is managed");
                let mut address = start;
                while address < start + bytes {
                    while self.segments[segment].end() <= address {
                        segment += 1;
                    }
                    let index = (address - self.segments[segment].start) / FRAME_SIZE;
                    self.take(segment, index);
                    address += FRAME_SIZE;
                }
                return Ok(PhysRange {
                    start,
                    frames: count,
                });
            }
        }
        Err(ContiguousError::NoSpace)
    }

    /// First aligned run of `bytes` free frames inside [floor, limit) that
    /// stays within physically adjacent segments.
    fn find_run(
        &self,
        bytes: u64,
        alignment: u64,
        boundary: u64,
        floor: u64,
        limit: u64,
    ) -> Option<u64> {
        let mut first = 0;
        while first < self.count {
            // Extend over physically adjacent segments (a zone split).
            let mut last = first;
            while last + 1 < self.count
                && self.segments[last].end() == self.segments[last + 1].start
            {
                last += 1;
            }
            let run_start = self.segments[first].start.max(floor);
            let run_end = self.segments[last].end().min(limit);
            let mut candidate = run_start.checked_next_multiple_of(alignment)?;
            let mut segment = first;
            while candidate
                .checked_add(bytes)
                .is_some_and(|end| end <= run_end)
            {
                // No-cross: move to the next boundary if the run would span one.
                if boundary != 0 && candidate / boundary != (candidate + bytes - 1) / boundary {
                    candidate = (candidate / boundary + 1)
                        .checked_mul(boundary)?
                        .checked_next_multiple_of(alignment)?;
                    segment = first;
                    continue;
                }
                // Find the first non-free frame in [candidate, candidate+bytes).
                let mut blocked = None;
                let mut address = candidate;
                while address < candidate + bytes {
                    while self.segments[segment].end() <= address {
                        segment += 1;
                    }
                    let seg = &self.segments[segment];
                    if seg.start > address || !self.bit(segment, (address - seg.start) / FRAME_SIZE)
                    {
                        blocked = Some(address);
                        break;
                    }
                    address += FRAME_SIZE;
                }
                match blocked {
                    None => return Some(candidate),
                    Some(address) => {
                        candidate = (address + FRAME_SIZE).checked_next_multiple_of(alignment)?;
                        segment = first;
                    }
                }
            }
            first = last + 1;
        }
        None
    }

    /// Free a range from [`allocate_contiguous`]. Validates every frame
    /// first; on error nothing is freed.
    pub fn free_contiguous(&mut self, range: PhysRange) -> Result<(), FreeError> {
        let bytes = range.frames.checked_mul(FRAME_SIZE);
        if range.frames == 0
            || bytes
                .and_then(|bytes| range.start.checked_add(bytes))
                .is_none()
        {
            return Err(FreeError::NotAllocatable);
        }
        let frame_at = |i: u64| PhysFrame::from_start(range.start + i * FRAME_SIZE);
        for i in 0..range.frames {
            let frame = frame_at(i).ok_or(FreeError::NotAllocatable)?;
            self.validate_allocated(frame)?;
        }
        for i in 0..range.frames {
            let frame = frame_at(i).expect("validated");
            let (segment, index) = self.validate_allocated(frame).expect("validated");
            self.release(segment, index);
        }
        Ok(())
    }

    /// PDX-008H: return a boot-only range (`kind` regions inside
    /// `[start, end)`) to the pool. Returns the number of frames added.
    pub fn reclaim(&mut self, kind: RegionKind, start: u64, end: u64) -> usize {
        let mut ranges = [(0u64, 0u64); 4];
        let changed = self.map.reclaim(kind, start, end, &mut ranges);
        let mut added = 0;
        for &(first, last) in &ranges[..changed] {
            for index in 0..self.count {
                let seg = self.segments[index];
                if seg.kind == kind && first <= seg.start && seg.end() <= last {
                    self.segments[index].kind = RegionKind::Usable;
                    added += self.fill_segment(index);
                }
            }
        }
        added
    }

    /// True when `frame` is in the pool (free or allocated) by construction.
    pub fn is_allocatable(&self, frame: PhysFrame) -> bool {
        self.segment_of(frame.start()).is_some()
            && self.map.is_usable_range(frame.start(), frame.end())
    }

    /// True when the frame's bit is currently set (free).
    pub fn is_free_frame(&self, frame: PhysFrame) -> bool {
        self.segment_of(frame.start()).is_some_and(|segment| {
            self.bit(
                segment,
                (frame.start() - self.segments[segment].start) / FRAME_SIZE,
            )
        })
    }

    pub fn stats(&self) -> FrameStats {
        let highest = self.segments[..self.count]
            .iter()
            .filter(|seg| seg.pool > 0)
            .map(Segment::end)
            .max()
            .unwrap_or(0);
        FrameStats {
            allocatable: self.allocatable,
            free: self.free,
            zone_total: self.zone_total,
            zone_free: self.zone_free,
            unmanaged_usable_bytes: self.unmanaged_usable_bytes,
            highest_managed: highest,
            managed_limit: self.managed_limit,
            metadata: self.metadata,
            segments: self.count,
            highest_allocated: self.highest_allocated,
        }
    }

    /// PDX-008M metadata audit: recompute every counter from the bitmap and
    /// check that no bit is set outside a segment's frames or in a segment
    /// that is not (yet) usable. Returns a description of the first problem.
    pub fn check_consistency(&self) -> Result<(), &'static str> {
        let mut free = 0usize;
        let mut zone_free = [0usize; 3];
        let mut pool = 0usize;
        for index in 0..self.count {
            let seg = &self.segments[index];
            let mut seg_free = 0u64;
            for word in 0..seg.words() {
                let bits = self.word(seg.word + word);
                let first = word as u64 * 64;
                if first + 64 > seg.frames && bits >> (seg.frames - first) != 0 {
                    return Err("bit set beyond a segment's last frame");
                }
                if word < seg.hint && bits != 0 {
                    return Err("free frame below a segment hint");
                }
                seg_free += u64::from(bits.count_ones());
            }
            if seg.kind != RegionKind::Usable && (seg_free != 0 || seg.pool != 0) {
                return Err("free bits in a non-usable segment");
            }
            if seg_free != seg.free {
                return Err("segment free count differs from its bitmap");
            }
            if seg.end() > self.managed_limit {
                return Err("segment above the managed limit");
            }
            if index > 0 && self.segments[index - 1].end() > seg.start {
                return Err("segments overlap or are unsorted");
            }
            if Zone::of(seg.start) != seg.zone || Zone::of(seg.end() - 1) != seg.zone {
                return Err("segment crosses a zone boundary");
            }
            free += seg_free as usize;
            zone_free[seg.zone as usize] += seg_free as usize;
            pool += seg.pool as usize;
        }
        if free != self.free || zone_free != self.zone_free {
            return Err("global or zone free count differs from the bitmap");
        }
        if pool != self.allocatable || self.zone_total.iter().sum::<usize>() != pool {
            return Err("pool counts disagree");
        }
        Ok(())
    }

    /// Bitmap words the segments actually use (metadata proportional to
    /// managed RAM, independent of the highest physical address).
    pub fn metadata_words_used(&self) -> usize {
        self.segments[..self.count]
            .last()
            .map_or(0, |seg| seg.word + seg.words())
    }

    /// Bitmap words in use (for reporting metadata scaling).
    pub fn bitmap_words(&self) -> usize {
        self.bitmap_words
    }

    pub fn map(&self) -> &MemoryMap {
        &self.map
    }
}
