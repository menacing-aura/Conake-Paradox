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
use crate::sync::IrqLock;
use frame::{FrameAllocator, FrameStats, PhysFrame, FRAME_SIZE};
use map::{MapError, MemoryMap, RegionKind, RegionList};

pub mod kspace;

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

static FRAMES: IrqLock<FrameAllocator> = IrqLock::new(FrameAllocator::new());
static BOOT_INFO_START: AtomicU64 = AtomicU64::new(0);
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

/// Allocate one 4 KiB physical frame from usable RAM.
pub fn allocate_frame() -> Option<PhysFrame> {
    FRAMES.lock().allocate()
}

/// Return a frame obtained from [`allocate_frame`].
pub fn free_frame(frame: PhysFrame) -> Result<(), frame::FreeError> {
    FRAMES.lock().free(frame)
}

/// Frame for a page table: must be reachable through the physical window.
pub fn allocate_page_table_frame() -> Option<PhysFrame> {
    FRAMES.lock().allocate_below(phys_window().1)
}

static USABLE_BYTES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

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
    let boot = multiboot2::parse(magic, u64::from(info), |phys, len| {
        phys_to_virt(phys, len).map(|pointer| pointer.cast_const())
    })?;
    let _ = writeln!(
        Serial,
        "[paradox] memory: multiboot2 info {:#x}-{:#x}, {} firmware entries",
        boot.boot_info.0, boot.boot_info.1, boot.firmware_entries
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
        frames.init(&inputs);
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
    let features = unsafe { arch::paging::init() };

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
        "[paradox] memory: allocatable frames={} ({} KiB) untracked-above-4GiB={} KiB",
        stats.allocatable,
        stats.allocatable as u64 * FRAME_SIZE / 1024,
        stats.untracked_usable_bytes / 1024
    );
    let _ = writeln!(
        Serial,
        "[paradox] memory: paging cr3={:#x} nx={} wp={}",
        arch::paging::active_root_phys(),
        features.no_execute,
        features.write_protect
    );
    USABLE_BYTES.store(summary.usable, core::sync::atomic::Ordering::Relaxed);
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
