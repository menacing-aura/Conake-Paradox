//! PDX-008M: synthetic firmware memory-map torture tests.
//!
//! Each case feeds hand-written (often hostile) firmware entries through the
//! same conversion (`multiboot2::firmware_region`), normalization
//! (`MemoryMap`) and allocator code the kernel uses, with the bitmap in
//! scratch RAM instead of carved from the map. An independent oracle derived
//! from the raw entries decides which frames may be handed out: a frame is
//! allowed only if a `Usable` entry covers it and no other entry touches it.
//! Every case drains its allocator completely, checks every frame against the
//! oracle, checks uniqueness, exhaustion and counts, frees everything, and
//! audits the allocator metadata. Bounded output: one line per case.
//!
//! Runs at boot after the address-space switch (it needs the heap and the
//! direct map); panics with the case name on failure.

use alloc::boxed::Box;
use core::alloc::Layout;
use core::fmt::Write;

use super::frame::{
    ContiguousError, FrameAllocator, Metadata, PhysFrame, PhysRange, Zone, DMA32_LIMIT, FRAME_SIZE,
};
use super::map::{MapError, RegionKind, RegionList};
use crate::boot::multiboot2::firmware_region;
use crate::serial::Serial;

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;
const USABLE: u32 = 1;
const RESERVED: u32 = 2;
const ACPI: u32 = 3;
const NVS: u32 = 4;
const BAD: u32 = 5;
const UNKNOWN: u32 = 12;

macro_rules! check {
    ($case:expr, $condition:expr, $($message:tt)+) => {
        if !$condition {
            panic!("memory torture failed [{}]: {}", $case, format_args!($($message)+));
        }
    };
}

fn report(args: core::fmt::Arguments<'_>) {
    let _ = writeln!(Serial, "[paradox] memory torture: {args}");
}

/// Raw firmware entry: (base, length, Multiboot2 type).
type Entry = (u64, u64, u32);

/// Scratch bitmap storage from the real allocator, reached via the direct map.
struct Storage {
    range: PhysRange,
}

impl Storage {
    fn new(words: u64) -> Self {
        let frames = (words * 8).div_ceil(FRAME_SIZE);
        let range = super::allocate_contiguous(frames, FRAME_SIZE, u64::MAX)
            .expect("memory torture: no scratch bitmap storage");
        Self { range }
    }

    fn pointer(&self) -> *mut u64 {
        super::phys_to_virt(self.range.start, self.range.frames * FRAME_SIZE)
            .expect("scratch bitmap in the direct map")
            .cast()
    }

    fn words(&self) -> usize {
        (self.range.frames * FRAME_SIZE / 8) as usize
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        super::free_contiguous(self.range).expect("freeing scratch bitmap");
    }
}

fn new_allocator() -> Box<FrameAllocator> {
    let layout = Layout::new::<FrameAllocator>();
    // SAFETY: an all-zero FrameAllocator is its `new()` state (empty map,
    // empty segments, `Usable`/`Dma` discriminants are 0, no storage).
    unsafe {
        let pointer = alloc::alloc::alloc_zeroed(layout).cast::<FrameAllocator>();
        assert!(!pointer.is_null(), "memory torture: heap exhausted");
        Box::from_raw(pointer)
    }
}

struct Case {
    name: &'static str,
    entries: &'static [Entry],
    phys_limit: u64,
}

fn build(case: &Case, storage: &Storage) -> Box<FrameAllocator> {
    let mut inputs = RegionList::new();
    for &(base, length, kind) in case.entries {
        let (start, end, kind) = firmware_region(base, length, kind, case.phys_limit);
        inputs.push(start, end, kind).expect("torture input");
    }
    let mut frames = new_allocator();
    frames
        .init(
            &mut inputs,
            case.phys_limit,
            Metadata::External {
                pointer: storage.pointer(),
                words: storage.words(),
            },
        )
        .unwrap_or_else(|error| panic!("memory torture failed [{}]: init {error:?}", case.name));
    frames
}

/// Oracle: may this frame be handed out, judging only from raw entries?
fn allowed(case: &Case, frame: u64) -> bool {
    let end = frame + FRAME_SIZE;
    if end > case.phys_limit {
        return false;
    }
    let mut usable = false;
    for &(base, length, kind) in case.entries {
        let entry_end = base.saturating_add(length);
        if base >= end || entry_end <= frame {
            continue;
        }
        if kind != USABLE {
            return false;
        }
        if base <= frame && end <= entry_end {
            usable = true;
        }
    }
    usable
}

/// Drain, verify, restore. Returns (frames drained, highest frame end).
fn exhaust(case: &Case, frames: &mut FrameAllocator) -> (usize, u64) {
    let before = frames.stats();
    let mut drained = 0usize;
    let mut highest = 0;
    // Allocation order is Normal, DMA32, DMA, ascending inside each zone:
    // strictly increasing per zone proves no frame is handed out twice.
    let mut last: [Option<u64>; 3] = [None; 3];
    let mut handed = alloc::vec::Vec::new();
    while let Some(frame) = frames.allocate() {
        let zone = Zone::of(frame.start()) as usize;
        check!(
            case.name,
            allowed(case, frame.start()),
            "frame {:#x} handed out but not allowed",
            frame.start()
        );
        check!(
            case.name,
            last[zone].is_none_or(|previous| previous < frame.start()),
            "frame {:#x} out of order / repeated",
            frame.start()
        );
        last[zone] = Some(frame.start());
        highest = highest.max(frame.end());
        drained += 1;
        if handed.len() < 4096 {
            handed.push(frame);
        }
    }
    check!(
        case.name,
        drained == before.free,
        "drained {drained} of {}",
        before.free
    );
    check!(
        case.name,
        frames.allocate().is_none(),
        "allocation after exhaustion"
    );
    check!(
        case.name,
        frames.stats().free == 0,
        "free count after exhaustion"
    );
    check!(
        case.name,
        frames.allocate_contiguous(1, FRAME_SIZE, u64::MAX) == Err(ContiguousError::NoSpace),
        "contiguous allocation after exhaustion"
    );
    frames.check_consistency().unwrap_or_else(|problem| {
        panic!("memory torture failed [{}]: drained: {problem}", case.name)
    });
    // Restore every pool frame by walking the regions that produced them.
    let mut restored = 0usize;
    for index in 0..frames.map().regions().len() {
        let region = frames.map().regions()[index];
        if region.kind != RegionKind::Usable {
            continue;
        }
        let first = region.start.next_multiple_of(FRAME_SIZE);
        let end = (region.end & !(FRAME_SIZE - 1)).min(frames.stats().managed_limit);
        let mut address = first;
        while address < end {
            let frame = PhysFrame::from_start(address).expect("aligned");
            check!(
                case.name,
                frames.free(frame).is_ok(),
                "restore {address:#x}"
            );
            restored += 1;
            address += FRAME_SIZE;
        }
    }
    check!(
        case.name,
        restored == drained,
        "restored {restored} of {drained}"
    );
    if let Some(&frame) = handed.first() {
        check!(
            case.name,
            frames.free(frame) == Err(super::frame::FreeError::DoubleFree),
            "double free accepted"
        );
    }
    let after = frames.stats();
    check!(
        case.name,
        after.free == before.free && after.zone_free == before.zone_free,
        "counts not restored"
    );
    frames.check_consistency().unwrap_or_else(|problem| {
        panic!("memory torture failed [{}]: restored: {problem}", case.name)
    });
    (drained, highest)
}

/// Expected allocatable frames by the oracle, scanning `[from, to)`.
fn oracle_count(case: &Case, from: u64, to: u64) -> usize {
    let mut count = 0;
    let mut frame = from;
    while frame < to {
        count += usize::from(allowed(case, frame));
        frame += FRAME_SIZE;
    }
    count
}

/// `scans` must cover every frame the oracle allows (they are also the
/// ranges audited frame by frame for reserved memory).
fn run_case(case: &Case, scans: &[(u64, u64)]) -> (usize, u64) {
    let storage = Storage::new(16 * 1024);
    let mut frames = build(case, &storage);
    // Reserved-memory audit: every non-allowed frame in the scan ranges is
    // neither allocatable nor free.
    let mut expected = 0;
    for &(from, to) in scans {
        let mut frame = from;
        while frame < to {
            if !allowed(case, frame) {
                let candidate = PhysFrame::from_start(frame).expect("aligned");
                check!(
                    case.name,
                    !frames.is_allocatable(candidate) && !frames.is_free_frame(candidate),
                    "reserved frame {frame:#x} is allocatable"
                );
            }
            frame += FRAME_SIZE;
        }
        expected += oracle_count(case, from, to);
    }
    check!(
        case.name,
        frames.stats().allocatable == expected,
        "allocatable {} != oracle {expected}",
        frames.stats().allocatable
    );
    let result = exhaust(case, &mut frames);
    report(format_args!(
        "{}: {} frames, oracle agrees, drained/unique/exhausted/restored, metadata consistent: PASS",
        case.name, result.0
    ));
    result
}

const LIMIT_36: u64 = 1 << 36;

static OVERLAP: [Entry; 4] = [
    (0x10_0000, 0x70_0000, USABLE),
    (0x30_0000, 0x10_0000, RESERVED), // inside usable
    (0x6f_f000, 0x20_0000, RESERVED), // straddles the usable end
    (0x7_0000, 0x10_0000, USABLE),    // overlaps the first usable
];
static MID_PAGE: [Entry; 3] = [
    (0x10_0800, 0x10_0000 - 0x400, USABLE), // 0x100800 .. 0x200400
    (0x40_0001, 0x3fff, USABLE),            // under one whole frame after rounding
    (0x50_0000, 0x800, USABLE),             // half a frame
];
static AROUND_4G: [Entry; 4] = [
    (0xf000_0000, 0x1000_0000, USABLE),   // up to exactly 4 GiB
    (0x1_0000_0000, 0x1000_0000, USABLE), // from exactly 4 GiB
    (0xfee0_0000, 0x1000, RESERVED),      // local APIC page inside
    (0x10_0000, 0xf0_0000, USABLE),       // DMA zone RAM
];
static TINY: [Entry; 5] = [
    (0x20_0000, 0x1000, USABLE),
    (0x20_2000, 0x1000, USABLE),
    (0x20_1000, 0x1000, BAD),
    (0x30_0000, 0xfff, USABLE),
    (0x30_1000, 0x1, USABLE),
];
static FIRMWARE_KINDS: [Entry; 6] = [
    (0x100_0000, 0x400_0000, USABLE),
    (0x110_0000, 0x10_0000, ACPI),
    (0x120_0000, 0x10_0000, NVS),
    (0x130_0000, 0x1000, BAD),
    (0x140_0000, 0x10_0000, UNKNOWN),
    (0x150_0000, 0x8_0000, RESERVED),
];
static SHUFFLED: [Entry; 8] = [
    (0x300_0000, 0x100_0000, USABLE),
    (0x100_0000, 0x100_0000, USABLE),
    (0x300_0000, 0x100_0000, USABLE), // duplicate
    (0x180_0000, 0x1000, RESERVED),
    (0x200_0000, 0x100_0000, USABLE),
    (0x180_0000, 0x1000, RESERVED), // duplicate
    (0x100_0000, 0x100_0000, USABLE),
    (0x3ff_f000, 0x2000, NVS), // straddles the end
];
static NEAR_LIMIT: [Entry; 5] = [
    (0x100_0000, 0x100_0000, USABLE),
    (LIMIT_36 - 0x20_0000, 0x40_0000, USABLE), // crosses MAXPHYADDR (36 bits)
    (LIMIT_36 + 0x1000_0000, 0x1000_0000, USABLE), // wholly beyond it
    (u64::MAX - 0xfff, 0x10_0000, USABLE),     // length overflows
    (0xffff_ffff_ffff_0000, 0x1_0000, RESERVED),
];

/// A 64 GiB usable region (plus low RAM): metadata scales with it (2 MiB of
/// bitmap), but the case is checked by counts and edges, not by draining.
fn huge_region() {
    static HUGE: [Entry; 3] = [
        (0x10_0000, 0x7ff0_0000, USABLE),
        (0x1_0000_0000, 64 * GIB, USABLE),
        (0x1_4000_1000, 0x1000, BAD), // one bad frame inside the second GiB
    ];
    let case = Case {
        name: "huge-region",
        entries: &HUGE,
        phys_limit: 1 << 39,
    };
    let storage = Storage::new((66 * GIB / FRAME_SIZE).div_ceil(64) + 64);
    let mut frames = build(&case, &storage);
    let low = (0x8000_0000 - 0x10_0000) / FRAME_SIZE;
    let high = 64 * GIB / FRAME_SIZE - 1;
    let stats = frames.stats();
    check!(
        case.name,
        stats.allocatable as u64 == low + high,
        "count {}",
        stats.allocatable
    );
    check!(
        case.name,
        stats.highest_managed == 0x1_0000_0000 + 64 * GIB,
        "highest {:#x}",
        stats.highest_managed
    );
    let bad = PhysFrame::from_start(0x1_4000_1000).expect("aligned");
    check!(
        case.name,
        !frames.is_allocatable(bad),
        "bad frame allocatable"
    );
    // A whole aligned GiB in Normal memory, then free it.
    let range = frames
        .allocate_contiguous(GIB / FRAME_SIZE, GIB, u64::MAX)
        .expect("1 GiB contiguous");
    check!(
        case.name,
        range.start == 0x1_0000_0000,
        "1 GiB at {:#x}",
        range.start
    );
    // The next aligned GiB (5..6 GiB) contains the bad frame: skipped.
    let second = frames
        .allocate_contiguous(GIB / FRAME_SIZE, GIB, u64::MAX)
        .expect("second 1 GiB contiguous");
    check!(
        case.name,
        second.start == 0x1_8000_0000,
        "second GiB at {:#x} (should skip the GiB with the bad frame)",
        second.start
    );
    for range in [range, second] {
        check!(case.name, frames.free_contiguous(range).is_ok(), "free GiB");
    }
    frames
        .check_consistency()
        .unwrap_or_else(|problem| panic!("memory torture failed [huge-region]: {problem}"));
    report(format_args!(
        "huge-region: 64 GiB + 2 GiB managed ({} frames) with {} KiB of bitmap, bad frame excluded, 1 GiB-aligned contiguous runs skip the GiB holding it: PASS",
        stats.allocatable,
        (stats.allocatable as u64).div_ceil(64) * 8 / 1024
    ));
}

fn arithmetic() {
    let mut list = RegionList::new();
    check!(
        "arithmetic",
        list.push_len(u64::MAX - 5, 10, RegionKind::Usable) == Err(MapError::Overflow),
        "overflow accepted"
    );
    check!(
        "arithmetic",
        list.push(10, 5, RegionKind::Usable) == Err(MapError::InvertedRange),
        "inverted accepted"
    );
    let (start, end, _) = firmware_region(u64::MAX - 0xfff, 0x10_0000, USABLE, LIMIT_36);
    check!(
        "arithmetic",
        start == end,
        "overflowing entry not clipped to empty"
    );
    let (start, end, _) = firmware_region(LIMIT_36 - 0x1000, 0x10_0000, USABLE, LIMIT_36);
    check!(
        "arithmetic",
        end == LIMIT_36 && start == LIMIT_36 - 0x1000,
        "entry not clipped at MAXPHYADDR"
    );
    let (_, _, kind) = firmware_region(0, 0x1000, 99, LIMIT_36);
    check!(
        "arithmetic",
        kind == RegionKind::Unknown,
        "unknown type not Unknown"
    );
    report(format_args!(
        "arithmetic: base+length overflow clipped, inverted and overflowing ranges rejected, MAXPHYADDR clip, unknown type: PASS"
    ));
}

/// Zones: DMA32 exhaustion leaves Normal intact; frees return to their zone.
fn zones() {
    let case = Case {
        name: "zones",
        entries: &AROUND_4G,
        phys_limit: LIMIT_36,
    };
    let storage = Storage::new(16 * 1024);
    let mut frames = build(&case, &storage);
    let before = frames.stats();
    let dma32 = Zone::Dma32 as usize;
    let normal = Zone::Normal as usize;
    check!(
        case.name,
        before.zone_total[normal] > 0 && before.zone_total[dma32] > 0,
        "zones empty"
    );
    let generic = frames.allocate().expect("generic");
    check!(
        case.name,
        generic.start() >= DMA32_LIMIT,
        "generic allocation not Normal"
    );
    check!(case.name, frames.free(generic).is_ok(), "free generic");
    let mut lowest = None;
    let mut highest = 0;
    let mut count = 0;
    while let Some(frame) = frames.allocate_from_zone(Zone::Dma32) {
        check!(
            case.name,
            frame.end() <= DMA32_LIMIT && frame.start() >= 16 * MIB,
            "DMA32 frame {:#x}",
            frame.start()
        );
        lowest.get_or_insert(frame.start());
        highest = highest.max(frame.end());
        count += 1;
    }
    let drained = frames.stats();
    check!(
        case.name,
        count == before.zone_free[dma32] && drained.zone_free[dma32] == 0,
        "DMA32 drain"
    );
    check!(
        case.name,
        drained.zone_free[normal] == before.zone_free[normal],
        "DMA32 exhaustion changed Normal"
    );
    let below = frames
        .allocate_below(DMA32_LIMIT)
        .expect("DMA zone fallback");
    check!(
        case.name,
        below.end() <= 16 * MIB,
        "allocate_below after DMA32 drain gave {:#x}",
        below.start()
    );
    check!(case.name, frames.free(below).is_ok(), "free DMA frame");
    let normal_frame = frames
        .allocate_from_zone(Zone::Normal)
        .expect("Normal still works");
    check!(
        case.name,
        normal_frame.start() >= DMA32_LIMIT,
        "Normal frame below 4 GiB"
    );
    check!(
        case.name,
        frames.free(normal_frame).is_ok(),
        "free Normal frame"
    );
    // Free every DMA32 frame; each must land back in DMA32.
    let mut address = lowest.expect("DMA32 frames");
    while address < highest {
        let frame = PhysFrame::from_start(address).expect("aligned");
        if frames.is_allocatable(frame) {
            check!(
                case.name,
                frames.free(frame).is_ok(),
                "free DMA32 {address:#x}"
            );
        }
        address += FRAME_SIZE;
    }
    let after = frames.stats();
    check!(
        case.name,
        after.zone_free == before.zone_free && after.free == before.free,
        "zone counts not restored"
    );
    frames
        .check_consistency()
        .unwrap_or_else(|problem| panic!("memory torture failed [zones]: {problem}"));
    report(format_args!(
        "zones: generic prefers Normal; DMA32 drained ({count} frames, all 16 MiB..4 GiB) without touching Normal; allocate_below(4 GiB) falls back to DMA; frees return to their zone: PASS"
    ));
}

/// Contiguous allocation edge cases on a synthetic map.
fn contiguous() {
    let case = Case {
        name: "contiguous",
        entries: &AROUND_4G,
        phys_limit: LIMIT_36,
    };
    let storage = Storage::new(16 * 1024);
    let mut frames = build(&case, &storage);
    let before = frames.stats();
    // Crossing 4 GiB: Normal alone has 256 MiB and RAM below the reserved
    // APIC page has 238 MiB, so 272 MiB at 16 MiB alignment fits only as
    // 0xff000000..0x110000000, across the 4 GiB zone boundary.
    let cross = frames
        .allocate_contiguous(272 * MIB / FRAME_SIZE, 16 * MIB, u64::MAX)
        .expect("run across 4 GiB");
    check!(
        case.name,
        cross.start == 0xff00_0000,
        "crossing run at {:#x}",
        cross.start
    );
    check!(
        case.name,
        cross.start < DMA32_LIMIT && cross.end() > DMA32_LIMIT,
        "run {:#x}..{:#x} does not cross 4 GiB",
        cross.start,
        cross.end()
    );
    check!(
        case.name,
        !(cross.start..cross.end()).contains(&0xfee0_0000),
        "run covers the reserved APIC page"
    );
    check!(
        case.name,
        frames.free_contiguous(cross).is_ok(),
        "free crossing run"
    );
    // DMA32-limited request stays below 4 GiB.
    let dma = frames
        .allocate_contiguous(16, 64 * 1024, DMA32_LIMIT)
        .expect("DMA32 contiguous");
    check!(
        case.name,
        dma.end() <= DMA32_LIMIT && dma.start.is_multiple_of(64 * 1024),
        "DMA32 run {:#x}",
        dma.start
    );
    // One frame, and free + reuse returns the same start.
    let one = frames
        .allocate_contiguous(1, FRAME_SIZE, u64::MAX)
        .expect("one frame");
    check!(case.name, frames.free_contiguous(one).is_ok(), "free one");
    let again = frames
        .allocate_contiguous(1, FRAME_SIZE, u64::MAX)
        .expect("one frame again");
    check!(
        case.name,
        again == one,
        "reuse gave {:#x} not {:#x}",
        again.start,
        one.start
    );
    check!(
        case.name,
        frames.free_contiguous(again).is_ok(),
        "free again"
    );
    let free_before_errors = frames.stats().free;
    for (count, alignment, limit, expected, what) in [
        (
            0,
            FRAME_SIZE,
            u64::MAX,
            ContiguousError::BadCount,
            "zero frames",
        ),
        (
            u64::MAX / 2,
            FRAME_SIZE,
            u64::MAX,
            ContiguousError::BadCount,
            "overflowing count",
        ),
        (
            4,
            3 * FRAME_SIZE,
            u64::MAX,
            ContiguousError::BadAlignment,
            "non-power-of-two alignment",
        ),
        (
            4,
            512,
            u64::MAX,
            ContiguousError::BadAlignment,
            "sub-page alignment",
        ),
        (
            1 << 20,
            FRAME_SIZE,
            u64::MAX,
            ContiguousError::NoSpace,
            "larger than all RAM",
        ),
        (
            2,
            64 * GIB,
            u64::MAX,
            ContiguousError::NoSpace,
            "alignment beyond RAM",
        ),
        (
            16,
            FRAME_SIZE,
            0x10_0000,
            ContiguousError::NoSpace,
            "below the first RAM",
        ),
    ] {
        let result = frames.allocate_contiguous(count, alignment, limit);
        check!(case.name, result == Err(expected), "{what}: {result:?}");
        check!(
            case.name,
            frames.stats().free == free_before_errors,
            "{what}: partial allocation"
        );
    }
    check!(
        case.name,
        frames.free_contiguous(dma).is_ok(),
        "free DMA32 run"
    );
    check!(
        case.name,
        frames.free_contiguous(dma) == Err(super::frame::FreeError::DoubleFree),
        "double free of a run accepted"
    );
    let after = frames.stats();
    check!(
        case.name,
        after.free == before.free,
        "contiguous counts not restored: {} vs {}",
        after.free,
        before.free
    );
    frames
        .check_consistency()
        .unwrap_or_else(|problem| panic!("memory torture failed [contiguous]: {problem}"));
    fragmented();
    report(format_args!(
        "contiguous: 272 MiB run 0xff000000..0x110000000 across 4 GiB (avoids reserved page), DMA32-limited aligned run, 1 frame + reuse, 7 invalid requests rejected without partial allocation, fragmented memory refuses 2 frames, double free rejected: PASS"
    ));
}

/// Fragmented memory: take every frame of a 1 MiB map, free every other
/// one; a 2-frame request must fail without allocating anything.
fn fragmented() {
    static SMALL: [Entry; 1] = [(0x100_0000, 0x10_0000, USABLE)];
    let case = Case {
        name: "contiguous-fragmented",
        entries: &SMALL,
        phys_limit: LIMIT_36,
    };
    let storage = Storage::new(64);
    let mut frames = build(&case, &storage);
    let total = frames.stats().free;
    let mut taken = alloc::vec::Vec::new();
    while let Some(frame) = frames.allocate() {
        taken.push(frame);
    }
    for frame in taken.iter().step_by(2) {
        check!(case.name, frames.free(*frame).is_ok(), "free even frame");
    }
    let free = frames.stats().free;
    check!(
        case.name,
        frames.allocate_contiguous(2, FRAME_SIZE, u64::MAX) == Err(ContiguousError::NoSpace),
        "2 frames in fragmented memory"
    );
    check!(
        case.name,
        frames.stats().free == free,
        "failed request allocated something"
    );
    let single = frames
        .allocate_contiguous(1, FRAME_SIZE, u64::MAX)
        .expect("1 frame in fragmented memory");
    check!(
        case.name,
        frames.free_contiguous(single).is_ok(),
        "free single"
    );
    for frame in taken.iter().skip(1).step_by(2) {
        check!(case.name, frames.free(*frame).is_ok(), "free odd frame");
    }
    check!(
        case.name,
        frames.stats().free == total,
        "fragmented counts not restored"
    );
    let all = frames
        .allocate_contiguous(total as u64, FRAME_SIZE, u64::MAX)
        .expect("whole map once defragmented");
    check!(
        case.name,
        frames.free_contiguous(all).is_ok(),
        "free whole map"
    );
    frames
        .check_consistency()
        .unwrap_or_else(|problem| panic!("memory torture failed [fragmented]: {problem}"));
}

/// Direct-map planning over a hole that sits inside an aligned 1 GiB and
/// 2 MiB block: no planned page may cover a non-RAM byte.
fn direct_map_hole() {
    static HOLEY: [Entry; 5] = [
        (0x10_0000, 0x7ff0_0000, USABLE),
        (0x8000_0000, 0x4000_0000, USABLE),       // 2 GiB .. 3 GiB
        (0x9000_0000 + 0x1000, 0x2000, RESERVED), // 2 pages inside, mid-2 MiB block
        (0x1_0000_0000, 0x8000_0000, USABLE),     // 4 GiB .. 6 GiB
        (0x1_4000_0000, 0x20_0000, NVS),          // ACPI NVS 2 MiB inside a GiB
    ];
    let case = Case {
        name: "direct-map-hole",
        entries: &HOLEY,
        phys_limit: LIMIT_36,
    };
    let storage = Storage::new(6 * GIB / FRAME_SIZE / 64 + 64);
    let frames = build(&case, &storage);
    let map = frames.map();
    let mut counts = [0u64; 3];
    let limit = super::kspace::plan_direct_map(
        map,
        LIMIT_36,
        true,
        (0x10_0000, 0x20_0000),
        |phys, size, _| {
            check!(
                case.name,
                map.is_ram_range(phys, phys + size),
                "page {phys:#x}+{size:#x} covers non-RAM"
            );
            counts[match size {
                GIB => 0,
                0x20_0000 => 1,
                _ => 2,
            }] += 1;
            Ok::<(), ()>(())
        },
    )
    .expect("plan");
    check!(case.name, limit == 0x1_8000_0000, "limit {limit:#x}");
    // 4..5 GiB is a whole GiB; 5..6 GiB holds the NVS block: only 2 MiB pages there.
    check!(case.name, counts[0] >= 1, "no 1 GiB page planned");
    report(format_args!(
        "direct-map-hole: reserved pages and ACPI NVS inside aligned blocks are never bridged ({} x 1 GiB, {} x 2 MiB, {} x 4 KiB planned): PASS",
        counts[0], counts[1], counts[2]
    ));
}

/// Run every torture case. Bounded: about a dozen lines.
pub fn run() {
    let cases: [(Case, &[(u64, u64)]); 7] = [
        (
            Case {
                name: "overlap",
                entries: &OVERLAP,
                phys_limit: LIMIT_36,
            },
            &[(0, 0x100_0000)],
        ),
        (
            Case {
                name: "mid-page",
                entries: &MID_PAGE,
                phys_limit: LIMIT_36,
            },
            &[(0, 0x100_0000)],
        ),
        (
            Case {
                name: "tiny",
                entries: &TINY,
                phys_limit: LIMIT_36,
            },
            &[(0, 0x40_0000)],
        ),
        (
            Case {
                name: "firmware-kinds",
                entries: &FIRMWARE_KINDS,
                phys_limit: LIMIT_36,
            },
            &[(0, 0x600_0000)],
        ),
        (
            Case {
                name: "shuffled-duplicates",
                entries: &SHUFFLED,
                phys_limit: LIMIT_36,
            },
            &[(0, 0x500_0000)],
        ),
        (
            Case {
                name: "around-4g",
                entries: &AROUND_4G,
                phys_limit: LIMIT_36,
            },
            &[(0, 0x200_0000), (0xefe0_0000, 0x1_1020_0000)],
        ),
        (
            Case {
                name: "near-maxphyaddr",
                entries: &NEAR_LIMIT,
                phys_limit: LIMIT_36,
            },
            &[
                (0, 0x300_0000),
                (LIMIT_36 - 0x40_0000, LIMIT_36 + 0x10_0000),
            ],
        ),
    ];
    let mut total = 0;
    for (case, scans) in &cases {
        let (drained, highest) = run_case(case, scans);
        total += drained;
        if case.name == "near-maxphyaddr" {
            check!(case.name, highest <= LIMIT_36, "frame above MAXPHYADDR");
            check!(
                case.name,
                highest == LIMIT_36,
                "highest {highest:#x} should end at the 36-bit limit"
            );
        }
        if case.name == "around-4g" {
            check!(case.name, highest == 0x1_1000_0000, "highest {highest:#x}");
        }
    }
    arithmetic();
    zones();
    contiguous();
    direct_map_hole();
    huge_region();
    report(format_args!(
        "PASS ({} synthetic maps, {total} frames drained)",
        cases.len() + 3
    ));
}
