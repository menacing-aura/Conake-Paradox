//! Paradox-owned physical memory map.
//!
//! Boot protocols (Multiboot2 today, UEFI later) translate their own data into
//! a [`RegionList`] of raw, possibly overlapping ranges. [`MemoryMap::build`]
//! then produces a sorted, non-overlapping map in which every byte has exactly
//! one [`RegionKind`]. Overlaps are resolved by kind priority, so anything that
//! is not plain usable RAM always wins over `Usable`. Gaps (addresses no input
//! covers) are simply absent from the map and are never usable.

use core::fmt;

/// What a physical range is used for. Ordered here from lowest to highest
/// precedence when ranges overlap (see [`RegionKind::priority`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RegionKind {
    /// Free RAM reported by firmware and not claimed by anything below.
    Usable,
    /// 0..1 MiB: real-mode IVT/BDA/EBDA, VGA memory, option ROMs, BIOS.
    LegacyLowMemory,
    /// ACPI tables; reclaimable only after ACPI has been parsed.
    AcpiReclaimable,
    /// The loaded kernel image, including .bss and inter-segment padding.
    KernelImage,
    /// Boot-protocol information structures (e.g. Multiboot2 info). GRUB may
    /// place these in padding inside the kernel's page range.
    BootInfo,
    /// The bootstrap stack the trampoline runs `_start()` on.
    BootstrapStack,
    /// The bootstrap page tables currently loaded in CR3.
    BootstrapPageTables,
    /// PDX-008M: one low page kept for future SMP AP startup (SIPI target).
    ApTrampoline,
    /// PDX-008M: the frame allocator's bitmap, carved from usable RAM.
    AllocatorMetadata,
    /// Firmware-reserved range.
    Reserved,
    /// Firmware type Paradox does not recognize; treated as reserved.
    Unknown,
    /// ACPI non-volatile storage; must never be touched.
    AcpiNvs,
    /// Defective RAM reported by firmware.
    BadMemory,
}

impl RegionKind {
    const fn priority(self) -> u8 {
        match self {
            Self::Usable => 0,
            Self::LegacyLowMemory => 1,
            Self::AcpiReclaimable => 2,
            Self::KernelImage => 3,
            Self::BootInfo => 4,
            Self::BootstrapStack => 5,
            Self::BootstrapPageTables => 6,
            Self::ApTrampoline => 7,
            Self::AllocatorMetadata => 8,
            Self::Reserved | Self::Unknown => 9,
            Self::AcpiNvs => 10,
            Self::BadMemory => 11,
        }
    }

    /// RAM the kernel may reach through the direct map (write-back):
    /// usable and kernel/boot-owned memory and ACPI tables. Reserved,
    /// ACPI NVS, bad, unknown and legacy low memory are not RAM here.
    pub const fn is_ram(self) -> bool {
        matches!(
            self,
            Self::Usable
                | Self::AcpiReclaimable
                | Self::KernelImage
                | Self::BootInfo
                | Self::BootstrapStack
                | Self::BootstrapPageTables
                | Self::AllocatorMetadata
                | Self::ApTrampoline
        )
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Usable => "usable",
            Self::LegacyLowMemory => "legacy-low",
            Self::AcpiReclaimable => "acpi-reclaimable",
            Self::BootInfo => "boot-info",
            Self::KernelImage => "kernel",
            Self::BootstrapStack => "boot-stack",
            Self::BootstrapPageTables => "boot-page-tables",
            Self::AllocatorMetadata => "frame-bitmap",
            Self::ApTrampoline => "ap-trampoline",
            Self::Reserved => "reserved",
            Self::Unknown => "unknown",
            Self::AcpiNvs => "acpi-nvs",
            Self::BadMemory => "bad",
        }
    }
}

/// Half-open physical range `[start, end)` of one kind.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MemoryRegion {
    pub start: u64,
    pub end: u64,
    pub kind: RegionKind,
}

impl MemoryRegion {
    // `Usable` has discriminant 0, keeping empty statics in .bss.
    const EMPTY: Self = Self {
        start: 0,
        end: 0,
        kind: RegionKind::Usable,
    };

    pub const fn len(&self) -> u64 {
        self.end - self.start
    }

    pub const fn overlaps(&self, start: u64, end: u64) -> bool {
        self.start < end && start < self.end
    }
}

impl fmt::Display for MemoryRegion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:#014x}-{:#014x} {:>10} KiB {}",
            self.start,
            self.end,
            self.len() / 1024,
            self.kind.name()
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MapError {
    /// More input ranges than the fixed-capacity list holds.
    TooManyRegions,
    /// `end < start`.
    InvertedRange,
    /// `start + len` overflows 64 bits.
    Overflow,
}

/// Maximum raw input ranges (firmware entries plus kernel overlays).
pub const MAX_INPUT_REGIONS: usize = 96;
/// A map built from N inputs has at most 2N - 1 regions.
pub const MAX_MAP_REGIONS: usize = 2 * MAX_INPUT_REGIONS;

/// Fixed-capacity list of raw, possibly overlapping input ranges.
pub struct RegionList {
    regions: [MemoryRegion; MAX_INPUT_REGIONS],
    len: usize,
}

impl RegionList {
    pub const fn new() -> Self {
        Self {
            regions: [MemoryRegion::EMPTY; MAX_INPUT_REGIONS],
            len: 0,
        }
    }

    /// Add `[start, start + len)`, rejecting arithmetic overflow (PDX-008M:
    /// firmware entries near the top of the address space).
    pub fn push_len(&mut self, start: u64, len: u64, kind: RegionKind) -> Result<(), MapError> {
        let end = start.checked_add(len).ok_or(MapError::Overflow)?;
        self.push(start, end, kind)
    }

    /// PDX-008M semantic rounding for firmware entries: usable RAM rounds
    /// inward to whole pages (a partial page is never usable), every other
    /// kind rounds outward (a page touched by a reserved byte is reserved).
    /// Zero-length and sub-page usable entries vanish.
    pub fn push_firmware(
        &mut self,
        start: u64,
        end: u64,
        kind: RegionKind,
    ) -> Result<(), MapError> {
        if end < start {
            return Err(MapError::InvertedRange);
        }
        if end == start {
            return Ok(());
        }
        const PAGE: u64 = 4096;
        let (start, end) = if kind == RegionKind::Usable {
            (
                start
                    .checked_next_multiple_of(PAGE)
                    .ok_or(MapError::Overflow)?,
                end & !(PAGE - 1),
            )
        } else {
            (
                start & !(PAGE - 1),
                end.checked_next_multiple_of(PAGE)
                    .ok_or(MapError::Overflow)?,
            )
        };
        if start >= end {
            return Ok(());
        }
        self.push(start, end, kind)
    }

    /// Add a range. Empty ranges are accepted and ignored.
    pub fn push(&mut self, start: u64, end: u64, kind: RegionKind) -> Result<(), MapError> {
        if end < start {
            return Err(MapError::InvertedRange);
        }
        if end == start {
            return Ok(());
        }
        let slot = self
            .regions
            .get_mut(self.len)
            .ok_or(MapError::TooManyRegions)?;
        *slot = MemoryRegion { start, end, kind };
        self.len += 1;
        Ok(())
    }

    pub fn as_slice(&self) -> &[MemoryRegion] {
        &self.regions[..self.len]
    }
}

/// Sorted, non-overlapping, merged physical memory map.
#[derive(Clone)]
pub struct MemoryMap {
    regions: [MemoryRegion; MAX_MAP_REGIONS],
    len: usize,
}

impl MemoryMap {
    pub const EMPTY: Self = Self {
        regions: [MemoryRegion::EMPTY; MAX_MAP_REGIONS],
        len: 0,
    };

    /// Resolve `inputs` into a disjoint map by boundary sweep, in place (the
    /// map is ~4.6 KiB, so it is kept out of the small bootstrap stack). For every
    /// elementary interval between consecutive input boundaries, the covering
    /// input with the highest-priority kind wins. Adjacent intervals of the
    /// same kind are merged.
    pub fn rebuild(&mut self, inputs: &RegionList) {
        let mut boundaries = [0u64; 2 * MAX_INPUT_REGIONS];
        let mut count = 0;
        for region in inputs.as_slice() {
            boundaries[count] = region.start;
            boundaries[count + 1] = region.end;
            count += 2;
        }
        let boundaries = &mut boundaries[..count];
        boundaries.sort_unstable();

        self.len = 0;
        let mut previous = None;
        for &boundary in boundaries.iter() {
            let Some(start) = previous.replace(boundary) else {
                continue;
            };
            if start == boundary {
                continue;
            }
            let end = boundary;
            let winner = inputs
                .as_slice()
                .iter()
                .filter(|region| region.start <= start && region.end >= end)
                .map(|region| region.kind)
                .max_by_key(|kind| kind.priority());
            if let Some(kind) = winner {
                self.append(start, end, kind);
            }
        }
    }

    fn append(&mut self, start: u64, end: u64, kind: RegionKind) {
        if let Some(last) = self.regions[..self.len].last_mut() {
            if last.kind == kind && last.end == start {
                last.end = end;
                return;
            }
        }
        // Capacity is guaranteed: N inputs give at most 2N - 1 intervals.
        self.regions[self.len] = MemoryRegion { start, end, kind };
        self.len += 1;
    }

    pub fn regions(&self) -> &[MemoryRegion] {
        &self.regions[..self.len]
    }

    /// True when `[start, end)` lies entirely inside one usable region.
    /// Merging guarantees a contiguous usable span is a single region.
    pub fn is_usable_range(&self, start: u64, end: u64) -> bool {
        self.regions().iter().any(|region| {
            region.kind == RegionKind::Usable && region.start <= start && end <= region.end
        })
    }

    /// PDX-008H: turn every `kind` region lying inside `[start, end)` into
    /// `Usable`, then merge equal neighbours. Returns the ranges changed.
    pub fn reclaim(
        &mut self,
        kind: RegionKind,
        start: u64,
        end: u64,
        out: &mut [(u64, u64)],
    ) -> usize {
        let mut changed = 0;
        for region in &mut self.regions[..self.len] {
            if region.kind == kind
                && start <= region.start
                && region.end <= end
                && changed < out.len()
            {
                region.kind = RegionKind::Usable;
                out[changed] = (region.start, region.end);
                changed += 1;
            }
        }
        let mut write = 0;
        for read in 0..self.len {
            let region = self.regions[read];
            if write > 0 {
                let last = &mut self.regions[write - 1];
                if last.kind == region.kind && last.end == region.start {
                    last.end = region.end;
                    continue;
                }
            }
            self.regions[write] = region;
            write += 1;
        }
        self.len = write;
        changed
    }

    /// True when any byte of `[start, end)` is RAM ([`RegionKind::is_ram`]).
    pub fn overlaps_ram(&self, start: u64, end: u64) -> bool {
        self.regions()
            .iter()
            .any(|region| region.kind.is_ram() && region.overlaps(start, end))
    }

    /// True when every byte of `[start, end)` is RAM (no gap, no non-RAM
    /// region inside).
    pub fn is_ram_range(&self, start: u64, end: u64) -> bool {
        let mut cursor = start;
        for region in self.regions() {
            if region.end <= cursor {
                continue;
            }
            if region.start > cursor || !region.kind.is_ram() {
                return false;
            }
            cursor = region.end;
            if cursor >= end {
                return true;
            }
        }
        cursor >= end
    }

    /// Total bytes of regions matching `kind`.
    pub fn bytes_of(&self, kind: RegionKind) -> u64 {
        self.regions()
            .iter()
            .filter(|region| region.kind == kind)
            .map(MemoryRegion::len)
            .sum()
    }

    /// Total bytes described by the map, of any kind.
    pub fn total_bytes(&self) -> u64 {
        self.regions().iter().map(MemoryRegion::len).sum()
    }
}
