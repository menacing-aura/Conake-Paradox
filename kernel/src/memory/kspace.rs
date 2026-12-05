//! PDX-008H: the kernel address space.
//!
//! The PDX-002 trampoline maps 0..1 GiB with writable, executable 2 MiB
//! identity pages. `harden` replaces that with a kernel root built here:
//!
//! | Range | Mapping |
//! |---|---|
//! | `KERNEL_VMA + 0x100000..image end` (P4 slot 511) | the kernel image at its higher-half link address (PDX-008HH), 4 KiB pages: boot header/trampoline R+NX, text R+X, rodata R+NX, data/bss R+W+NX; bootstrap page tables left unmapped |
//! | `DIRECT_MAP_BASE + P` (P4 slot 256) | direct map of RAM-type regions only (usable, ACPI reclaimable, kernel, boot, frame bitmap) below `memory::direct_map_capacity()`, R+W+NX, write-back; 1 GiB pages where the CPU has them and a whole aligned GiB is RAM, else 2 MiB where a whole aligned block is RAM, else 4 KiB at edges; the kernel's text/rodata frames are aliased read-only |
//! | `VGA_WINDOW` (P4 slot 384) | the VGA text page 0xB8000, R+W+NX, `MemoryType::Uncached` |
//! | slots 384+ (scratch, heap, kernel stacks) | the existing higher-half subtrees, shared unchanged |
//!
//! The kernel root maps nothing in the lower half (P4 slot 0 is empty): page
//! 0, legacy low memory, VGA's identity address, the old 1 MiB image address
//! and the rest of the old 0..1 GiB window all fault. Every mapping is
//! supervisor-only. The low `.boot` trampoline's pages are only reachable
//! through the image's higher-half alias (R+NX).
//!
//! After the switch the bootstrap page tables and (when it lies outside the
//! image) the Multiboot2 information are returned to the frame allocator.
//! `reclaim_boot_stack` later returns the 64 KiB bootstrap stack once the
//! idle thread runs on a guarded kernel stack.

use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};

use super::frame::FRAME_SIZE;
use super::map::RegionKind;
use super::vm::{MapError, MemoryType, PageFlags, Translation, PAGE_SIZE};
use super::{set_phys_window, FRAMES};
use crate::arch::x86_64::{self as arch, paging, KERNEL_VMA};
use crate::serial::{self, Serial};

/// Higher-half direct map of physical memory (P4 slot 256).
pub const DIRECT_MAP_BASE: u64 = 0xffff_8000_0000_0000;
/// One P4 slot: physical RAM above 512 GiB is not direct-mapped.
pub const DIRECT_MAP_MAX: u64 = 512 << 30;
/// Uncached VGA text window (P4 slot 384, away from the memory self-test page).
pub const VGA_WINDOW: u64 = 0xffff_c000_4000_0000;
const LARGE: u64 = 2 << 20;
const GIANT: u64 = 1 << 30;
/// P4 slot of the kernel image window (KERNEL_VMA).
const IMAGE_SLOT: usize = 511;

static DIRECT_LIMIT: AtomicU64 = AtomicU64::new(0);
static STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const LARGE_PAGES: usize = 0;
const SMALL_PAGES: usize = 1;
const IMAGE_PAGES: usize = 2;
const RECLAIMED_TABLES: usize = 3;
const RECLAIMED_INFO: usize = 4;
const RECLAIMED_STACK: usize = 5;
const GIANT_PAGES: usize = 6;

/// Direct-map page counts chosen at the switch: (1 GiB, 2 MiB, 4 KiB).
pub fn direct_map_pages() -> (u64, u64, u64) {
    (
        STATS[GIANT_PAGES].load(Ordering::Relaxed),
        STATS[LARGE_PAGES].load(Ordering::Relaxed),
        STATS[SMALL_PAGES].load(Ordering::Relaxed),
    )
}

/// End of the highest RAM run the direct map covers.
pub fn direct_map_limit() -> u64 {
    DIRECT_LIMIT.load(Ordering::Relaxed)
}

// Fields are reported through `Debug` in the boot panic message.
#[allow(dead_code)]
#[derive(Debug)]
pub enum HardenError {
    NoTable,
    SlotInUse(usize),
    Map(MapError),
}

impl From<MapError> for HardenError {
    fn from(error: MapError) -> Self {
        Self::Map(error)
    }
}

/// PDX-008M: choose the direct-map pages for `map`. Emits `(phys, size,
/// read_only)` for every page, in address order, and returns the end of the
/// highest RAM run mapped.
///
/// RAM-type regions ([`RegionKind::is_ram`]) below `capacity` are merged into
/// runs; any gap or non-RAM region (reserved, MMIO hole, ACPI NVS, bad,
/// unknown, legacy low memory) ends a run. Inside a run each page is the
/// largest of 1 GiB (when `giant_ok`), 2 MiB, 4 KiB that is naturally
/// aligned, lies wholly inside the run, and does not overlap `protect` (the
/// kernel text/rodata span, which needs a read-only alias), so a large page
/// never bridges a hole. Pages inside `protect` are 4 KiB and read-only.
pub(crate) fn plan_direct_map<E>(
    map: &super::map::MemoryMap,
    capacity: u64,
    giant_ok: bool,
    protect: (u64, u64),
    mut emit: impl FnMut(u64, u64, bool) -> Result<(), E>,
) -> Result<u64, E> {
    let mut runs = [(0u64, 0u64); super::map::MAX_MAP_REGIONS];
    let mut count = 0;
    for region in map.regions() {
        if !region.kind.is_ram() || region.start >= capacity {
            continue;
        }
        let start = region.start.next_multiple_of(FRAME_SIZE);
        let end = (region.end & !(FRAME_SIZE - 1)).min(capacity);
        if start >= end {
            continue;
        }
        if count > 0 && runs[count - 1].1 == start {
            runs[count - 1].1 = end;
        } else if count < runs.len() {
            runs[count] = (start, end);
            count += 1;
        }
    }
    let (protect_start, protect_end) = protect;
    let mut limit = 0;
    for &(start, end) in &runs[..count] {
        let mut phys = start;
        while phys < end {
            let fits = |size: u64| {
                phys.is_multiple_of(size)
                    && phys + size <= end
                    && (phys + size <= protect_start || phys >= protect_end)
            };
            let size = if giant_ok && fits(GIANT) {
                GIANT
            } else if fits(LARGE) {
                LARGE
            } else {
                PAGE_SIZE
            };
            let read_only = size == PAGE_SIZE && (protect_start..protect_end).contains(&phys);
            emit(phys, size, read_only)?;
            phys += size;
        }
        limit = limit.max(end);
    }
    Ok(limit)
}

/// Build the kernel root, switch CR3, move the physical window, and reclaim
/// the bootstrap page tables and boot information. Call once, after the
/// memory and heap self-tests, with interrupts disabled.
pub fn harden() -> Result<(), HardenError> {
    let layout = arch::kernel_layout();
    let (image_start, image_end) = layout.image;
    let old_root = paging::active_root_phys();
    let root = paging::new_table().ok_or(HardenError::NoTable)?;

    // 1. The kernel image at its link address, per-section permissions.
    let (pt_start, pt_end) = layout.boot_page_tables;
    let mut page = image_start;
    while page < image_end {
        if !(pt_start..pt_end).contains(&page) {
            let flags = if page < layout.text_start {
                PageFlags::READ_ONLY
            } else if page < layout.rodata_start {
                PageFlags::EXECUTABLE
            } else if page < layout.writable_start {
                PageFlags::READ_ONLY
            } else {
                PageFlags::WRITABLE
            };
            // SAFETY: `root` is unpublished; `page` is a loaded image frame.
            unsafe { paging::map_4k_into(root, KERNEL_VMA + page, page, flags) }?;
            STATS[IMAGE_PAGES].fetch_add(1, Ordering::Relaxed);
        }
        page += PAGE_SIZE;
    }

    // 2. Direct map of RAM-type regions below the direct-map capacity
    // (min of MAXPHYADDR and one P4 slot). Runs break at every non-RAM
    // region or gap, so no large page can bridge a hole, MMIO, reserved,
    // ACPI NVS or bad memory.
    let capacity = super::direct_map_capacity();
    let giant_ok = arch::cpu::caps().page_1g;
    let limit = {
        // A copy: mapping allocates page tables, which takes the frame lock.
        let map = FRAMES.lock().map().clone();
        plan_direct_map(
            &map,
            capacity,
            giant_ok,
            (image_start, layout.writable_start),
            |phys, size, read_only| {
                let virt = DIRECT_MAP_BASE + phys;
                // SAFETY: unpublished root.
                unsafe {
                    match size {
                        GIANT => {
                            paging::map_1g_into(root, virt, phys, PageFlags::WRITABLE)?;
                            STATS[GIANT_PAGES].fetch_add(1, Ordering::Relaxed);
                        }
                        LARGE => {
                            paging::map_2m_into(root, virt, phys, PageFlags::WRITABLE)?;
                            STATS[LARGE_PAGES].fetch_add(1, Ordering::Relaxed);
                        }
                        _ => {
                            let flags = if read_only {
                                PageFlags::READ_ONLY
                            } else {
                                PageFlags::WRITABLE
                            };
                            paging::map_4k_into(root, virt, phys, flags)?;
                            STATS[SMALL_PAGES].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                Ok::<(), HardenError>(())
            },
        )?
    };

    // 3. Shared higher-half subtrees (scratch, heap, kernel stacks). Slot 511
    // of the bootstrap root is the trampoline's 2 MiB KERNEL_VMA alias; the
    // new root replaced it with the per-section image mapping above.
    for index in 256..IMAGE_SLOT {
        let entry = paging::p4_entry(old_root, index);
        if entry & 1 == 0 {
            continue;
        }
        if paging::p4_entry(root, index) & 1 != 0 {
            return Err(HardenError::SlotInUse(index));
        }
        // SAFETY: unpublished root; the subtree stays live.
        unsafe { paging::copy_p4_entry(old_root, root, index) };
    }

    // 4. VGA text page, uncached.
    // SAFETY: unpublished root; 0xB8000 is the VGA text MMIO page.
    unsafe {
        paging::map_4k_into(
            root,
            VGA_WINDOW,
            0xb8000,
            PageFlags::WRITABLE.with_type(MemoryType::Uncached),
        )
    }?;

    // 4b. PDX-008M: an empty P3 for the MMIO window, so MMIO mapped after
    // processes exist is still shared with every process root.
    // SAFETY: unpublished root.
    unsafe { paging::reserve_p4_slot(root, super::mmio::MMIO_BASE as usize >> 39 & 0x1ff) }?;

    // 5. Switch. Nothing may touch page tables between the CR3 load and the
    // window move (both run with interrupts off on this CPU).
    let enabled = arch::disable_interrupts_saved();
    {
        let _tables = super::vm::lock_page_tables();
        // SAFETY: the new root maps this code, the boot stack and the
        // GDT/IDT/TSS at the same higher-half addresses (image slot 511),
        // the heap and every page table.
        unsafe { paging::activate_kernel_root(root) };
        set_phys_window(DIRECT_MAP_BASE, limit);
        crate::vga::set_base(VGA_WINDOW);
    }
    arch::restore_interrupts(enabled);
    DIRECT_LIMIT.store(limit, Ordering::Relaxed);

    // 6. Reclaim: the old tables are no longer reachable from any root.
    let tables = FRAMES
        .lock()
        .reclaim(RegionKind::BootstrapPageTables, pt_start, pt_end);
    STATS[RECLAIMED_TABLES].store(tables as u64, Ordering::Relaxed);
    let (info_start, info_end) = super::boot_info_range();
    let info_start = info_start & !(FRAME_SIZE - 1);
    let info_end = info_end.next_multiple_of(FRAME_SIZE);
    // Boot information inside the image's page span stays mapped as image
    // memory, so it is only reclaimed when it lies outside the image.
    let info = if info_end <= image_start || info_start >= image_end {
        FRAMES
            .lock()
            .reclaim(RegionKind::BootInfo, info_start, info_end)
    } else {
        0
    };
    STATS[RECLAIMED_INFO].store(info as u64, Ordering::Relaxed);

    let _ = writeln!(
        Serial,
        "[paradox] address space: kernel root {root:#x}; direct map {DIRECT_MAP_BASE:#x} for RAM below {} MiB ({} x 1 GiB, {} x 2 MiB, {} x 4 KiB); image phys {image_start:#x}-{image_end:#x} at {:#x} ({} pages); lower half empty; VGA window {VGA_WINDOW:#x}",
        limit >> 20,
        STATS[GIANT_PAGES].load(Ordering::Relaxed),
        STATS[LARGE_PAGES].load(Ordering::Relaxed),
        STATS[SMALL_PAGES].load(Ordering::Relaxed),
        KERNEL_VMA + image_start,
        STATS[IMAGE_PAGES].load(Ordering::Relaxed),
    );
    let _ = writeln!(
        Serial,
        "[paradox] address space: bootstrap identity map retired; reclaimed boot page tables {} KiB, boot info {} KiB",
        tables as u64 * 4,
        info as u64 * 4
    );
    Ok(())
}

/// Return the bootstrap stack after the idle thread left it: unmap it from
/// the kernel image and give its frames to the allocator.
pub fn reclaim_boot_stack() -> usize {
    let (bottom, top) = arch::kernel_layout().boot_stack;
    {
        let _tables = super::vm::lock_page_tables();
        let mut page = bottom;
        while page < top {
            // SAFETY: nothing runs on or references the bootstrap stack any
            // more; the kernel root is active (idle runs on it).
            let _ = unsafe { paging::unmap_4k(KERNEL_VMA + page) };
            page += PAGE_SIZE;
        }
    }
    let frames = FRAMES
        .lock()
        .reclaim(RegionKind::BootstrapStack, bottom, top);
    STATS[RECLAIMED_STACK].store(frames as u64, Ordering::Relaxed);
    let _ = writeln!(
        Serial,
        "[paradox] address space: idle moved to a guarded kernel stack; reclaimed boot stack {} KiB",
        frames as u64 * 4
    );
    frames
}

/// Reclaimed frames: (boot page tables, boot info, boot stack).
pub fn reclaimed() -> (u64, u64, u64) {
    (
        STATS[RECLAIMED_TABLES].load(Ordering::Relaxed),
        STATS[RECLAIMED_INFO].load(Ordering::Relaxed),
        STATS[RECLAIMED_STACK].load(Ordering::Relaxed),
    )
}

fn check(ok: bool, what: &str) {
    if !ok {
        panic!("address space test failed: {what}");
    }
}

fn flags_of(virt: u64) -> Option<PageFlags> {
    match paging::translate(virt) {
        Translation::Mapped { flags, .. } => Some(flags),
        Translation::NotMapped => None,
    }
}

/// Boot self-test of the hardened address space (COM1, tools/test-address-space.py).
pub fn selftest() {
    let layout = arch::kernel_layout();
    let (image_start, image_end) = layout.image;

    // Lower half: nothing at all, not even the old 1 MiB image address.
    for address in [
        0,
        0x1000,
        0x7000,
        0x9_f000,
        0xb_8000,
        0xf_f000,
        image_start,
        layout.text_start,
        image_end,
        0x0200_0000,
        0x3fff_f000,
    ] {
        check(
            flags_of(address).is_none(),
            "old identity address still mapped",
        );
    }
    let kernel_root = paging::kernel_root_phys();
    check(
        (0..256).all(|index| paging::p4_entry(kernel_root, index) & 1 == 0),
        "kernel root maps something in the lower half",
    );
    let (small, huge, user) = paging::audit_p4_slot(kernel_root, IMAGE_SLOT);
    check(
        huge == 0 && user == 0,
        "image slot has huge or user mappings",
    );
    let (pt_start, pt_end) = layout.boot_page_tables;
    let (stack_bottom, stack_top) = layout.boot_stack;
    let mut expected = (image_end - image_start - (pt_end - pt_start)) / PAGE_SIZE;
    if reclaimed().2 > 0 {
        expected -= (stack_top - stack_bottom) / PAGE_SIZE;
    }
    check(
        small as u64 == expected,
        "image slot holds more than the kernel image",
    );
    let _ = writeln!(
        Serial,
        "[paradox] address space test: lower half empty (no identity or low image mapping); image slot {IMAGE_SLOT}: {small} supervisor pages at {:#x}: PASS",
        KERNEL_VMA + image_start
    );

    // Image permissions (W^X).
    let text = flags_of(KERNEL_VMA + layout.text_start).unwrap_or(PageFlags::WRITABLE);
    let rodata = flags_of(KERNEL_VMA + layout.rodata_start).unwrap_or(PageFlags::WRITABLE);
    let data = flags_of(KERNEL_VMA + layout.writable_start).unwrap_or(PageFlags::EXECUTABLE);
    let boot = flags_of(KERNEL_VMA + image_start).unwrap_or(PageFlags::WRITABLE);
    check(
        text.contains(PageFlags::EXECUTABLE) && !text.contains(PageFlags::WRITABLE),
        "text not R+X",
    );
    for flags in [rodata, boot] {
        check(
            !flags.contains(PageFlags::EXECUTABLE) && !flags.contains(PageFlags::WRITABLE),
            "rodata/boot not R+NX",
        );
    }
    check(
        data.contains(PageFlags::WRITABLE) && !data.contains(PageFlags::EXECUTABLE),
        "data not RW+NX",
    );
    check(
        [text, rodata, data]
            .iter()
            .all(|f| !f.contains(PageFlags::USER)),
        "image page is user-accessible",
    );
    check(
        flags_of(KERNEL_VMA + pt_start).is_none(),
        "boot page tables still mapped",
    );
    let _ = writeln!(
        Serial,
        "[paradox] address space test: image W^X: text R+X, rodata R+NX, data R+W+NX, boot tables unmapped: PASS"
    );

    // Direct map: RW+NX supervisor RAM, read-only alias of kernel code.
    let alias = flags_of(DIRECT_MAP_BASE + layout.text_start).unwrap_or(PageFlags::WRITABLE);
    check(
        !alias.contains(PageFlags::WRITABLE) && !alias.contains(PageFlags::EXECUTABLE),
        "direct-map alias of kernel text is writable or executable",
    );
    let frame = super::allocate_frame().expect("address space test: no frame");
    let direct =
        super::phys_to_virt(frame.start(), FRAME_SIZE).expect("frame outside window") as u64;
    check(
        direct == DIRECT_MAP_BASE + frame.start(),
        "window is not the direct map",
    );
    let flags = flags_of(direct).unwrap_or(PageFlags::EXECUTABLE);
    check(
        flags.memory_type() == MemoryType::WriteBack,
        "direct map not write-back",
    );
    check(
        flags.contains(PageFlags::WRITABLE)
            && !flags.contains(PageFlags::EXECUTABLE)
            && !flags.contains(PageFlags::USER),
        "direct map not RW+NX supervisor",
    );
    // Data written through the direct map is visible through a second mapping.
    let scratch = 0xffff_c000_0000_0000u64;
    // SAFETY: the frame is ours; the scratch page is unused at this point.
    unsafe { (direct as *mut u64).write_volatile(0x5041_5241_444f_5848) };
    let mapped = super::vm::map_page(
        scratch,
        frame,
        PageFlags::WRITABLE,
        super::vm::MapMode::FailIfMapped,
    );
    check(mapped.is_ok(), "scratch mapping");
    // SAFETY: just mapped.
    let seen = unsafe { (scratch as *const u64).read_volatile() };
    let _ = super::vm::unmap_page(scratch);
    let _ = super::free_frame(frame);
    check(
        seen == 0x5041_5241_444f_5848,
        "direct-map data not visible through a second mapping",
    );
    let (offset, limit) = super::phys_window();
    let _ = writeln!(
        Serial,
        "[paradox] address space test: direct map {offset:#x}..+{limit:#x}: RW+NX supervisor, kernel text alias R+NX, data coherent: PASS"
    );
    let vga = flags_of(VGA_WINDOW).unwrap_or(PageFlags::EXECUTABLE);
    check(
        vga.contains(PageFlags::WRITABLE)
            && !vga.contains(PageFlags::EXECUTABLE)
            && vga.memory_type() == MemoryType::Uncached,
        "VGA window",
    );
    let (tables, info, _) = reclaimed();
    check(tables == 4, "boot page tables not reclaimed");
    let _ = writeln!(
        Serial,
        "[paradox] address space test: VGA window, reclaimed {} boot page-table frames and {info} boot-info frames: PASS",
        tables
    );
    serial::write_str("[paradox] address space test: PASS\n");
}

/// PDX-008H fault image: touch an address the bootstrap identity map used to
/// cover (768 MiB). Expects a supervisor #PF with CR2 = 0x30000000.
#[cfg(feature = "test-identity-access")]
pub fn touch_old_identity() {
    serial::write_str(
        "[paradox] address space test: reading retired identity address 0x30000000\n",
    );
    // SAFETY: deliberately invalid; must fault.
    let value = unsafe { core::ptr::read_volatile(0x3000_0000 as *const u64) };
    panic!("old identity address readable: {value:#x}");
}
