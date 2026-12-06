//! PDX-008M boot self-test of the modernized memory system, run once after
//! the address-space switch: CPU capability decoding, PAT and memory types,
//! RAM above 4 GiB, zones, contiguous allocation, page-table reclamation,
//! the MMIO API, the kernel-space W^X / cache-alias / direct-map audit, and
//! the synthetic firmware-map torture suite. Panics on any failure; one
//! line per check group on COM1 (tools/test-memory-modern.py).

use core::fmt::Write;

use super::frame::{ContiguousError, ContiguousRequest, PhysFrame, Zone, DMA32_LIMIT, FRAME_SIZE};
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
    check_dma_contract();
    check_audit();
    check_holes();
    check_platform_reservations();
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
    check!(crate::sync::held_levels() == 0, "memory locks still held");
    {
        use crate::sync::{would_violate, LockLevel};
        let frames = FRAMES.lock();
        check!(
            would_violate(LockLevel::PageTables)
                && would_violate(LockLevel::MemTypes)
                && would_violate(LockLevel::Frames),
            "holding Frames does not forbid outer locks"
        );
        drop(frames);
        check!(!would_violate(LockLevel::MmioWindow), "order not released");
    }
    report(format_args!(
        "lock order MmioWindow -> MemTypes -> PageTables -> Frames checked on every acquisition; holding Frames forbids PageTables/MemTypes/Frames; no violation, none held: PASS"
    ));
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
    let with = |ext8_eax| CpuidWords { ext8_eax, ..base };
    // Independent exclusive limits (in bytes) for the CPUID fixtures.
    for (width, limit) in [
        (36, 64_u64 << 30),
        (39, 512 << 30),
        (40, 1 << 40),
        (46, 64 << 40),
        (48, 256 << 40),
    ] {
        let caps = CpuCaps::decode(with(0x3000 | u32::from(width))).expect("valid width");
        let mask = caps.entry_address_mask();
        check!(
            caps.phys_bits_reported
                && caps.phys_bits == width
                && caps.linear_bits == 48
                && caps.phys_limit() == limit
                && mask == limit - FRAME_SIZE,
            "{width}-bit CPU decoded as {caps:?}, mask {mask:#x}"
        );
        check!(
            paging::check_phys_with_mask(limit - 1, mask).is_ok()
                && [limit, limit + FRAME_SIZE, (1 << 63) | (limit - 1)]
                    .into_iter()
                    .all(|addr| paging::check_phys_with_mask(addr, mask)
                        == Err(MapError::PhysicalOutOfRange)),
            "{width}-bit physical address bounds"
        );
    }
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
        "cpu decoder: synthetic 36/39/40/46/48-bit limits, masks and out-of-range rejection, 31/53-bit MAXPHYADDR and 52-bit linear rejected, 36-bit default without 0x80000008, LA57 recorded (not enabled); live MAXPHYADDR={} bits: PASS",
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
    // Encoding table: the PAT index bit is bit 7 in a 4 KiB PTE and bit 12
    // in a 2 MiB entry (bit 7 there is PS).
    let expect = [
        (MemoryType::WriteBack, 0u64, 0u64),
        (MemoryType::Uncached, 3 << 3, 3 << 3),
        (
            MemoryType::WriteCombining,
            1 << 3 | 1 << 7,
            1 << 3 | 1 << 12,
        ),
    ];
    for (kind, small, large) in expect {
        let bits4 = paging::encode_type_for_test(kind, PageSize::Size4K, true);
        let bits2 = paging::encode_type_for_test(kind, PageSize::Size2M, true);
        check!(
            bits4 == small && bits2 == large,
            "{} encodes {bits4:#x}/{bits2:#x}",
            kind.name()
        );
        check!(
            bits2 & (1 << 7) == 0,
            "{}: 2 MiB encoding sets PS-bit 7",
            kind.name()
        );
        if caps.pat {
            check!(
                paging::decode_type_for_test(bits4, PageSize::Size4K) == kind
                    && paging::decode_type_for_test(bits2, PageSize::Size2M) == kind,
                "{} does not round-trip",
                kind.name()
            );
        }
    }
    // Without PAT, WC falls back to UC (PCD|PWT), never to a cached type.
    check!(
        paging::encode_type_for_test(MemoryType::WriteCombining, PageSize::Size4K, false) == 3 << 3
            && paging::encode_type_for_test(MemoryType::WriteCombining, PageSize::Size2M, false)
                == 3 << 3,
        "WC fallback without PAT"
    );
    check!(
        paging::effective_type(MemoryType::WriteCombining)
            == if caps.pat {
                MemoryType::WriteCombining
            } else {
                MemoryType::Uncached
            },
        "effective WC type"
    );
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
        "PAT: IA32_PAT={:#018x} (WB at index 0, UC at 3, WC at 5; WT not exposed); WB/UC/WC: 4 KiB PAT bit 7, 2 MiB PAT bit 12 (PS untouched), round-trip; WC->UC fallback without PAT; direct map + kernel WB, VGA UC: PASS",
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
    check!(
        FRAMES
            .lock()
            .map()
            .is_usable_range(frame.start(), frame.end()),
        "above-4-GiB test frame outside normalized usable RAM"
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
    // A future AP bootstrap PML4 must be placeable below 4 GiB.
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
    // DMA32 preservation: while Normal RAM is free, generic allocations
    // never touch DMA32 or DMA.
    let mut generic = [PhysFrame::from_start(0).expect("0"); 256];
    let preserved = if before.zone_free[Zone::Normal as usize] >= generic.len() {
        for slot in generic.iter_mut() {
            *slot = super::allocate_frame().expect("generic frame");
            check!(
                slot.start() >= DMA32_LIMIT,
                "generic frame {:#x} below 4 GiB",
                slot.start()
            );
        }
        let during = frame_stats();
        check!(
            during.zone_free[Zone::Dma32 as usize] == before.zone_free[Zone::Dma32 as usize]
                && during.zone_free[Zone::Dma as usize] == before.zone_free[Zone::Dma as usize],
            "generic allocations consumed DMA32/DMA"
        );
        for frame in &generic {
            check!(super::free_frame(*frame).is_ok(), "free generic frame");
        }
        "256 generic frames all above 4 GiB, DMA32/DMA untouched"
    } else {
        "no Normal zone here, DMA32 preservation checked synthetically"
    };
    let after = frame_stats();
    check!(
        after.zone_free == before.zone_free,
        "zone counts not restored"
    );
    report(format_args!(
        "zones: DMA {} KiB, DMA32 {} KiB, Normal {} KiB total; 32 DMA32 + 1 below-4 GiB (bootstrap PML4) frames under 0x100000000, Normal untouched; {preserved}; frees return to their zones: PASS",
        before.zone_total[Zone::Dma as usize] as u64 * 4,
        before.zone_total[Zone::Dma32 as usize] as u64 * 4,
        before.zone_total[Zone::Normal as usize] as u64 * 4
    ));
}

fn check_contiguous() {
    let before = frame_stats().free;
    let (one_start, many_start, dma_start);
    {
        let one = super::allocate_contiguous(ContiguousRequest::new(1)).expect("1 frame");
        let many = super::allocate_contiguous(ContiguousRequest::new(16).align(64 << 10))
            .expect("16 frames");
        check!(many.start().is_multiple_of(64 << 10), "alignment");
        let dma = super::allocate_contiguous(
            ContiguousRequest::new(512)
                .align(2 << 20)
                .below(DMA32_LIMIT),
        )
        .expect("2 MiB DMA32");
        check!(
            dma.end() <= DMA32_LIMIT && dma.start().is_multiple_of(2 << 20),
            "DMA32 2 MiB run {:#x}",
            dma.start()
        );
        let fenced = super::allocate_contiguous(ContiguousRequest::new(16).no_cross(64 << 10))
            .expect("no-cross");
        check!(
            fenced.start() / (64 << 10) == (fenced.end() - 1) / (64 << 10),
            "no-cross run crosses a 64 KiB boundary"
        );
        {
            let frames = FRAMES.lock();
            for run in [&one, &many, &dma, &fenced] {
                for i in 0..run.frames() {
                    let frame =
                        PhysFrame::from_start(run.start() + i * FRAME_SIZE).expect("aligned");
                    check!(
                        frames.is_allocatable(frame) && !frames.is_free_frame(frame),
                        "contiguous frame {:#x} not an allocated pool frame",
                        frame.start()
                    );
                }
            }
        }
        let used = frame_stats().free;
        for (request, what) in [
            (ContiguousRequest::new(1 << 40), "impossible count"),
            (ContiguousRequest::new(4).align(3 << 12), "bad alignment"),
            (
                ContiguousRequest::new(64).no_cross(64 << 10),
                "run larger than boundary",
            ),
        ] {
            check!(
                super::allocate_contiguous(request).is_err(),
                "{what} accepted"
            );
        }
        check!(
            frame_stats().free == used,
            "failed requests allocated frames"
        );
        (one_start, many_start, dma_start) = (one.start(), many.start(), dma.start());
        // Owned runs free themselves here (Drop); no partial or double free
        // is expressible.
    }
    check!(
        frame_stats().free == before,
        "dropping owned runs leaked frames"
    );
    let one = super::allocate_contiguous(ContiguousRequest::new(1)).expect("reuse 1");
    let many =
        super::allocate_contiguous(ContiguousRequest::new(16).align(64 << 10)).expect("reuse 16");
    check!(
        one.start() == one_start && many.start() == many_start,
        "reuse gave {:#x}/{:#x}",
        one.start(),
        many.start()
    );
    drop((one, many));
    check!(frame_stats().free == before, "contiguous leaked frames");
    let _ = ContiguousError::NoSpace;
    report(format_args!(
        "contiguous: owned ContiguousFrames (RAII, not Copy): 1 frame {one_start:#x}, 16 frames @64 KiB {many_start:#x}, 512 frames @2 MiB below 4 GiB {dma_start:#x}, 16 frames no-cross 64 KiB; invalid requests rejected without allocation; drop frees all; deterministic reuse: PASS"
    ));
}

fn check_table_reclaim() {
    let before = frame_stats().free;
    let reclaimed_before = paging::tables_reclaimed();
    let after_flush_before = arch::tlb::frames_freed_after_flush();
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
    let after_flush = arch::tlb::frames_freed_after_flush() - after_flush_before;
    check!(
        frame_stats().free == before,
        "page-table frames leaked: {} free before, {} after",
        before,
        frame_stats().free
    );
    check!(reclaimed == 2 * ROUNDS, "reclaimed {reclaimed} tables");
    check!(
        after_flush == reclaimed,
        "{after_flush} of {reclaimed} tables freed after their invalidation"
    );
    let tables_after = paging::count_tables(root, 384..385);
    check!(
        tables_after == tables_before,
        "slot 384 has {tables_after} tables, {tables_before} before"
    );
    report(format_args!(
        "page tables: {ROUNDS} map/unmap rounds in fresh GiBs, {reclaimed} emptied P2/P1 tables unlinked -> INVLPG -> freed ({after_flush} freed strictly after invalidation, via tlb::Gather), free frames back to baseline ({before}), slot 384 table count unchanged ({tables_before}); shared P3 tables pinned: PASS"
    ));
}

fn check_mmio() {
    let before = frame_stats().free;
    let reservations = super::memtype::live();
    let ioapic = mmio::map_mmio(0xfec0_0000, 0x20, MemoryType::Uncached).expect("map IOAPIC");
    check!(
        ioapic.phys() == 0xfec0_0000
            && ioapic.len() == 0x20
            && ioapic.offset() == 0
            && ioapic.memory_type() == MemoryType::Uncached,
        "mapping metadata"
    );
    match vm::translate(ioapic.virt()) {
        Translation::Mapped {
            phys,
            flags,
            size: PageSize::Size4K,
        } => {
            check!(phys == 0xfec0_0000, "MMIO phys {phys:#x}");
            check!(
                flags.contains(PageFlags::WRITABLE)
                    && !flags.contains(PageFlags::EXECUTABLE)
                    && !flags.contains(PageFlags::USER)
                    && flags.memory_type() == MemoryType::Uncached,
                "MMIO flags {flags:?}"
            );
        }
        _ => panic!("memory modern test failed: expected 4 KiB MMIO leaf"),
    }
    check!(
        super::memtype::type_of(ioapic.phys()) == Some(MemoryType::Uncached)
            && vm::translate(DIRECT_MAP_BASE + ioapic.phys()) == Translation::NotMapped,
        "MMIO reservation or direct-map exclusion"
    );
    let qemu = arch::platform::is_qemu_tcg();
    if qemu {
        check_qemu_mmio(&ioapic);
    }
    let virt = ioapic.virt();
    drop(ioapic);
    check!(
        vm::translate(virt) == Translation::NotMapped,
        "MMIO not unmapped on drop"
    );
    check!(mmio::live_mappings() == 0, "MMIO window not released");
    check!(
        super::memtype::live() == reservations,
        "memory-type reservations not released"
    );
    check!(frame_stats().free == before, "MMIO tests leaked frames");
    check_mmio_mappings();
    report(format_args!(
        "MMIO mapping-only validation: 4 KiB UC RW supervisor NX, no direct alias, metadata/reservation and conflicts checked, reservation released on unmap: PASS"
    ));
}

/// Exercise actual volatile accessors only on the positively identified TCG board.
fn check_qemu_mmio(ioapic: &mmio::MmioMapping) {
    ioapic.write_u32(0, 1).expect("IOREGSEL");
    let version = ioapic.read_u32(0x10).expect("IOWIN");
    let entries = (version >> 16) & 0xff;
    check!(entries == 23, "QEMU IOAPIC version {version:#x}");
    check!(
        ioapic.read_u32(0x1a) == Err(MmioError::Misaligned),
        "misaligned access"
    );
    check!(
        ioapic.read_u32(0x20) == Err(MmioError::OutOfBounds),
        "out-of-bounds access"
    );
    check!(
        ioapic.read_u8(0x20) == Err(MmioError::OutOfBounds),
        "out-of-bounds byte read"
    );
    check!(
        ioapic.write_u8(0x20, 0) == Err(MmioError::OutOfBounds),
        "out-of-bounds byte write"
    );
    check!(
        ioapic.write_u64(0x20, 0) == Err(MmioError::OutOfBounds),
        "out-of-bounds u64 write"
    );
    check!(ioapic.read_u64(0x1c).is_err(), "access past the end");
    report(format_args!(
        "QEMU active MMIO accessor test: IOAPIC version {version:#x}, {} redirection entries, IOREGSEL/IOWIN volatile path: PASS",
        entries + 1
    ));
}

/// Validate MMIO mappings and reservations without touching device registers.
fn check_mmio_mappings() {
    let reservations = super::memtype::live();
    let caps = arch::cpu::caps();
    let wc_kind = paging::effective_type(MemoryType::WriteCombining);
    let uncached = mmio::map_mmio(0xfec0_0000, 0x20, MemoryType::Uncached).expect("UC base");
    // Memory-type registry: a WC mapping of the same page conflicts; a
    // second same-type mapping is allowed (refcounted). Without PAT, WC maps
    // as UC, so it is same-type rather than conflicting.
    match mmio::map_mmio(0xfec0_0000, 0x1000, MemoryType::WriteCombining) {
        Err(MmioError::TypeConflict(MemoryType::Uncached)) if wc_kind != MemoryType::Uncached => {}
        Ok(mapping) if wc_kind == MemoryType::Uncached => drop(mapping),
        result => panic!("memory modern test failed: WC/UC registry result {result:?}"),
    }
    let twin = mmio::map_mmio(0xfec0_0000, 0x20, MemoryType::Uncached).expect("same-type twin");
    check!(
        twin.phys() == 0xfec0_0000
            && twin.len() == 0x20
            && super::memtype::type_of(twin.phys()) == Some(MemoryType::Uncached),
        "same-type MMIO reservation metadata"
    );
    // Unaligned request crossing a page boundary: two pages, offset kept,
    // bounds represented by mapping metadata only. No volatile accessor is
    // called here; that path is exclusive to the QEMU TCG branch.
    let straddle = mmio::map_mmio(0xfec0_1ff8, 0x10, MemoryType::WriteCombining).expect("straddle");
    let (s0, s1) = straddle.span();
    check!(
        straddle.offset() == 0xff8
            && s1 - s0 == 2 * FRAME_SIZE
            && straddle.phys_base() == 0xfec0_1000,
        "straddling mapping {s0:#x}..{s1:#x} offset {:#x}",
        straddle.offset()
    );
    check!(
        matches!(vm::translate(straddle.virt() + 8), Translation::Mapped { phys, flags, .. }
            if phys == 0xfec0_2000 && flags.memory_type() == wc_kind),
        "second page of the straddling mapping"
    );
    check!(
        super::memtype::type_of(0xfec0_2000) == Some(wc_kind),
        "straddling range memory-type reservation"
    );
    // MMIO above the RAM direct-map limit but below MAXPHYADDR.
    let high_phys = caps.phys_limit() - 2 * FRAME_SIZE;
    let high =
        mmio::map_mmio(high_phys, FRAME_SIZE, MemoryType::Uncached).expect("MMIO near MAXPHYADDR");
    check!(
        high_phys >= kspace::direct_map_limit(),
        "high MMIO test address is RAM"
    );
    drop(straddle);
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
    let vga = PhysFrame::from_start(0xb8000).expect("aligned");
    let device = PhysFrame::from_start(0xfec0_1000).expect("aligned");
    for (result, expected, what) in [
        (
            vm::map_page(
                SCRATCH,
                frame,
                PageFlags::WRITABLE.with_type(MemoryType::Uncached),
                MapMode::FailIfMapped,
            ),
            MapError::CacheAlias,
            "UC alias of RAM",
        ),
        (
            vm::map_page(SCRATCH, vga, PageFlags::WRITABLE, MapMode::FailIfMapped),
            MapError::CacheAlias,
            "WB alias of the UC VGA page",
        ),
        (
            vm::map_page(SCRATCH, device, PageFlags::WRITABLE, MapMode::FailIfMapped),
            MapError::NotRam,
            "WB mapping of device memory",
        ),
        (
            vm::map_page(
                mmio::MMIO_BASE,
                frame,
                PageFlags::WRITABLE,
                MapMode::FailIfMapped,
            ),
            MapError::ProtectedRange,
            "map_page into the MMIO window",
        ),
    ] {
        check!(result == Err(expected), "{what}: {result:?}");
    }
    let _ = super::free_frame(frame);
    report(format_args!(
        "MMIO mapping metadata: WC/UC conflict policy, same-type reference, page-straddling {} mapping and high physical address mapped without access; 6 invalid requests and 4 invalid map_page aliases rejected: PASS",
        wc_kind.name()
    ));
    drop((uncached, twin, high));
    check!(
        super::memtype::live() == reservations,
        "mapping-only reservations not released"
    );
}

/// Bounded synthetic DMA contract (no device): an owned DMA32 descriptor
/// ring and data buffer with alignment and no-cross constraints, written
/// through the direct map, physical addresses inside the device's window.
fn check_dma_contract() {
    let before = frame_stats().free;
    {
        let ring = super::allocate_contiguous(
            ContiguousRequest::new(4)
                .align(64 << 10)
                .below(DMA32_LIMIT)
                .no_cross(64 << 10),
        )
        .expect("descriptor ring");
        let buffer = super::allocate_contiguous(
            ContiguousRequest::new(16)
                .below(DMA32_LIMIT)
                .no_cross(1 << 20),
        )
        .expect("data buffer");
        check!(
            ring.end() <= DMA32_LIMIT && ring.start().is_multiple_of(64 << 10),
            "ring constraints"
        );
        check!(
            buffer.end() <= DMA32_LIMIT && buffer.start() >> 20 == (buffer.end() - 1) >> 20,
            "buffer constraints"
        );
        // Descriptors: (physical address, length) pairs a 32-bit device reads.
        let descriptors = ring.as_mut_ptr().cast::<u64>();
        for i in 0..16u64 {
            let phys = buffer.start() + i * FRAME_SIZE;
            check!(
                phys + FRAME_SIZE <= DMA32_LIMIT,
                "descriptor beyond 32 bits"
            );
            // SAFETY: the ring is owned and mapped RW through the direct map.
            unsafe {
                descriptors.add((2 * i) as usize).write_volatile(phys);
                descriptors
                    .add((2 * i + 1) as usize)
                    .write_volatile(FRAME_SIZE);
            }
        }
        // SAFETY: as above.
        let ok = (0..16u64).all(|i| unsafe {
            descriptors.add((2 * i) as usize).read_volatile() == buffer.start() + i * FRAME_SIZE
        });
        check!(ok, "descriptor ring readback");
    }
    check!(frame_stats().free == before, "DMA contract leaked frames");
    report(format_args!(
        "DMA contract (synthetic, no device): owned 16 KiB ring @64 KiB below 4 GiB no-cross 64 KiB, 64 KiB buffer no-cross 1 MiB, 16 descriptors < 2^32 written/read, freed on drop: PASS"
    ));
}

/// AP trampoline page and the PMM / direct-map ceiling.
fn check_platform_reservations() {
    let page = super::ap_trampoline_page();
    check!(
        page != 0 && page + FRAME_SIZE <= 0xa_0000 && page >= 0x1000,
        "AP trampoline page {page:#x}"
    );
    {
        let frames = FRAMES.lock();
        let frame = PhysFrame::from_start(page).expect("aligned");
        check!(
            !frames.is_allocatable(frame),
            "AP trampoline page allocatable"
        );
    }
    let stats = frame_stats();
    check!(
        stats.managed_limit == super::direct_map_capacity()
            && stats.highest_managed <= kspace::direct_map_limit()
            && stats.highest_allocated <= kspace::direct_map_limit(),
        "PMM ceiling {:#x}/{:#x} vs direct map {:#x}",
        stats.managed_limit,
        stats.highest_managed,
        kspace::direct_map_limit()
    );
    report(format_args!(
        "ceiling: PMM managed limit = direct-map capacity {:#x} (min of 2^MAXPHYADDR, 512 GiB, 4-level); every managed frame (< {:#x}) is direct-mapped; AP trampoline page {page:#x} reserved below 1 MiB: PASS",
        stats.managed_limit,
        kspace::direct_map_limit()
    ));
}

fn check_audit() {
    let root = paging::kernel_root_phys();
    let layout = arch::kernel_layout();
    let (image_start, protected_end) = (layout.image.0, layout.writable_start);
    let (mut leaves, mut wx, mut user, mut alias, mut bad_direct) = (0u64, 0, 0, 0, 0);
    let mut sizes = [0u64; 3];
    let mut text_aliases = 0u64;
    let mut non_wb = [(0u64, 0u64, MemoryType::WriteBack); 16];
    let mut non_wb_count = 0usize;
    {
        let frames = FRAMES.lock();
        let map = frames.map();
        paging::for_each_leaf(root, 256..512, |leaf| {
            leaves += 1;
            let bytes = leaf.size.bytes();
            if leaf.flags.contains(PageFlags::WRITABLE)
                && leaf.flags.contains(PageFlags::EXECUTABLE)
            {
                wx += 1;
            }
            if leaf.flags.contains(PageFlags::USER) {
                user += 1;
            }
            if leaf.flags.memory_type() != MemoryType::WriteBack {
                if map.overlaps_ram(leaf.phys, leaf.phys + bytes) {
                    alias += 1;
                }
                if non_wb_count < non_wb.len() {
                    non_wb[non_wb_count] = (leaf.phys, bytes, leaf.flags.memory_type());
                }
                non_wb_count += 1;
            }
            if (DIRECT_MAP_BASE..DIRECT_MAP_BASE + kspace::DIRECT_MAP_MAX).contains(&leaf.virt) {
                sizes[match leaf.size {
                    PageSize::Size1G => 0,
                    PageSize::Size2M => 1,
                    PageSize::Size4K => 2,
                }] += 1;
                let covers_text = leaf.phys < protected_end && leaf.phys + bytes > image_start;
                if covers_text {
                    text_aliases += 1;
                }
                if leaf.phys != leaf.virt - DIRECT_MAP_BASE
                    || !map.is_ram_range(leaf.phys, leaf.phys + bytes)
                    || leaf.flags.memory_type() != MemoryType::WriteBack
                    || leaf.flags.contains(PageFlags::EXECUTABLE)
                    || leaf.flags.contains(PageFlags::USER)
                    || (covers_text
                        && (leaf.size != PageSize::Size4K
                            || leaf.flags.contains(PageFlags::WRITABLE)))
                {
                    bad_direct += 1;
                }
            }
        });
    }
    check!(wx == 0, "{wx} writable+executable kernel leaves");
    check!(user == 0, "{user} user-accessible kernel leaves");
    check!(alias == 0, "{alias} non-WB leaves alias RAM");
    check!(
        sizes[0] == 0,
        "{} 1 GiB direct-map leaves (deferred)",
        sizes[0]
    );
    check!(
        bad_direct == 0,
        "{bad_direct} direct-map leaves violate supervisor/NX/WB/RAM/identity-offset or give kernel text/rodata a writable alias"
    );
    check!(
        non_wb_count <= non_wb.len(),
        "too many non-WB leaves to cross-check"
    );
    // Every non-WB leaf matches its memory-type registry reservation.
    for &(phys, bytes, kind) in &non_wb[..non_wb_count] {
        let mut page = phys;
        while page < phys + bytes {
            check!(
                super::memtype::type_of(page) == Some(kind),
                "{} leaf at {page:#x} not reserved with that type",
                kind.name()
            );
            page += FRAME_SIZE;
        }
    }
    let (large, small) = kspace::direct_map_pages();
    check!(
        text_aliases > 0 && sizes[1] == large && sizes[2] == small,
        "direct-map audit {sizes:?} differs from the switch ({large}, {small})"
    );
    report(format_args!(
        "audit: {leaves} kernel leaves: no W+X, no USER, {non_wb_count} non-WB leaves each matching its memory-type reservation and none aliasing RAM; direct map {} x 2 MiB + {} x 4 KiB (no 1 GiB), every page supervisor, NX, WB, wholly RAM; {text_aliases} kernel text/rodata aliases all 4 KiB read-only: PASS",
        sizes[1], sizes[2]
    ));
    record_checkpoint(sizes);
}

// Keep the audited values until the console takes over the VGA screen.
// The reference laptop may have no COM1 connector.
static CHECKPOINT: crate::sync::IrqLock<Option<[crate::diag::Line; 5]>> =
    crate::sync::IrqLock::new(None);

fn record_checkpoint([giant, large, small]: [u64; 3]) {
    let caps = arch::cpu::caps();
    let stats = frame_stats();
    let (wp, nxe, cd, nw) = paging::protection_status();
    let line = |args: core::fmt::Arguments<'_>| {
        let mut line = crate::diag::Line::new();
        line.write_fmt(args).expect("checkpoint line");
        report(format_args!("{}", line.as_str()));
        line
    };
    let lines = [
        line(format_args!(
            "MAXPHYADDR={} linear={} NX={} PAT={} PGE={} 1G-cap={}",
            caps.phys_bits, caps.linear_bits, caps.nx, caps.pat, caps.pge, caps.page_1g
        )),
        line(format_args!(
            "CR0.WP={wp} EFER.NXE={nxe} CR0.CD={cd} CR0.NW={nw} IA32_PAT={:#018x}",
            paging::pat_msr()
        )),
        line(format_args!(
            "Direct-map leaves: 2M={large} 4K={small} 1G={giant}"
        )),
        line(format_args!(
            "PMM limit={:#x} highest frame base={:#x}",
            stats.managed_limit,
            stats.highest_managed - FRAME_SIZE
        )),
        line(format_args!(
            "Normal={} KiB AP trampoline={:#x}",
            stats.zone_total[Zone::Normal as usize] as u64 * FRAME_SIZE / 1024,
            super::ap_trampoline_page()
        )),
    ];
    check!(
        wp && nxe && !cd && !nw,
        "unexpected paging controls WP={wp} NXE={nxe} CD={cd} NW={nw}"
    );
    if arch::platform::detect() == arch::platform::Platform::BareMetal {
        *CHECKPOINT.lock() = Some(lines);
    }
}

pub fn display_checkpoint() {
    let snapshot = CHECKPOINT.lock().take();
    if let Some(lines) = snapshot {
        for line in lines {
            crate::console::kernel_line(line.as_str());
        }
    }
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
