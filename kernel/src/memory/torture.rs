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
    ContiguousError, ContiguousRequest, FrameAllocator, Metadata, PhysFrame, Zone, DMA32_LIMIT,
    FRAME_SIZE,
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

/// Shorthand: `count` frames, `alignment`, below `max_phys`.
fn req(count: u64, alignment: u64, max_phys: u64) -> ContiguousRequest {
    ContiguousRequest::new(count)
        .align(alignment)
        .below(max_phys)
}

/// Raw firmware entry: (base, length, Multiboot2 type).
type Entry = (u64, u64, u32);

/// Scratch bitmap storage: an owned contiguous run from the real
/// allocator, reached via the direct map, freed when dropped.
struct Storage {
    frames: super::ContiguousFrames,
}

impl Storage {
    fn new(words: u64) -> Self {
        let count = (words * 8).div_ceil(FRAME_SIZE);
        let frames = super::allocate_contiguous(ContiguousRequest::new(count))
            .expect("memory torture: no scratch bitmap storage");
        Self { frames }
    }

    fn pointer(&self) -> *mut u64 {
        self.frames.as_mut_ptr().cast()
    }

    fn words(&self) -> usize {
        (self.frames.bytes() / 8) as usize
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
        if let Some((start, end, kind)) = firmware_region(base, length, kind, case.phys_limit) {
            inputs
                .push_firmware(start, end, kind)
                .expect("torture input");
        }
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
        // Overflowing usable entries are rejected; other kinds extend to the end.
        let entry_end = match base.checked_add(length) {
            Some(end) => end,
            None if kind == USABLE => continue,
            None => u64::MAX,
        };
        if length == 0 {
            continue;
        }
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
        frames.allocate_contiguous(ContiguousRequest::new(1)) == Err(ContiguousError::NoSpace),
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
        .allocate_contiguous(ContiguousRequest::new(GIB / FRAME_SIZE).align(GIB))
        .expect("1 GiB contiguous");
    check!(
        case.name,
        range.start == 0x1_0000_0000,
        "1 GiB at {:#x}",
        range.start
    );
    // The next aligned GiB (5..6 GiB) contains the bad frame: skipped.
    let second = frames
        .allocate_contiguous(ContiguousRequest::new(GIB / FRAME_SIZE).align(GIB))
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
    check!(
        "arithmetic",
        firmware_region(u64::MAX - 0xfff, 0x10_0000, USABLE, LIMIT_36).is_none(),
        "overflowing usable entry accepted"
    );
    check!(
        "arithmetic",
        firmware_region(0x10_0000, u64::MAX, RESERVED, LIMIT_36)
            == Some((0x10_0000, LIMIT_36, RegionKind::Reserved)),
        "overflowing reserved entry not clipped to the limit"
    );
    check!(
        "arithmetic",
        firmware_region(LIMIT_36 - 0x1000, 0x10_0000, USABLE, LIMIT_36)
            == Some((LIMIT_36 - 0x1000, LIMIT_36, RegionKind::Usable)),
        "entry not clipped at MAXPHYADDR"
    );
    check!(
        "arithmetic",
        firmware_region(0, 0x1000, 99, LIMIT_36).map(|entry| entry.2) == Some(RegionKind::Unknown),
        "unknown type not Unknown"
    );
    // Semantic rounding: usable inward, others outward, zero length ignored.
    let mut list = RegionList::new();
    list.push_firmware(0x1800, 0x3800, RegionKind::Usable)
        .expect("push");
    list.push_firmware(0x5100, 0x5200, RegionKind::Reserved)
        .expect("push");
    list.push_firmware(0x7123, 0x7123, RegionKind::Reserved)
        .expect("push");
    list.push_firmware(0x9100, 0x9900, RegionKind::Usable)
        .expect("push");
    let got = list.as_slice();
    check!(
        "arithmetic",
        got.len() == 2
            && (got[0].start, got[0].end) == (0x2000, 0x3000)
            && (got[1].start, got[1].end) == (0x5000, 0x6000),
        "semantic rounding wrong"
    );
    report(format_args!(
        "arithmetic: overflowing usable rejected, overflowing reserved clipped to MAXPHYADDR, inverted/overflowing pushes rejected, usable rounds inward, reserved outward, zero-length and sub-page usable dropped, unknown type: PASS"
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
        .allocate_contiguous(ContiguousRequest::new(272 * MIB / FRAME_SIZE).align(16 * MIB))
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
        .allocate_contiguous(
            ContiguousRequest::new(16)
                .align(64 * 1024)
                .below(DMA32_LIMIT),
        )
        .expect("DMA32 contiguous");
    check!(
        case.name,
        dma.end() <= DMA32_LIMIT && dma.start.is_multiple_of(64 * 1024),
        "DMA32 run {:#x}",
        dma.start
    );
    // One frame, and free + reuse returns the same start.
    let one = frames
        .allocate_contiguous(req(1, FRAME_SIZE, u64::MAX))
        .expect("one frame");
    check!(case.name, frames.free_contiguous(one).is_ok(), "free one");
    let again = frames
        .allocate_contiguous(req(1, FRAME_SIZE, u64::MAX))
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
    // Boundary / no-cross and min_phys: 0xf0003000 + 64 KiB would cross
    // 0xf0010000, so the run moves there.
    let fenced = frames
        .allocate_contiguous(
            ContiguousRequest::new(16)
                .no_cross(64 * 1024)
                .above(0xf000_3000)
                .below(DMA32_LIMIT),
        )
        .expect("no-cross run");
    check!(
        case.name,
        fenced.start == 0xf001_0000 && fenced.start / 0x1_0000 == (fenced.end() - 1) / 0x1_0000,
        "no-cross run {:#x}..{:#x}",
        fenced.start,
        fenced.end()
    );
    check!(
        case.name,
        frames.free_contiguous(fenced).is_ok(),
        "free fenced"
    );
    for (request, expected, what) in [
        (
            ContiguousRequest::new(32).no_cross(64 * 1024),
            ContiguousError::BadBoundary,
            "run larger than its boundary",
        ),
        (
            ContiguousRequest::new(2).no_cross(48 * 1024),
            ContiguousError::BadBoundary,
            "non-power-of-two boundary",
        ),
        (
            ContiguousRequest::new(2)
                .above(DMA32_LIMIT)
                .below(DMA32_LIMIT),
            ContiguousError::BadRange,
            "empty window",
        ),
    ] {
        let free = frames.stats().free;
        let result = frames.allocate_contiguous(request);
        check!(case.name, result == Err(expected), "{what}: {result:?}");
        check!(
            case.name,
            frames.stats().free == free,
            "{what}: partial allocation"
        );
    }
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
        let result = frames.allocate_contiguous(req(count, alignment, limit));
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
        "contiguous: 272 MiB run 0xff000000..0x110000000 across 4 GiB (avoids reserved page), DMA32-limited aligned run, 64 KiB no-cross run above a min address, 1 frame + reuse, 10 invalid requests rejected without partial allocation, fragmented memory refuses 2 frames, double free rejected: PASS"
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
        frames.allocate_contiguous(req(2, FRAME_SIZE, u64::MAX)) == Err(ContiguousError::NoSpace),
        "2 frames in fragmented memory"
    );
    check!(
        case.name,
        frames.stats().free == free,
        "failed request allocated something"
    );
    let single = frames
        .allocate_contiguous(req(1, FRAME_SIZE, u64::MAX))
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
        .allocate_contiguous(req(total as u64, FRAME_SIZE, u64::MAX))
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
    let mut counts = [0u64; 2];
    // Pretend the kernel image is 0x100000..0x300000 with text/rodata up to
    // 0x200000: all its frames must be 4 KiB, text/rodata read-only.
    let limit = super::kspace::plan_direct_map(
        map,
        LIMIT_36,
        (0x10_0000, 0x30_0000),
        (0x10_0000, 0x20_0000),
        |phys, size, read_only| {
            check!(
                case.name,
                map.is_ram_range(phys, phys + size),
                "page {phys:#x}+{size:#x} covers non-RAM"
            );
            check!(
                case.name,
                size == 0x20_0000 || size == FRAME_SIZE,
                "page size {size:#x} planned"
            );
            let in_image = phys < 0x30_0000 && phys + size > 0x10_0000;
            check!(
                case.name,
                !in_image || size == FRAME_SIZE,
                "large page over kernel image at {phys:#x}"
            );
            check!(
                case.name,
                read_only == (0x10_0000..0x20_0000).contains(&phys),
                "text/rodata alias writable at {phys:#x}"
            );
            counts[usize::from(size == FRAME_SIZE)] += 1;
            Ok::<(), ()>(())
        },
    )
    .expect("plan");
    check!(case.name, limit == 0x1_8000_0000, "limit {limit:#x}");
    // A capacity below the RAM end clamps the plan exactly there.
    let clamped =
        super::kspace::plan_direct_map(map, 0x1_2000_0000, (0, 0), (0, 0), |phys, size, _| {
            check!(
                case.name,
                phys + size <= 0x1_2000_0000,
                "page above the capacity"
            );
            Ok::<(), ()>(())
        })
        .expect("plan");
    check!(
        case.name,
        clamped == 0x1_2000_0000,
        "clamped limit {clamped:#x}"
    );
    report(format_args!(
        "direct-map-hole: reserved pages and ACPI NVS inside aligned blocks never bridged, kernel-image frames 4 KiB, text/rodata read-only, no 1 GiB pages, capacity clamp exact ({} x 2 MiB, {} x 4 KiB planned): PASS",
        counts[0], counts[1]
    ));
}

/// RAM far above the managed limit is counted, never allocated, and costs
/// no metadata; sparse RAM inside the limit costs metadata only for itself.
fn sparse_high() {
    static SPARSE: [Entry; 3] = [
        (0x10_0000, 0x1ff0_0000, USABLE),        // 1 MiB .. 512 MiB
        (0x40_0000_0000, 0x2000_0000, USABLE),   // 256 GiB .. 256.5 GiB
        (0x4100_0000_0000, 0x2000_0000, USABLE), // 65 TiB: beyond the 512 GiB limit
    ];
    let case = Case {
        name: "sparse-high",
        entries: &SPARSE,
        phys_limit: 1 << 48,
    };
    let storage = Storage::new(16 * 1024);
    let mut inputs = RegionList::new();
    for &(base, length, kind) in case.entries {
        if let Some((start, end, kind)) = firmware_region(base, length, kind, case.phys_limit) {
            inputs.push_firmware(start, end, kind).expect("input");
        }
    }
    let mut frames = new_allocator();
    frames
        .init(
            &mut inputs,
            super::kspace::DIRECT_MAP_MAX,
            Metadata::External {
                pointer: storage.pointer(),
                words: storage.words(),
            },
        )
        .expect("sparse init");
    let stats = frames.stats();
    let words = frames.metadata_words_used();
    let managed_frames = (0x1ff0_0000 + 0x2000_0000) / FRAME_SIZE;
    check!(
        case.name,
        stats.allocatable as u64 == managed_frames,
        "allocatable {}",
        stats.allocatable
    );
    check!(
        case.name,
        stats.unmanaged_usable_bytes == 0x2000_0000,
        "unmanaged {:#x}",
        stats.unmanaged_usable_bytes
    );
    check!(
        case.name,
        stats.highest_managed == 0x40_2000_0000,
        "highest {:#x}",
        stats.highest_managed
    );
    // 1 bit per managed frame (+ rounding), not per frame up to 256.5 GiB.
    check!(
        case.name,
        words as u64 <= managed_frames / 64 + 8,
        "metadata {words} words"
    );
    let mut highest = 0;
    let mut drained = 0u64;
    while let Some(frame) = frames.allocate() {
        highest = highest.max(frame.end());
        drained += 1;
    }
    check!(
        case.name,
        highest <= super::kspace::DIRECT_MAP_MAX && drained == managed_frames,
        "drain {drained} highest {highest:#x}"
    );
    report(format_args!(
        "sparse-high: RAM at 256 GiB costs {words} bitmap words ({} KiB, not {} KiB flat), 512 MiB at 65 TiB reported unmanaged and never allocated (highest frame {highest:#x}): PASS",
        words * 8 / 1024,
        0x40_2000_0000u64 / FRAME_SIZE / 8 / 1024
    ));
}

static ISLANDS: [Entry; 6] = [
    (0x100_0000, 0x100_0000, USABLE),
    (0x120_0800, 0x100, RESERVED), // 256-byte reserved island mid-frame
    (0x130_0ff0, 0x20, BAD),       // straddles two frames
    (0x140_0000, 0x10_0000, ACPI), // ACPI reclaimable ...
    (0x148_0000, 0x10_0000, RESERVED), // ... overlapped by reserved
    (0x160_0000, 0, RESERVED),     // zero length: ignored
];

/// Reserved wins over ACPI reclaimable where they overlap.
fn acpi_overlap() {
    let case = Case {
        name: "acpi-overlap",
        entries: &ISLANDS,
        phys_limit: LIMIT_36,
    };
    let storage = Storage::new(1024);
    let frames = build(&case, &storage);
    let kind_at = |address: u64| {
        frames
            .map()
            .regions()
            .iter()
            .find(|region| region.start <= address && address < region.end)
            .map(|region| region.kind)
    };
    check!(
        case.name,
        kind_at(0x148_0000) == Some(RegionKind::Reserved),
        "overlap not reserved"
    );
    check!(
        case.name,
        kind_at(0x140_0000) == Some(RegionKind::AcpiReclaimable),
        "ACPI reclaimable lost"
    );
    check!(
        case.name,
        kind_at(0x150_0000) == Some(RegionKind::Reserved),
        "reserved tail"
    );
    check!(
        case.name,
        kind_at(0x160_0000) == Some(RegionKind::Usable),
        "zero-length entry reserved something"
    );
    check!(
        case.name,
        kind_at(0x120_0000) == Some(RegionKind::Reserved),
        "island not rounded outward"
    );
    report(format_args!(
        "acpi-overlap: reserved beats ACPI reclaimable, ACPI reclaimable stays unavailable, sub-page islands reserve their whole frames, zero-length entries ignored: PASS"
    ));
}

/// Run every torture case. Bounded: about a dozen lines.
pub fn run() {
    let cases: [(Case, &[(u64, u64)]); 8] = [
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
                name: "islands",
                entries: &ISLANDS,
                phys_limit: LIMIT_36,
            },
            &[(0, 0x200_0000)],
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
    acpi_overlap();
    sparse_high();
    zones();
    contiguous();
    direct_map_hole();
    huge_region();
    report(format_args!(
        "PASS ({} synthetic maps, {total} frames drained)",
        cases.len() + 5
    ));
}
