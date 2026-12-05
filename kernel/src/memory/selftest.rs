//! Deterministic PDX-004 memory checks, run once at boot. Every check panics
//! with a specific message on failure (the panic handler reports on COM1).
//! Output is bounded: one line per check group, never one line per frame.

use core::fmt::Write;

use super::frame::{FreeError, PhysFrame, Zone, FRAME_SIZE};
use super::map::RegionKind;
use super::vm::{self, MapError, MapMode, PageFlags, PageSize, Translation, UnmapError};
use super::{allocate_frame, frame_stats, free_frame, phys_to_virt, FRAMES};
use crate::arch::x86_64 as arch;
use crate::serial::Serial;

/// Virtual scratch page used by the mapping tests (higher half, P4 slot 384,
/// far from the bootstrap identity map). Also used by the unmapped-access
/// fault test.
pub const SCRATCH_VIRT: u64 = 0xffff_c000_0000_0000;
const ALLOCATION_COUNT: usize = 64;

macro_rules! check {
    ($condition:expr, $($message:tt)+) => {
        if !$condition {
            panic!("memory test failed: {}", format_args!($($message)+));
        }
    };
}

fn report(args: core::fmt::Arguments<'_>) {
    let _ = writeln!(Serial, "[paradox] memory test: {args}");
}

/// Independent oracle of ranges that must never be allocated, derived from
/// the linker/boot symbols and fixed PC facts rather than from the map.
fn protected_ranges() -> [(u64, u64, &'static str); 6] {
    let layout = arch::kernel_layout();
    let (info_start, info_end) = super::boot_info_range();
    [
        (0, FRAME_SIZE, "frame 0"),
        (0xa_0000, 0x10_0000, "VGA/legacy ROM"),
        (layout.image.0, layout.image.1, "kernel image"),
        (
            layout.boot_page_tables.0,
            layout.boot_page_tables.1,
            "boot page tables",
        ),
        (layout.boot_stack.0, layout.boot_stack.1, "boot stack"),
        (info_start, info_end, "multiboot2 info"),
    ]
}

fn assert_not_protected(frame: PhysFrame) {
    for (start, end, name) in protected_ranges() {
        check!(
            frame.end() <= start || end <= frame.start(),
            "frame {:#x} overlaps {name} {start:#x}-{end:#x}",
            frame.start()
        );
    }
}

pub(super) fn run() {
    check_map();
    check_reserved_audit();
    let lowest = check_allocate_free_reuse();
    check_invalid_frees(lowest);
    let drained = check_drain_and_restore();
    let page_tables = check_virtual_memory();
    report(format_args!(
        "test consumed {} frames at peak, {} retained as page tables (P3 kept, emptied P2/P1 reclaimed)",
        drained, page_tables
    ));
    crate::serial::write_str("[paradox] memory test: PASS\n");
}

fn check_map() {
    let frames = FRAMES.lock();
    let regions = frames.map().regions();
    check!(!regions.is_empty(), "empty memory map");
    for pair in regions.windows(2) {
        check!(
            pair[0].end <= pair[1].start,
            "map not sorted/disjoint at {:#x}",
            pair[1].start
        );
    }
    for region in regions {
        check!(
            region.start < region.end,
            "empty region at {:#x}",
            region.start
        );
        if region.kind == RegionKind::Usable {
            for (start, end, name) in protected_ranges() {
                check!(
                    !region.overlaps(start, end),
                    "usable region {region} overlaps {name}"
                );
            }
        }
    }
    let usable = regions
        .iter()
        .filter(|region| region.kind == RegionKind::Usable)
        .count();
    report(format_args!(
        "map normalized: {} regions ({} usable), sorted and disjoint",
        regions.len(),
        usable
    ));
}

fn check_reserved_audit() {
    let frames = FRAMES.lock();
    // PDX-008M: frames above the highest managed frame are not in any
    // segment, so they cannot be allocatable; audit up to there.
    let ceiling = frames.stats().highest_managed;
    let mut audited = 0u64;
    let mut check_range = |start: u64, end: u64, what: &str| {
        let first = start / FRAME_SIZE;
        let last = end.min(ceiling).div_ceil(FRAME_SIZE);
        for index in first..last {
            let frame = PhysFrame::from_start(index * FRAME_SIZE).expect("aligned");
            check!(
                !frames.is_allocatable(frame) && !frames.is_free_frame(frame),
                "{what} frame {:#x} is allocatable",
                frame.start()
            );
            audited += 1;
        }
    };
    for (start, end, name) in protected_ranges() {
        check_range(start, end, name);
    }
    for region in frames.map().regions() {
        if region.kind != RegionKind::Usable {
            check_range(region.start, region.end, region.kind.name());
        }
    }
    report(format_args!(
        "reserved audit: {audited} protected/non-usable frames checked, 0 allocatable"
    ));
}

fn check_allocate_free_reuse() -> PhysFrame {
    let before = frame_stats().free;
    let mut frames = [PhysFrame::from_start(0).expect("aligned"); ALLOCATION_COUNT];
    for slot in frames.iter_mut() {
        *slot = match allocate_frame() {
            Some(frame) => frame,
            None => panic!("memory test failed: allocation failed early"),
        };
        check!(
            slot.start() % FRAME_SIZE == 0,
            "unaligned frame {:#x}",
            slot.start()
        );
        assert_not_protected(*slot);
        check!(
            FRAMES
                .lock()
                .map()
                .is_usable_range(slot.start(), slot.end()),
            "frame {:#x} not in a usable region",
            slot.start()
        );
    }
    for (i, a) in frames.iter().enumerate() {
        for b in &frames[i + 1..] {
            check!(a != b, "duplicate frame {:#x}", a.start());
        }
    }
    check!(
        frame_stats().free == before - ALLOCATION_COUNT,
        "free count did not drop by {ALLOCATION_COUNT}"
    );
    let lowest = frames.iter().copied().min().unwrap_or(frames[0]);
    report(format_args!(
        "allocated {ALLOCATION_COUNT} distinct usable frames {:#x}..{:#x}",
        lowest.start(),
        frames.iter().copied().max().unwrap_or(frames[0]).start()
    ));

    for frame in frames {
        check!(
            free_frame(frame).is_ok(),
            "free of {:#x} failed",
            frame.start()
        );
    }
    check!(
        frame_stats().free == before,
        "free count not restored after free"
    );
    let reused = allocate_frame().expect("memory test failed: reuse allocation failed");
    check!(
        reused == lowest,
        "expected reuse of {:#x}, got {:#x}",
        lowest.start(),
        reused.start()
    );
    check!(free_frame(reused).is_ok(), "free of reused frame failed");
    report(format_args!(
        "free + reuse: PASS (lowest freed frame {:#x} handed out again)",
        reused.start()
    ));
    lowest
}

fn check_invalid_frees(free_frame_in_pool: PhysFrame) {
    let layout = arch::kernel_layout();
    let cases = [
        (layout.image.0, "kernel image"),
        (layout.boot_page_tables.0, "boot page table"),
        (layout.boot_stack.0, "boot stack"),
        (0xb_8000, "VGA"),
        (0, "frame 0"),
    ];
    for (address, name) in cases {
        let frame = PhysFrame::from_start(address & !(FRAME_SIZE - 1)).expect("aligned");
        check!(
            free_frame(frame) == Err(FreeError::NotAllocatable),
            "free of {name} frame was not rejected"
        );
    }
    check!(
        free_frame(free_frame_in_pool) == Err(FreeError::DoubleFree),
        "double free was not rejected"
    );
    check!(
        PhysFrame::from_start(0x1234).is_none(),
        "unaligned frame accepted"
    );
    report(format_args!(
        "invalid frees rejected: kernel, boot page table, boot stack, VGA, frame 0, double free"
    ));
}

/// Allocate every frame, checking each against the oracle, confirm that the
/// exhausted allocator fails safely, then return every frame.
fn check_drain_and_restore() -> usize {
    let stats = frame_stats();
    check!(
        stats.free == stats.allocatable,
        "frames outstanding before drain"
    );
    let mut frames = FRAMES.lock();
    let mut drained = 0usize;
    // PDX-008M: generic order is Normal, DMA32, DMA, ascending inside each
    // zone, so strictly increasing addresses per zone prove uniqueness.
    let mut last = [None::<u64>; 3];
    let mut highest = 0;
    while let Some(frame) = frames.allocate() {
        assert_not_protected(frame);
        let zone = Zone::of(frame.start()) as usize;
        check!(
            last[zone].is_none_or(|previous| previous < frame.start()),
            "frame {:#x} handed out twice or out of order",
            frame.start()
        );
        last[zone] = Some(frame.start());
        highest = highest.max(frame.end());
        drained += 1;
    }
    check!(
        drained == stats.allocatable,
        "drained {drained} of {} frames",
        stats.allocatable
    );
    check!(
        frames.allocate().is_none(),
        "allocation succeeded after exhaustion"
    );
    check!(
        frames.allocate_below(u64::MAX).is_none(),
        "bounded allocation succeeded after exhaustion"
    );

    let mut restored = 0usize;
    for index in 0..frames.map().regions().len() {
        let region = frames.map().regions()[index];
        if region.kind != RegionKind::Usable {
            continue;
        }
        let first = region.start.div_ceil(FRAME_SIZE);
        let last = region.end.min(frames.stats().managed_limit) / FRAME_SIZE;
        for frame_index in first..last {
            let frame = PhysFrame::from_start(frame_index * FRAME_SIZE).expect("aligned");
            check!(
                frames.free(frame).is_ok(),
                "restore of {:#x} failed",
                frame.start()
            );
            restored += 1;
        }
    }
    check!(
        restored == drained,
        "restored {restored} of {drained} frames"
    );
    check!(
        frames.stats().free == stats.allocatable,
        "free count not restored"
    );
    frames
        .check_consistency()
        .unwrap_or_else(|problem| panic!("memory test failed: allocator metadata: {problem}"));
    drop(frames);
    report(format_args!(
        "drain: {drained} frames allocated, none protected, exhaustion returns None, all restored"
    ));
    report(format_args!(
        "drain: all frames unique (ascending per zone), highest frame end {highest:#x}, zone counts and metadata consistent"
    ));
    drained
}

/// A higher-half kernel address on the bootstrap's 2 MiB KERNEL_VMA alias.
fn kernel_mapped(address: u64, name: &str) {
    match vm::translate(address) {
        Translation::Mapped { phys, size, .. } => {
            check!(
                phys == arch::kernel_phys(address),
                "{name} {address:#x} maps to {phys:#x}"
            );
            check!(
                size == PageSize::Size2M,
                "{name} not on a bootstrap 2 MiB page"
            );
        }
        Translation::NotMapped => panic!("memory test failed: {name} {address:#x} unmapped"),
    }
}

fn identity_mapped(address: u64, name: &str) {
    match vm::translate(address) {
        Translation::Mapped { phys, size, .. } => {
            check!(phys == address, "{name} {address:#x} maps to {phys:#x}");
            check!(
                size == PageSize::Size2M,
                "{name} not on a bootstrap 2 MiB page"
            );
        }
        Translation::NotMapped => panic!("memory test failed: {name} {address:#x} unmapped"),
    }
}

fn fill(frame: PhysFrame, seed: u64) {
    let pointer = phys_to_virt(frame.start(), FRAME_SIZE)
        .expect("aligned")
        .cast::<u64>();
    for i in 0..512 {
        // SAFETY: the frame is owned by this test and inside the window.
        unsafe { pointer.add(i).write_volatile(seed ^ i as u64) };
    }
}

fn read_phys(frame: PhysFrame, index: usize) -> u64 {
    let pointer = phys_to_virt(frame.start(), FRAME_SIZE)
        .expect("aligned")
        .cast::<u64>();
    // SAFETY: as in `fill`.
    unsafe { pointer.add(index).read_volatile() }
}

fn read_virt(virt: u64, index: usize) -> u64 {
    // SAFETY: only called while `virt` is mapped by this test.
    unsafe { (virt as *const u64).add(index).read_volatile() }
}

/// Returns the number of frames retained as new intermediate page tables.
fn check_virtual_memory() -> usize {
    let layout = arch::kernel_layout();
    let stack_probe = 0u64;
    kernel_mapped(layout.entry, "kernel _start");
    identity_mapped(0xb_8000, "VGA buffer");
    kernel_mapped(
        &raw const stack_probe as u64 & !(FRAME_SIZE - 1),
        "current stack",
    );
    identity_mapped(layout.boot_page_tables.0, "boot page tables");
    report(format_args!(
        "translate: kernel and stack at KERNEL_VMA, VGA and boot page tables identity-mapped (2 MiB)"
    ));

    let some_frame = PhysFrame::from_start(0x20_0000).expect("aligned");
    let rw = PageFlags::WRITABLE;
    check!(
        vm::map_page(0xb_8000, some_frame, rw, MapMode::Replace) == Err(MapError::ProtectedRange),
        "mapping over the bootstrap identity range was allowed"
    );
    check!(
        vm::unmap_page(layout.entry & !(FRAME_SIZE - 1)) == Err(UnmapError::ProtectedRange),
        "unmapping kernel code was allowed"
    );
    check!(
        vm::map_page(SCRATCH_VIRT + 8, some_frame, rw, MapMode::FailIfMapped)
            == Err(MapError::Misaligned),
        "misaligned map accepted"
    );
    check!(
        vm::map_page(0x0000_8000_0000_0000, some_frame, rw, MapMode::FailIfMapped)
            == Err(MapError::NonCanonical),
        "non-canonical map accepted"
    );
    check!(
        vm::map_page(
            SCRATCH_VIRT,
            some_frame,
            PageFlags::WRITABLE | PageFlags::EXECUTABLE,
            MapMode::FailIfMapped
        ) == Err(MapError::WritableExecutable),
        "writable+executable mapping accepted"
    );
    report(format_args!(
        "guards: identity-range map/unmap, misaligned, non-canonical, W+X all rejected"
    ));

    let free_before = frame_stats().free;
    let a = allocate_frame().unwrap_or_else(|| panic!("memory test failed: no frame A"));
    let b = allocate_frame().unwrap_or_else(|| panic!("memory test failed: no frame B"));
    fill(a, 0xa5a5_0000_0000_0000);
    fill(b, 0x5a5a_0000_0000_0000);

    check!(
        vm::translate(SCRATCH_VIRT) == Translation::NotMapped,
        "scratch page mapped before test"
    );
    check!(
        vm::map_page(SCRATCH_VIRT, a, rw, MapMode::FailIfMapped).is_ok(),
        "map scratch -> A failed"
    );
    match vm::translate(SCRATCH_VIRT + 0x10) {
        Translation::Mapped { phys, size, flags } => {
            check!(phys == a.start() + 0x10, "scratch translates to {phys:#x}");
            check!(size == PageSize::Size4K, "scratch not a 4 KiB page");
            check!(
                flags.contains(PageFlags::WRITABLE)
                    && !flags.contains(PageFlags::EXECUTABLE)
                    && !flags.contains(PageFlags::USER),
                "scratch flags {:#x} are not RW/NX/supervisor",
                flags.bits()
            );
        }
        Translation::NotMapped => panic!("memory test failed: scratch not mapped"),
    }
    let entry = arch::paging::leaf_entry(SCRATCH_VIRT).unwrap_or(0);
    check!(
        entry & arch::paging::ENTRY_NO_EXECUTE != 0
            && entry & arch::paging::ENTRY_WRITABLE != 0
            && entry & arch::paging::ENTRY_USER == 0,
        "scratch PTE bits {entry:#x} wrong"
    );
    for i in [0usize, 1, 255, 511] {
        check!(
            read_virt(SCRATCH_VIRT, i) == 0xa5a5_0000_0000_0000 ^ i as u64,
            "virtual read of A word {i} mismatched"
        );
    }
    // SAFETY: SCRATCH_VIRT maps frame A, owned by this test.
    unsafe {
        (SCRATCH_VIRT as *mut u64)
            .add(7)
            .write_volatile(0xc0de_cafe)
    };
    check!(
        read_phys(a, 7) == 0xc0de_cafe,
        "virtual write not visible in A"
    );
    report(format_args!(
        "map {SCRATCH_VIRT:#x} -> {:#x} (4 KiB, RW, NX, supervisor): data visible both ways",
        a.start()
    ));

    check!(
        vm::map_page(SCRATCH_VIRT, b, rw, MapMode::FailIfMapped) == Err(MapError::AlreadyMapped),
        "existing mapping silently overwritten"
    );
    check!(
        read_virt(SCRATCH_VIRT, 0) == 0xa5a5_0000_0000_0000,
        "mapping changed after refused overwrite"
    );
    check!(
        vm::map_page(SCRATCH_VIRT, b, rw, MapMode::Replace).is_ok(),
        "explicit replace failed"
    );
    check!(
        read_virt(SCRATCH_VIRT, 0) == 0x5a5a_0000_0000_0000,
        "stale translation after replace (TLB not invalidated)"
    );
    report(format_args!(
        "overwrite refused; explicit replace -> {:#x} visible immediately (TLB invalidated)",
        b.start()
    ));

    check!(
        vm::unmap_page(SCRATCH_VIRT) == Ok(b),
        "unmap did not return B"
    );
    check!(
        vm::translate(SCRATCH_VIRT) == Translation::NotMapped,
        "scratch still translates after unmap"
    );
    check!(
        vm::unmap_page(SCRATCH_VIRT) == Err(UnmapError::NotMapped),
        "second unmap did not fail"
    );
    report(format_args!(
        "unmap returned {:#x}; translate reports NotMapped; second unmap rejected",
        b.start()
    ));

    let user_page = SCRATCH_VIRT + FRAME_SIZE;
    check!(
        vm::map_page(user_page, a, PageFlags::USER, MapMode::FailIfMapped).is_ok(),
        "user read-only map failed"
    );
    let entry = arch::paging::leaf_entry(user_page).unwrap_or(0);
    check!(
        entry & arch::paging::ENTRY_USER != 0
            && entry & arch::paging::ENTRY_WRITABLE == 0
            && entry & arch::paging::ENTRY_NO_EXECUTE != 0,
        "user PTE bits {entry:#x} wrong"
    );
    check!(vm::unmap_page(user_page) == Ok(a), "user page unmap failed");
    let exec_page = SCRATCH_VIRT + 2 * FRAME_SIZE;
    check!(
        vm::map_page(exec_page, a, PageFlags::EXECUTABLE, MapMode::FailIfMapped).is_ok(),
        "executable read-only map failed"
    );
    let entry = arch::paging::leaf_entry(exec_page).unwrap_or(0);
    check!(
        entry & arch::paging::ENTRY_NO_EXECUTE == 0 && entry & arch::paging::ENTRY_WRITABLE == 0,
        "exec PTE bits {entry:#x} wrong"
    );
    check!(vm::unmap_page(exec_page) == Ok(a), "exec page unmap failed");
    report(format_args!(
        "flags: user/read-only/NX and supervisor/read-only/exec PTEs encoded distinctly"
    ));

    check!(
        free_frame(a).is_ok() && free_frame(b).is_ok(),
        "freeing A/B failed"
    );
    let retained = free_before - frame_stats().free;
    // PDX-008M: the new P3 (a top-level kernel subtree, shared with every
    // process root) stays; the emptied P2 and P1 were reclaimed.
    check!(
        retained == 1,
        "expected 1 retained page table (P3), {retained} retained"
    );
    retained
}

/// Fault-path test (feature `test-unmapped-access`): read the scratch page the
/// self-test unmapped. A correct unmap + INVLPG must raise #PF with
/// CR2 = SCRATCH_VIRT; a stale TLB entry would let the read succeed.
#[cfg(feature = "test-unmapped-access")]
pub fn touch_unmapped_scratch() {
    crate::serial::write_str("[paradox] memory test: reading unmapped scratch page\n");
    // SAFETY: intentionally faults; the #PF handler reports and halts.
    let value = unsafe { (SCRATCH_VIRT as *const u64).read_volatile() };
    panic!("memory test failed: unmapped scratch read returned {value:#x}");
}
