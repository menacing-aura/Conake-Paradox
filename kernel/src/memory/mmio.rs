//! PDX-008M: device-memory (MMIO) mapping groundwork.
//!
//! `map_mmio(phys, len, kind)` maps a device physical range into a dedicated
//! kernel window (P4 slot 385) and returns an owning [`MmioMapping`] that
//! unmaps itself on drop. Every MMIO page is supervisor-only, NX, writable,
//! and carries an explicit non-write-back memory type. RAM can never be
//! mapped here (the direct map already maps RAM write-back, so a second
//! UC/WC mapping would be an incompatible cache alias), and the window does
//! not overlap any other kernel mapping.
//!
//! No driver uses this yet (PCI/AHCI/NVMe/framebuffer are later milestones).

use crate::arch::x86_64::cpu;
use crate::sync::IrqLock;

use super::frame::PhysFrame;
use super::vm::{self, MapMode, MemoryType, PageFlags, PAGE_SIZE};

/// Base of the MMIO window (P4 slot 385, between the scratch/VGA slot 384
/// and the kernel heap at 416).
pub const MMIO_BASE: u64 = 0xffff_c080_0000_0000;
/// Size of the MMIO window.
pub const MMIO_SIZE: u64 = 64 << 30;
const MAX_MAPPINGS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MmioError {
    Empty,
    Overflow,
    /// Beyond the CPU's MAXPHYADDR.
    BeyondPhysLimit,
    /// The range contains RAM (kernel image, direct-mapped memory, ...).
    OverlapsRam,
    /// MMIO must not be write-back.
    WriteBackRefused,
    /// No room left in the MMIO window or the mapping table.
    WindowFull,
    /// Page-table mapping failed.
    Map(vm::MapError),
}

/// Live MMIO window ranges: (offset from MMIO_BASE, bytes); 0 bytes = free slot.
static WINDOW: IrqLock<[(u64, u64); MAX_MAPPINGS]> = IrqLock::new([(0, 0); MAX_MAPPINGS]);

/// An owned MMIO mapping. Dropping it unmaps the pages and frees the window range.
#[derive(Debug)]
pub struct MmioMapping {
    base: u64,
    pages: u64,
    offset: u64,
    len: u64,
    phys: u64,
    kind: MemoryType,
}

impl MmioMapping {
    /// Virtual address of `phys` (the requested start, not page-rounded).
    pub fn virt(&self) -> u64 {
        self.base + self.offset
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn phys(&self) -> u64 {
        self.phys
    }

    pub fn memory_type(&self) -> MemoryType {
        self.kind
    }

    /// Page-rounded virtual span `[start, end)`.
    pub fn span(&self) -> (u64, u64) {
        (self.base, self.base + self.pages * PAGE_SIZE)
    }
}

impl Drop for MmioMapping {
    fn drop(&mut self) {
        for page in 0..self.pages {
            let _ = vm::unmap_page(self.base + page * PAGE_SIZE);
        }
        release(self.base - MMIO_BASE);
    }
}

fn reserve(bytes: u64) -> Option<u64> {
    let mut window = WINDOW.lock();
    // Lowest gap: candidates are 0 and the end of every live range.
    let mut best: Option<u64> = None;
    let candidates = core::iter::once(0).chain(
        window
            .iter()
            .filter(|(_, len)| *len != 0)
            .map(|(start, len)| start + len),
    );
    for candidate in candidates {
        let end = candidate.checked_add(bytes)?;
        if end > MMIO_SIZE {
            continue;
        }
        let free = window
            .iter()
            .filter(|(_, len)| *len != 0)
            .all(|&(start, len)| end <= start || start + len <= candidate);
        if free && best.is_none_or(|best| candidate < best) {
            best = Some(candidate);
        }
    }
    let start = best?;
    let slot = window.iter_mut().find(|(_, len)| *len == 0)?;
    *slot = (start, bytes);
    Some(start)
}

fn release(offset: u64) {
    let mut window = WINDOW.lock();
    if let Some(slot) = window
        .iter_mut()
        .find(|(start, len)| *len != 0 && *start == offset)
    {
        *slot = (0, 0);
    }
}

/// Map device memory `[phys, phys + len)` with memory type `kind`.
pub fn map_mmio(phys: u64, len: u64, kind: MemoryType) -> Result<MmioMapping, MmioError> {
    if len == 0 {
        return Err(MmioError::Empty);
    }
    if kind == MemoryType::WriteBack {
        return Err(MmioError::WriteBackRefused);
    }
    let end = phys.checked_add(len).ok_or(MmioError::Overflow)?;
    let first = phys & !(PAGE_SIZE - 1);
    let last = end
        .checked_next_multiple_of(PAGE_SIZE)
        .ok_or(MmioError::Overflow)?;
    if last > cpu::caps().phys_limit() {
        return Err(MmioError::BeyondPhysLimit);
    }
    if super::is_ram(first, last - first) {
        return Err(MmioError::OverlapsRam);
    }
    let pages = (last - first) / PAGE_SIZE;
    let offset = reserve(last - first).ok_or(MmioError::WindowFull)?;
    let mapping = MmioMapping {
        base: MMIO_BASE + offset,
        pages: 0,
        offset: phys - first,
        len,
        phys,
        kind,
    };
    let mut mapping = mapping;
    let flags = PageFlags::WRITABLE.with_type(kind);
    for page in 0..pages {
        let frame = PhysFrame::from_start(first + page * PAGE_SIZE).expect("page-aligned");
        // On error `mapping` drops and unmaps the pages mapped so far.
        vm::map_page(
            mapping.base + page * PAGE_SIZE,
            frame,
            flags,
            MapMode::FailIfMapped,
        )
        .map_err(MmioError::Map)?;
        mapping.pages += 1;
    }
    Ok(mapping)
}

/// Live MMIO mappings (for audits and tests).
pub fn live_mappings() -> usize {
    WINDOW.lock().iter().filter(|(_, len)| *len != 0).count()
}
