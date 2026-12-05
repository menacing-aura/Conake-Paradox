//! PDX-008M boot self-test of the modernized memory system, run once after
//! the address-space switch: CPU capability decoding, PAT and memory types,
//! RAM above 4 GiB, zones, contiguous allocation, page-table reclamation,
//! the MMIO API, the kernel-space W^X / cache-alias / direct-map audit, and
//! the synthetic firmware-map torture suite. Panics on any failure; one
//! line per check group on COM1 (tools/test-memory-modern.py).

use core::fmt::Write;

use super::frame::{ContiguousError, PhysFrame, Zone, DMA32_LIMIT, FRAME_SIZE};
use super::kspace::{self, DIRECT_MAP_BASE, VGA_WINDOW};
use super::mmio::{self, MmioError};
use super::vm::{self, MapError, MapMode, MemoryType, PageFlags, PageSize, Translation};
use super::{frame_stats, phys_to_virt, FRAMES};
use crate::arch::x86_64::cpu::{CpuCaps, CpuCapsError, CpuidWords};
use crate::arch::x86_64::{self as arch, paging};
use crate::serial::Serial;

macro_rules! check {
    ($condition:expr, $($message:tt)+) => {
        if !$condition {
            panic!("memory modern test failed: {}", format_args!($($message)+));
        }
    };
}

fn report(args: core::fmt::Arguments<'_>) {
    let _ = writeln!(Serial, "[paradox] memory modern: {args}");
}

/// Scratch virtual range for this test (P4 slot 384, above the VGA window).
const SCRATCH: u64 = 0xffff_c000_8000_0000;

pub fn run() {
    check_cpu_decoder();
    check_pat();
    check_above_4g();
    check_zones();
    check_contiguous();
    check_table_reclaim();
    check_mmio();
    check_audit();
    check_holes();
    super::torture::run();
    let stats = frame_stats();
    report(format_args!(
        "highest frame allocated since boot ends at {:#x}; allocator metadata consistent",
        stats.highest_allocated
    ));
    FRAMES
        .lock()
        .check_consistency()
        .unwrap_or_else(|problem| panic!("memory modern test failed: allocator: {problem}"));
    crate::serial::write_str("[paradox] memory modern: PASS\n");
}

fn check_cpu_decoder() {
    let base = CpuidWords {
        max_extended: 0x8000_0008,
        leaf1_edx: 1 << 16 | 1 << 13 | 1 << 3,
        leaf7_ecx: 0,
        ext1_edx: 1 << 20 | 1 << 26,
        ext8_eax: 0x3027, // 39-bit physical, 48-bit linear
    };
    let caps = CpuCaps::decode(base).expect("valid words");
    check!(
        caps.phys_bits == 39 && caps.linear_bits == 48 && caps.nx && caps.page_1g && caps.pat,
        "decode {caps:?}"
    );
    check!(
        caps.entry_address_mask() == 0x0000_007f_ffff_f000,
        "39-bit mask {:#x}",
        caps.entry_address_mask()
    );
    let with = |ext8_eax| CpuidWords { ext8_eax, ..base };
    check!(
        CpuCaps::decode(with(0x301f)) == Err(CpuCapsError::PhysBits(31)),
        "31-bit MAXPHYADDR accepted"
    );
    check!(
        CpuCaps::decode(with(0x3035)) == Err(CpuCapsError::PhysBits(53)),
        "53-bit MAXPHYADDR accepted"
    );
    check!(
        CpuCaps::decode(with(0x3434)) == Err(CpuCapsError::LinearBits(52)),
        "52-bit linear accepted"
    );
    let old = CpuCaps::decode(CpuidWords {
        max_extended: 0x8000_0004,
        ..base
    })
    .expect("no leaf 8");
    check!(
        old.phys_bits == 36 && !old.phys_bits_reported,
        "default MAXPHYADDR {}",
        old.phys_bits
    );
    check!(
        CpuCaps::decode(CpuidWords {
            max_extended: 0x8000_0000,
            ..base
        }) == Err(CpuCapsError::NoExtendedLeaves),
        "missing extended leaves accepted"
    );
    let la57 = CpuCaps::decode(CpuidWords {
        leaf7_ecx: 1 << 16,
        ext8_eax: 0x3934,
        ..base
    })
    .expect("la57");
    check!(la57.la57 && la57.linear_bits == 57, "LA57 not recorded");
    let live = arch::cpu::caps();
    check!(
        live.phys_limit() >= super::frame_stats().highest_managed,
        "managed RAM beyond MAXPHYADDR"
    );
    report(format_args!(
        "cpu decoder: 39-bit mask, 31/53-bit MAXPHYADDR and 52-bit linear rejected, 36-bit default without 0x80000008, LA57 recorded (not enabled); live MAXPHYADDR={} bits: PASS",
        live.phys_bits
    ));
}

fn check_pat() {
    let caps = arch::cpu::caps();
    if caps.pat {
        check!(
            paging::pat_msr() == paging::PAT_VALUE,
            "IA32_PAT {:#x}",
            paging::pat_msr()
        );
    }
    // Encoding table, both leaf sizes.
    let expect = [
        (MemoryType::WriteBack, 0u64, 0u64),
        (MemoryType::WriteThrough, 1 << 3, 1 << 3),
        (MemoryType::Uncached, 3 << 3, 3 << 3),
        (
            MemoryType::WriteCombining,
            1 << 3 | 1 << 7,
            1 << 3 | 1 << 12,
        ),
    ];
    for (kind, small, large) in expect {
        if kind == MemoryType::WriteCombining && !caps.pat {
            check!(
                paging::encode_type_for_test(kind, PageSize::Size4K)
                    == Err(MapError::MemoryTypeUnsupported),
                "WC without PAT"
            );
            continue;
        }
        let bits4 = paging::encode_type_for_test(kind, PageSize::Size4K).expect("encode");
        let bits2 = paging::encode_type_for_test(kind, PageSize::Size2M).expect("encode");
        check!(
            bits4 == small && bits2 == large,
            "{} encodes {bits4:#x}/{bits2:#x}",
            kind.name()
        );
        check!(
            paging::decode_type_for_test(bits4, PageSize::Size4K) == kind
                && paging::decode_type_for_test(bits2, PageSize::Size2M) == kind,
            "{} does not round-trip",
            kind.name()
        );
    }
    // Live mappings: RAM WB, kernel image WB, VGA UC.
    let type_of = |virt: u64| match vm::translate(virt) {
        Translation::Mapped { flags, .. } => Some(flags.memory_type()),
        Translation::NotMapped => None,
    };
    let frame = super::allocate_frame().expect("frame");
    check!(
        type_of(DIRECT_MAP_BASE + frame.start()) == Some(MemoryType::WriteBack),
        "direct map not WB"
    );
    let _ = super::free_frame(frame);
    check!(
        type_of(run as *const () as u64) == Some(MemoryType::WriteBack),
        "kernel text not WB"
    );
    check!(
        type_of(VGA_WINDOW) == Some(MemoryType::Uncached),
        "VGA not UC"
    );
    report(format_args!(
        "PAT: IA32_PAT={:#018x} (0 WB,1 WT,2 UC-,3 UC,4 WB,5 WC,6 UC-,7 UC); WB/WT/UC/WC encode and decode for 4 KiB and 2 MiB leaves; direct map + kernel WB, VGA UC: PASS",
        paging::pat_msr()
    ));
}

fn check_above_4g() {
    let stats = frame_stats();
    let normal = stats.zone_total[Zone::Normal as usize];
    if normal == 0 {
        report(format_args!(
            "above 4 GiB: no RAM above 4 GiB in this configuration (managed up to {:#x}): SKIPPED",
            stats.highest_managed
        ));
        return;
    }
    let frame = super::allocate_frame().expect("frame");
    check!(
        frame.start() > 0xffff_ffff,
        "generic allocation {:#x} not above 4 GiB",
        frame.start()
    );
    let direct = phys_to_virt(frame.start(), FRAME_SIZE)
        .expect("in direct map")
        .cast::<u64>();
    // SAFETY: the frame is ours; the direct map covers it RW.
    unsafe {
        direct.write_bytes(0xff, 512);
        direct.write_bytes(0, 512);
        check!(
            (0..512).all(|i| direct.add(i).read_volatile() == 0),
            "zeroing via direct map"
        );
        direct.write_volatile(0x4142_4f56_4534_4749);
    }
    let virt = SCRATCH;
    vm::map_page(virt, frame, PageFlags::WRITABLE, MapMode::FailIfMapped).expect("map above 4G");
    let mapped = virt as *mut u64;
    // SAFETY: just mapped.
    unsafe {
        check!(
            mapped.read_volatile() == 0x4142_4f56_4534_4749,
            "data not visible through the second mapping"
        );
        mapped.add(1).write_volatile(0x5051_5253);
        check!(
            direct.add(1).read_volatile() == 0x5051_5253,
            "write through mapping not visible in the direct map"
        );
    }
    check!(
        matches!(vm::translate(virt), Translation::Mapped { phys, .. } if phys == frame.start()),
        "translate"
    );
    check!(vm::unmap_page(virt) == Ok(frame), "unmap");
    check!(
        vm::translate(virt) == Translation::NotMapped,
        "still mapped"
    );
    check!(super::free_frame(frame).is_ok(), "free");
    let again = super::allocate_frame().expect("reuse");
    check!(again == frame, "reuse gave {:#x}", again.start());
    check!(super::free_frame(again).is_ok(), "free again");
    report(format_args!(
        "above 4 GiB: frame {:#x} zeroed via direct map, mapped at {virt:#x}, read/write both ways, unmapped, freed, reused; {} MiB managed above 4 GiB: PASS",
        frame.start(),
        (normal as u64 * FRAME_SIZE) >> 20
    ));
}

fn check_zones() {
    let before = frame_stats();
    let mut frames = [PhysFrame::from_start(0).expect("0"); 32];
    for slot in frames.iter_mut() {
        *slot = super::allocate_from_zone(Zone::Dma32).expect("DMA32 frame");
        check!(
            slot.end() <= DMA32_LIMIT && slot.start() >= 16 << 20,
            "DMA32 frame {:#x}",
            slot.start()
        );
    }
    let below = super::allocate_below(DMA32_LIMIT).expect("below 4 GiB");
    check!(
        below.end() <= DMA32_LIMIT,
        "allocate_below {:#x}",
        below.start()
    );
    let mid = frame_stats();
    check!(
        mid.zone_free[Zone::Normal as usize] == before.zone_free[Zone::Normal as usize],
        "DMA32 allocations consumed Normal frames"
    );
    for frame in frames.iter().chain([&below]) {
        check!(super::free_frame(*frame).is_ok(), "free zone frame");
    }
    let after = frame_stats();
    check!(
        after.zone_free == before.zone_free,
        "zone counts not restored"
    );
    report(format_args!(
        "zones: DMA {} KiB, DMA32 {} KiB, Normal {} KiB total; 32 DMA32 + 1 below-4 GiB frames under 0x100000000, Normal untouched, frees return to their zones: PASS",
        before.zone_total[Zone::Dma as usize] as u64 * 4,
        before.zone_total[Zone::Dma32 as usize] as u64 * 4,
        before.zone_total[Zone::Normal as usize] as u64 * 4
    ));
}

fn check_contiguous() {
    let before = frame_stats().free;
    let one = super::allocate_contiguous(1, FRAME_SIZE, u64::MAX).expect("1 frame");
    let many = super::allocate_contiguous(16, 64 << 10, u64::MAX).expect("16 frames");
    check!(many.start.is_multiple_of(64 << 10), "alignment");
    let dma = super::allocate_contiguous(512, 2 << 20, DMA32_LIMIT).expect("2 MiB DMA32");
    check!(
        dma.end() <= DMA32_LIMIT && dma.start.is_multiple_of(2 << 20),
        "DMA32 2 MiB run {:#x}",
        dma.start
    );
    {
        let frames = FRAMES.lock();
        for range in [one, many, dma] {
            for i in 0..range.frames {
                let frame = PhysFrame::from_start(range.start + i * FRAME_SIZE).expect("aligned");
                check!(
                    frames.is_allocatable(frame) && !frames.is_free_frame(frame),
                    "contiguous frame {:#x} not an allocated pool frame",
                    frame.start()
                );
            }
        }
    }
    let used = frame_stats().free;
    check!(
        super::allocate_contiguous(1 << 40, FRAME_SIZE, u64::MAX) == Err(ContiguousError::BadCount)
            || super::allocate_contiguous(1 << 40, FRAME_SIZE, u64::MAX)
                == Err(ContiguousError::NoSpace),
        "impossible request"
    );
    check!(
        super::allocate_contiguous(4, 3 << 12, u64::MAX) == Err(ContiguousError::BadAlignment),
        "bad alignment"
    );
    check!(
        frame_stats().free == used,
        "failed requests allocated frames"
    );
    for range in [one, many, dma] {
        check!(super::free_contiguous(range).is_ok(), "free run");
    }
    // Same requests again: deterministic placement gives the same ranges.
    let one_again = super::allocate_contiguous(1, FRAME_SIZE, u64::MAX).expect("reuse 1");
    let reuse = super::allocate_contiguous(16, 64 << 10, u64::MAX).expect("reuse 16");
    check!(
        one_again == one && reuse == many,
        "reuse gave {:#x}/{:#x}",
        one_again.start,
        reuse.start
    );
    check!(
        super::free_contiguous(reuse).is_ok() && super::free_contiguous(one_again).is_ok(),
        "free reuse"
    );
    check!(frame_stats().free == before, "contiguous leaked frames");
    report(format_args!(
        "contiguous: 1 frame {:#x}, 16 frames @64 KiB {:#x}, 512 frames @2 MiB below 4 GiB {:#x}; impossible and misaligned requests rejected; free + reuse: PASS",
        one.start, many.start, dma.start
    ));
}

fn check_table_reclaim() {
    let before = frame_stats().free;
    let reclaimed_before = paging::tables_reclaimed();
    let root = paging::kernel_root_phys();
    let tables_before = paging::count_tables(root, 384..385);
    const ROUNDS: u64 = 64;
    for round in 0..ROUNDS {
        // A different GiB (P3 entry) each round: needs a fresh P2 and P1.
        let virt = 0xffff_c000_0000_0000 + ((2 + round % 30) << 30) + (round << 21);
        let frame = super::allocate_frame().expect("frame");
        vm::map_page(virt, frame, PageFlags::WRITABLE, MapMode::FailIfMapped).expect("map");
        check!(vm::unmap_page(virt) == Ok(frame), "unmap");
        check!(super::free_frame(frame).is_ok(), "free");
    }
    let reclaimed = paging::tables_reclaimed() - reclaimed_before;
    check!(
        frame_stats().free == before,
        "page-table frames leaked: {} free before, {} after",
        before,
        frame_stats().free
    );
    check!(reclaimed == 2 * ROUNDS, "reclaimed {reclaimed} tables");
    let tables_after = paging::count_tables(root, 384..385);
    check!(
        tables_after == tables_before,
        "slot 384 has {tables_after} tables, {tables_before} before"
    );
    report(format_args!(
        "page tables: {ROUNDS} map/unmap rounds in fresh GiBs, {reclaimed} emptied P2/P1 tables reclaimed, free frames back to baseline ({before}), slot 384 table count unchanged ({tables_before}); P3 tables shared with process roots kept: PASS"
    ));
}

fn check_mmio() {
    let before = frame_stats().free;
    // The local I/O APIC page: MMIO on every PC. Mapped, never accessed.
    let ioapic = mmio::map_mmio(0xfec0_0010, 0x20, MemoryType::Uncached).expect("map IOAPIC");
    check!(ioapic.virt() & 0xfff == 0x10, "offset kept");
    check!(
        ioapic.phys() == 0xfec0_0010
            && ioapic.len() == 0x20
            && ioapic.memory_type() == MemoryType::Uncached,
        "mapping metadata"
    );
    let (start, end) = ioapic.span();
    check!(
        (mmio::MMIO_BASE..mmio::MMIO_BASE + mmio::MMIO_SIZE).contains(&start)
            && end - start == FRAME_SIZE,
        "span"
    );
    match vm::translate(ioapic.virt()) {
        Translation::Mapped { phys, flags, .. } => {
            check!(phys == 0xfec0_0010, "MMIO phys {phys:#x}");
            check!(
                flags.contains(PageFlags::WRITABLE)
                    && !flags.contains(PageFlags::EXECUTABLE)
                    && !flags.contains(PageFlags::USER)
                    && flags.memory_type() == MemoryType::Uncached,
                "MMIO flags {flags:?}"
            );
        }
        Translation::NotMapped => panic!("memory modern test failed: MMIO not mapped"),
    }
    let caps = arch::cpu::caps();
    let wc_kind = if caps.pat {
        MemoryType::WriteCombining
    } else {
        MemoryType::WriteThrough
    };
    let wc = mmio::map_mmio(0xfec0_1000, 3 * FRAME_SIZE, wc_kind).expect("WC MMIO");
    check!(
        matches!(vm::translate(wc.virt() + 2 * FRAME_SIZE), Translation::Mapped { flags, .. } if flags.memory_type() == wc_kind),
        "WC/WT mapping type"
    );
    check!(wc.span().0 >= end, "second mapping overlaps the first");
    let virt = ioapic.virt();
    drop(ioapic);
    check!(
        vm::translate(virt) == Translation::NotMapped,
        "MMIO not unmapped on drop"
    );
    drop(wc);
    check!(mmio::live_mappings() == 0, "MMIO window not released");
    let kernel_phys = arch::kernel_phys(run as *const () as u64);
    let frame = super::allocate_frame().expect("frame");
    for (result, expected, what) in [
        (
            mmio::map_mmio(0xfec0_0000, 0, MemoryType::Uncached).err(),
            MmioError::Empty,
            "empty",
        ),
        (
            mmio::map_mmio(u64::MAX - 10, 100, MemoryType::Uncached).err(),
            MmioError::Overflow,
            "overflow",
        ),
        (
            mmio::map_mmio(caps.phys_limit(), 0x1000, MemoryType::Uncached).err(),
            MmioError::BeyondPhysLimit,
            "beyond MAXPHYADDR",
        ),
        (
            mmio::map_mmio(kernel_phys, 0x1000, MemoryType::Uncached).err(),
            MmioError::OverlapsRam,
            "kernel image",
        ),
        (
            mmio::map_mmio(frame.start(), 0x1000, MemoryType::WriteCombining).err(),
            MmioError::OverlapsRam,
            "RAM frame",
        ),
        (
            mmio::map_mmio(0xfec0_0000, 0x1000, MemoryType::WriteBack).err(),
            MmioError::WriteBackRefused,
            "WB MMIO",
        ),
    ] {
        check!(result == Some(expected), "MMIO {what}: {result:?}");
    }
    check!(
        vm::map_page(
            SCRATCH,
            frame,
            PageFlags::WRITABLE.with_type(MemoryType::Uncached),
            MapMode::FailIfMapped
        ) == Err(MapError::CacheAlias),
        "UC alias of a RAM frame accepted"
    );
    let _ = super::free_frame(frame);
    check!(frame_stats().free == before, "MMIO tests leaked frames");
    report(format_args!(
        "MMIO: IOAPIC page UC at {virt:#x} (supervisor, NX, offset kept), 3-page {} mapping, unmapped on drop; empty/overflow/beyond-MAXPHYADDR/kernel/RAM/WB requests and a UC alias of RAM rejected: PASS",
        wc_kind.name()
    ));
}

/// Walk the whole kernel half: W^X, no USER, non-WB leaves never on RAM,
/// direct-map leaves wholly RAM and counted by size.
fn check_audit() {
    let root = paging::kernel_root_phys();
    let frames = FRAMES.lock();
    let map = frames.map();
    let (mut leaves, mut wx, mut user, mut alias, mut non_ram_direct) = (0u64, 0, 0, 0, 0);
    let mut sizes = [0u64; 3];
    let mut non_wb = 0u64;
    paging::for_each_leaf(root, 256..512, |leaf| {
        leaves += 1;
        let bytes = leaf.size.bytes();
        if leaf.flags.contains(PageFlags::WRITABLE) && leaf.flags.contains(PageFlags::EXECUTABLE) {
            wx += 1;
        }
        if leaf.flags.contains(PageFlags::USER) {
            user += 1;
        }
        if leaf.flags.memory_type() != MemoryType::WriteBack {
            non_wb += 1;
            if map.overlaps_ram(leaf.phys, leaf.phys + bytes) {
                alias += 1;
            }
        }
        if (DIRECT_MAP_BASE..DIRECT_MAP_BASE + kspace::DIRECT_MAP_MAX).contains(&leaf.virt) {
            sizes[match leaf.size {
                PageSize::Size1G => 0,
                PageSize::Size2M => 1,
                PageSize::Size4K => 2,
            }] += 1;
            if leaf.phys != leaf.virt - DIRECT_MAP_BASE
                || !map.is_ram_range(leaf.phys, leaf.phys + bytes)
                || leaf.flags.memory_type() != MemoryType::WriteBack
            {
                non_ram_direct += 1;
            }
        }
    });
    drop(frames);
    check!(wx == 0, "{wx} writable+executable kernel leaves");
    check!(user == 0, "{user} user-accessible kernel leaves");
    check!(alias == 0, "{alias} non-WB leaves alias RAM");
    check!(
        non_ram_direct == 0,
        "{non_ram_direct} direct-map leaves cover non-RAM or are not WB identity-offset"
    );
    let (giant, large, small) = kspace::direct_map_pages();
    check!(
        sizes == [giant, large, small],
        "direct-map audit {sizes:?} differs from the switch ({giant}, {large}, {small})"
    );
    report(format_args!(
        "audit: {leaves} kernel leaves: no W+X, no USER, {non_wb} non-WB leaves none aliasing RAM; direct map {} x 1 GiB + {} x 2 MiB + {} x 4 KiB, every page wholly RAM, WB: PASS",
        sizes[0], sizes[1], sizes[2]
    ));
}

/// Every gap or non-RAM region below the direct-map limit must be absent
/// from the direct map (start, middle and last byte).
fn check_holes() {
    let limit = kspace::direct_map_limit();
    let mut probes = 0;
    let mut holes = 0;
    let mut regions = [(0u64, 0u64); super::map::MAX_MAP_REGIONS + 1];
    let mut count = 0;
    {
        let frames = FRAMES.lock();
        let mut cursor = 0;
        for region in frames.map().regions() {
            if region.start > cursor {
                regions[count] = (cursor, region.start); // a gap
                count += 1;
            }
            if !region.kind.is_ram() {
                regions[count] = (region.start, region.end);
                count += 1;
            }
            cursor = cursor.max(region.end);
        }
    }
    for &(start, end) in &regions[..count] {
        // Frames wholly inside the non-RAM range (edges may share a frame
        // with RAM, which the direct map legitimately covers).
        let first = start.next_multiple_of(FRAME_SIZE);
        let last = end & !(FRAME_SIZE - 1);
        if first >= last || first >= limit {
            continue;
        }
        holes += 1;
        for probe in [
            first,
            (first + (last - first) / 2) & !(FRAME_SIZE - 1),
            last - FRAME_SIZE,
        ] {
            check!(
                vm::translate(DIRECT_MAP_BASE + probe) == Translation::NotMapped,
                "non-RAM {probe:#x} ({start:#x}..{end:#x}) is direct-mapped"
            );
            probes += 1;
        }
    }
    report(format_args!(
        "holes: {holes} gaps/reserved ranges below the direct-map limit {limit:#x}, {probes} probes, none mapped: PASS"
    ));
}
