//! Paradox memory management (PDX-004): boot memory map, physical frame
//! allocator, and the virtual-memory mapping interface.
//!
//! Layering:
//! - `boot::*` adapters turn protocol data into a raw [`map::RegionList`].
//! - [`map::MemoryMap`] is the Paradox-owned, normalized physical map.
//! - [`frame::FrameAllocator`] hands out 4 KiB frames from usable regions only.
//! - [`vm`] is the arch-neutral mapping API over `arch::x86_64::paging`.

pub mod frame;
pub mod map;
pub mod selftest;
pub mod vm;

use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64 as arch;
use crate::boot::multiboot2::{self, BootInfoError};
use crate::serial::{self, Serial};
use crate::sync::{IrqLock, LockLevel, OrderedLock};
use frame::{
    ContiguousError, FrameAllocator, FrameStats, Metadata, PhysFrame, PhysRange, Zone, FRAME_SIZE,
};
use map::{MapError, MemoryMap, RegionKind, RegionList};

pub mod kspace;
pub mod memtype;
pub mod mmio;
pub mod modern;
pub mod torture;

/// Physical-memory window: how the kernel reaches physical address P.
///
/// Early boot: P at virtual P for P < 1 GiB (the bootstrap identity map).
/// After the PDX-008H switch (`kspace::harden`): P at
/// `kspace::DIRECT_MAP_BASE + P` for RAM below the direct-map limit. Only the
/// window moves; page-table code and the allocator are unaffected.
static PHYS_WINDOW_OFFSET: AtomicU64 = AtomicU64::new(0);
static PHYS_WINDOW_LIMIT: AtomicU64 = AtomicU64::new(vm::BOOTSTRAP_IDENTITY_END);

/// Current (offset, limit) of the physical window.
pub fn phys_window() -> (u64, u64) {
    (
        PHYS_WINDOW_OFFSET.load(Ordering::Relaxed),
        PHYS_WINDOW_LIMIT.load(Ordering::Relaxed),
    )
}

/// Move the window (only `kspace` calls this, right after its CR3 switch).
fn set_phys_window(offset: u64, limit: u64) {
    PHYS_WINDOW_OFFSET.store(offset, Ordering::Relaxed);
    PHYS_WINDOW_LIMIT.store(limit, Ordering::Relaxed);
}

/// Map a physical range to a kernel pointer, if it lies inside the window.
/// After PDX-008H the window covers RAM-type regions only; callers pass
/// frames they own (page tables, allocator frames), never MMIO.
pub fn phys_to_virt(phys: u64, len: u64) -> Option<*mut u8> {
    let end = phys.checked_add(len)?;
    let (offset, limit) = phys_window();
    (end <= limit).then(|| (offset + phys) as *mut u8)
}

/// Level `Frames` (innermost) in the PDX-008M memory lock order.
static FRAMES: OrderedLock<FrameAllocator> =
    OrderedLock::new(LockLevel::Frames, FrameAllocator::new());
static BOOT_INFO_START: AtomicU64 = AtomicU64::new(0);
static AP_TRAMPOLINE: AtomicU64 = AtomicU64::new(0);

/// PDX-008M: the low page reserved for future AP startup (0 if none found).
pub fn ap_trampoline_page() -> u64 {
    AP_TRAMPOLINE.load(Ordering::Relaxed)
}
static BOOT_INFO_END: AtomicU64 = AtomicU64::new(0);

/// Physical range of the boot-information structure (reserved while needed).
pub fn boot_info_range() -> (u64, u64) {
    (
        BOOT_INFO_START.load(Ordering::Relaxed),
        BOOT_INFO_END.load(Ordering::Relaxed),
    )
}

/// Firmware-only map, kept for accounting and diagnostics.
static FIRMWARE_MAP: IrqLock<MemoryMap> = IrqLock::new(MemoryMap::EMPTY);

/// Allocate one 4 KiB physical frame from usable RAM. Prefers Normal (above
/// 4 GiB), then DMA32, then DMA, and always returns a frame reachable
/// through the current physical window (before the PDX-008H switch that is
/// the low 1 GiB).
pub fn allocate_frame() -> Option<PhysFrame> {
    FRAMES.lock().allocate_within(phys_window().1)
}

/// Lowest free frame ending at or below `limit` (e.g. a DMA32 buffer).
pub fn allocate_below(limit: u64) -> Option<PhysFrame> {
    FRAMES.lock().allocate_below(limit.min(phys_window().1))
}

/// Lowest free frame of `zone`.
pub fn allocate_from_zone(zone: Zone) -> Option<PhysFrame> {
    let mut frames = FRAMES.lock();
    let frame = frames.allocate_from_zone(zone)?;
    if frame.end() > phys_window().1 {
        // Not reachable yet (early boot); give it back.
        let _ = frames.free(frame);
        return None;
    }
    Some(frame)
}

/// PDX-008M: an owned run of physically contiguous frames (not `Copy`, not
/// `Clone`). Dropping it returns every frame to the allocator; there is no
/// way to free part of it or to free it twice. Kernel-only.
#[derive(Debug)]
pub struct ContiguousFrames {
    range: PhysRange,
}

impl ContiguousFrames {
    pub fn start(&self) -> u64 {
        self.range.start
    }

    pub fn frames(&self) -> u64 {
        self.range.frames
    }

    pub fn end(&self) -> u64 {
        self.range.end()
    }

    pub fn bytes(&self) -> u64 {
        self.range.frames * FRAME_SIZE
    }

    /// Kernel pointer to the run through the direct map.
    pub fn as_mut_ptr(&self) -> *mut u8 {
        phys_to_virt(self.range.start, self.bytes()).expect("contiguous run in the direct map")
    }
}

impl Drop for ContiguousFrames {
    fn drop(&mut self) {
        FRAMES
            .lock()
            .free_contiguous(self.range)
            .expect("freeing an owned contiguous run");
    }
}

/// Contiguous frames per `request` (count, alignment, min/max physical
/// address, no-cross boundary); all or nothing. Reachable through the
/// current physical window. Kernel-only (never reachable from ring 3).
pub fn allocate_contiguous(
    request: frame::ContiguousRequest,
) -> Result<ContiguousFrames, ContiguousError> {
    let request = request.below(request.max_phys.min(phys_window().1));
    let range = FRAMES.lock().allocate_contiguous(request)?;
    Ok(ContiguousFrames { range })
}

/// True when the whole page at `phys` is RAM (`RegionKind::is_ram`).
pub fn is_ram_page(phys: u64) -> bool {
    match phys.checked_add(FRAME_SIZE) {
        Some(end) => FRAMES.lock().map().is_ram_range(phys, end),
        None => false,
    }
}

/// Return a frame obtained from [`allocate_frame`].
pub fn free_frame(frame: PhysFrame) -> Result<(), frame::FreeError> {
    FRAMES.lock().free(frame)
}

/// Frame for a page table: must be reachable through the physical window.
pub fn allocate_page_table_frame() -> Option<PhysFrame> {
    allocate_frame()
}

/// True when any byte of `[phys, phys + len)` is RAM the direct map covers
/// write-back (PDX-008M cache-alias rule; overflow counts as RAM).
pub fn is_ram(phys: u64, len: u64) -> bool {
    match phys.checked_add(len) {
        Some(end) => FRAMES.lock().map().overlaps_ram(phys, end),
        None => true,
    }
}

/// PDX-008M: highest physical address the direct map can cover
/// (min of MAXPHYADDR and the 512 GiB P4-slot capacity).
pub fn direct_map_capacity() -> u64 {
    arch::cpu::caps().phys_limit().min(kspace::DIRECT_MAP_MAX)
}

static USABLE_BYTES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static FIRMWARE_USABLE: AtomicU64 = AtomicU64::new(0);

/// RAM the firmware reported as usable (bytes), for MEMINFO.
pub fn firmware_usable_bytes() -> u64 {
    FIRMWARE_USABLE.load(Ordering::Relaxed)
}

/// Usable RAM reported at boot (bytes), for SYSINFO/MEMINFO.
pub fn usable_bytes() -> u64 {
    USABLE_BYTES.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn frame_stats() -> FrameStats {
    FRAMES.lock().stats()
}

// Fields are reported through `Debug` in the boot panic message.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub enum InitError {
    Boot(BootInfoError),
    Map(MapError),
    Cpu(arch::cpu::CpuCapsError),
    Frames(frame::InitError),
}

impl From<arch::cpu::CpuCapsError> for InitError {
    fn from(error: arch::cpu::CpuCapsError) -> Self {
        Self::Cpu(error)
    }
}

impl From<frame::InitError> for InitError {
    fn from(error: frame::InitError) -> Self {
        Self::Frames(error)
    }
}

impl From<BootInfoError> for InitError {
    fn from(error: BootInfoError) -> Self {
        Self::Boot(error)
    }
}

impl From<MapError> for InitError {
    fn from(error: MapError) -> Self {
        Self::Map(error)
    }
}

/// Byte totals reported at boot.
#[derive(Clone, Copy, Debug)]
pub struct MemorySummary {
    /// Union of every firmware-described range, any type.
    pub discovered: u64,
    /// Firmware-usable RAM before the kernel withholds anything.
    pub firmware_usable: u64,
    /// Firmware non-usable ranges (reserved, ACPI, bad, unknown).
    pub firmware_reserved: u64,
    /// Firmware-usable bytes withheld for kernel/boot/legacy use.
    pub withheld: u64,
    /// Usable bytes in the final map.
    pub usable: u64,
}

/// Bounded number of map lines printed at boot.
const MAX_PRINTED_REGIONS: usize = 24;

/// Parse the Multiboot2 handoff, build the Paradox memory map, initialize the
/// frame allocator and paging features. Call once, after the IDT is loaded.
pub fn init(magic: u32, info: u32) -> Result<MemorySummary, InitError> {
    let caps = arch::cpu::detect()?;
    let _ = writeln!(
        Serial,
        "[paradox] cpu: MAXPHYADDR={} bits ({}), linear={} bits, nx={} 1g-pages={} pat={} pge={} la57={} (4-level paging kept)",
        caps.phys_bits,
        if caps.phys_bits_reported {
            "cpuid 0x80000008"
        } else {
            "default, no 0x80000008"
        },
        caps.linear_bits,
        caps.nx,
        caps.page_1g,
        caps.pat,
        caps.pge,
        caps.la57
    );
    let boot = multiboot2::parse(magic, u64::from(info), |phys, len| {
        phys_to_virt(phys, len).map(|pointer| pointer.cast_const())
    })?;
    let _ = writeln!(
        Serial,
        "[paradox] memory: multiboot2 info {:#x}-{:#x}, {} firmware entries",
        boot.boot_info.0, boot.boot_info.1, boot.firmware_entries
    );
    let _ = writeln!(
        Serial,
        "[paradox] memory: firmware map: {} overflowing usable entries rejected; usable rounded inward, non-usable outward; precedence bad > ACPI NVS > reserved/unknown > kernel/boot/metadata > ACPI reclaimable > usable",
        boot.rejected_entries
    );

    BOOT_INFO_START.store(boot.boot_info.0, Ordering::Relaxed);
    BOOT_INFO_END.store(boot.boot_info.1, Ordering::Relaxed);
    let (discovered, firmware_usable) = {
        let mut firmware_map = FIRMWARE_MAP.lock();
        firmware_map.rebuild(&boot.firmware);
        (
            firmware_map.total_bytes(),
            firmware_map.bytes_of(RegionKind::Usable),
        )
    };

    let layout = arch::kernel_layout();
    let mut inputs = RegionList::new();
    for region in boot.firmware.as_slice() {
        inputs.push(region.start, region.end, region.kind)?;
    }
    // PDX-008M: keep one firmware-usable page below 1 MiB (not frame 0, not
    // the EBDA/VGA area) for future SMP AP startup. Not allocatable.
    let trampoline = boot
        .firmware
        .as_slice()
        .iter()
        .filter(|region| region.kind == RegionKind::Usable)
        .filter_map(|region| {
            let end = region.end.min(0x9_f000) & !(FRAME_SIZE - 1);
            let start = region.start.max(0x1000).next_multiple_of(FRAME_SIZE);
            (end > start).then_some(end - FRAME_SIZE)
        })
        .filter(|&page| page + FRAME_SIZE <= boot.boot_info.0 || page >= boot.boot_info.1)
        .max();
    if let Some(page) = trampoline {
        inputs.push(page, page + FRAME_SIZE, RegionKind::ApTrampoline)?;
        AP_TRAMPOLINE.store(page, Ordering::Relaxed);
    }
    // Everything the kernel must never hand out. Overlays are frame-rounded
    // outward so partial frames are withheld too.
    let overlays = [
        (0, 0x10_0000, RegionKind::LegacyLowMemory),
        (layout.image.0, layout.image.1, RegionKind::KernelImage),
        (
            layout.boot_page_tables.0,
            layout.boot_page_tables.1,
            RegionKind::BootstrapPageTables,
        ),
        (
            layout.boot_stack.0,
            layout.boot_stack.1,
            RegionKind::BootstrapStack,
        ),
        (boot.boot_info.0, boot.boot_info.1, RegionKind::BootInfo),
    ];
    for (start, end, kind) in overlays {
        inputs.push(round_down(start), round_up(end), kind)?;
    }
    let usable = {
        let mut frames = FRAMES.lock();
        frames.init(
            &mut inputs,
            direct_map_capacity(),
            Metadata::Carve {
                window_limit: vm::BOOTSTRAP_IDENTITY_END,
            },
        )?;
        let map = frames.map();
        serial::write_str("[paradox] memory: map\n");
        for region in map.regions().iter().take(MAX_PRINTED_REGIONS) {
            let _ = writeln!(Serial, "[paradox] memory:   {region}");
        }
        if map.regions().len() > MAX_PRINTED_REGIONS {
            let _ = writeln!(
                Serial,
                "[paradox] memory:   ... {} more regions",
                map.regions().len() - MAX_PRINTED_REGIONS
            );
        }
        map.bytes_of(RegionKind::Usable)
    };

    // SAFETY: once, bootstrap CPU, before any vm mapping is created.
    let features = unsafe { arch::paging::init(caps) };

    let summary = MemorySummary {
        discovered,
        firmware_usable,
        firmware_reserved: discovered - firmware_usable,
        withheld: firmware_usable - usable,
        usable,
    };
    let stats = frame_stats();
    let _ = writeln!(
        Serial,
        "[paradox] memory: discovered={} KiB firmware-usable={} KiB usable={} KiB reserved={} KiB withheld={} KiB",
        summary.discovered / 1024,
        summary.firmware_usable / 1024,
        summary.usable / 1024,
        summary.firmware_reserved / 1024,
        summary.withheld / 1024
    );
    let _ = writeln!(
        Serial,
        "[paradox] memory: allocatable frames={} ({} KiB) unmanaged-usable={} KiB",
        stats.allocatable,
        stats.allocatable as u64 * FRAME_SIZE / 1024,
        stats.unmanaged_usable_bytes / 1024
    );
    let _ = writeln!(
        Serial,
        "[paradox] memory: AP trampoline page reserved at {:#x} (future SMP; not allocatable)",
        ap_trampoline_page()
    );
    if stats.unmanaged_usable_bytes > 0 {
        let _ = writeln!(
            Serial,
            "[paradox] memory: WARNING: {} MiB of usable RAM lies above the managed limit {:#x} (min of MAXPHYADDR and direct-map capacity) and is not used",
            stats.unmanaged_usable_bytes >> 20,
            stats.managed_limit
        );
    }
    let _ = writeln!(
        Serial,
        "[paradox] memory: allocator: per-segment bitmaps, {} segments, metadata {} KiB ({} words) at {:#x} (reserved as frame-bitmap), managed limit {:#x}, highest managed frame end {:#x}",
        stats.segments,
        (stats.metadata.1 - stats.metadata.0) / 1024,
        FRAMES.lock().bitmap_words(),
        stats.metadata.0,
        stats.managed_limit,
        stats.highest_managed
    );
    let _ = writeln!(
        Serial,
        "[paradox] memory: zones: {} {} KiB, {} {} KiB, {} {} KiB",
        Zone::Dma.name(),
        stats.zone_total[Zone::Dma as usize] as u64 * 4,
        Zone::Dma32.name(),
        stats.zone_total[Zone::Dma32 as usize] as u64 * 4,
        Zone::Normal.name(),
        stats.zone_total[Zone::Normal as usize] as u64 * 4
    );
    let _ = writeln!(
        Serial,
        "[paradox] memory: paging cr3={:#x} nx={} wp={} pat={} ({:#018x})",
        arch::paging::active_root_phys(),
        features.no_execute,
        features.write_protect,
        features.pat,
        arch::paging::pat_msr()
    );
    USABLE_BYTES.store(summary.usable, core::sync::atomic::Ordering::Relaxed);
    FIRMWARE_USABLE.store(summary.firmware_usable, Ordering::Relaxed);
    Ok(summary)
}

/// Run the deterministic allocator and mapping checks. Panics on failure.
pub fn run_selftest() {
    selftest::run();
}

const fn round_down(address: u64) -> u64 {
    address & !(FRAME_SIZE - 1)
}

const fn round_up(address: u64) -> u64 {
    address.div_ceil(FRAME_SIZE) * FRAME_SIZE
}
