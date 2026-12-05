//! PDX-008M: device-memory (MMIO) mapping groundwork.
//!
//! `map_mmio(phys, len, kind)` maps a device physical range into a dedicated
//! kernel window (P4 slot 385) and returns an owning, non-Copy
//! [`MmioMapping`]. Every MMIO page is supervisor-only, NX, writable, and
//! carries an explicit non-write-back memory type that is first reserved in
//! the memory-type registry (`memtype`), so RAM and pages already held with
//! another type are refused. MMIO physical addresses may lie above the RAM
//! direct-map limit as long as they are below MAXPHYADDR.
//!
//! The mapping is never exposed as `&T`/`&mut T` (references let the
//! compiler assume dereferenceable, side-effect-free memory). Access goes
//! through bounds- and alignment-checked volatile `read_*`/`write_*`
//! helpers on raw pointers. Dropping the mapping unmaps every page (each
//! unmap invalidates its TLB entry), releases the window range, and then
//! releases the memory-type reservation. Callers must quiesce the device
//! first.
//!
//! Lock order: `MmioWindow` -> `MemTypes` -> `PageTables` -> `Frames`; no
//! lock is held across the steps.
//!
//! No driver uses this yet (PCI/AHCI/NVMe/framebuffer are later milestones).

use crate::arch::x86_64::cpu;
use crate::sync::{LockLevel, OrderedLock};

use super::frame::PhysFrame;
use super::memtype::{self, MemTypeError};
use super::vm::{self, MemoryType, PageFlags, PAGE_SIZE};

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
    /// Part of the range is already reserved with a different memory type.
    TypeConflict(MemoryType),
    /// MMIO must not be write-back.
    WriteBackRefused,
    /// No room left in the MMIO window or the mapping table.
    WindowFull,
    /// Page-table mapping failed.
    Map(vm::MapError),
    /// Accessor offset outside the requested range.
    OutOfBounds,
    /// Accessor offset not aligned to the access size.
    Misaligned,
}

/// Live MMIO window ranges: (offset from MMIO_BASE, bytes); 0 bytes = free slot.
/// Level `MmioWindow` (outermost) in the PDX-008M memory lock order.
static WINDOW: OrderedLock<[(u64, u64); MAX_MAPPINGS]> =
    OrderedLock::new(LockLevel::MmioWindow, [(0, 0); MAX_MAPPINGS]);

/// An owned MMIO mapping (not `Copy`, not `Clone`). Dropping it unmaps the
/// pages, frees the window range and releases the memory-type reservation.
#[derive(Debug)]
pub struct MmioMapping {
    /// Page-aligned virtual base of the window range.
    base: u64,
    /// Pages currently mapped (all of them once construction succeeds).
    pages: u64,
    /// Page-aligned physical base.
    phys_base: u64,
    /// Byte offset of the requested start inside the first page.
    offset: u64,
    /// Requested length in bytes (accessors are bounded by this).
    len: u64,
    /// Effective memory type (WC falls back to UC without PAT).
    kind: MemoryType,
    /// The memory-type reservation is held.
    reserved: bool,
}

impl MmioMapping {
    /// Virtual address of the requested physical start (diagnostics only:
    /// access through the volatile helpers, never by casting to a reference).
    pub fn virt(&self) -> u64 {
        self.base + self.offset
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    /// Requested physical start.
    pub fn phys(&self) -> u64 {
        self.phys_base + self.offset
    }

    pub fn phys_base(&self) -> u64 {
        self.phys_base
    }

    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn memory_type(&self) -> MemoryType {
        self.kind
    }

    /// Page-rounded virtual span `[start, end)`.
    pub fn span(&self) -> (u64, u64) {
        (self.base, self.base + self.pages * PAGE_SIZE)
    }

    fn pointer(&self, offset: u64, size: u64) -> Result<u64, MmioError> {
        let end = offset.checked_add(size).ok_or(MmioError::OutOfBounds)?;
        if end > self.len {
            return Err(MmioError::OutOfBounds);
        }
        let address = self.virt() + offset;
        if !address.is_multiple_of(size) {
            return Err(MmioError::Misaligned);
        }
        Ok(address)
    }

    pub fn read_u8(&self, offset: u64) -> Result<u8, MmioError> {
        let address = self.pointer(offset, 1)?;
        // SAFETY: inside this live, owned UC/WC mapping; volatile raw access.
        Ok(unsafe { core::ptr::read_volatile(address as *const u8) })
    }

    pub fn read_u32(&self, offset: u64) -> Result<u32, MmioError> {
        let address = self.pointer(offset, 4)?;
        // SAFETY: as above, 4-byte aligned.
        Ok(unsafe { core::ptr::read_volatile(address as *const u32) })
    }

    pub fn read_u64(&self, offset: u64) -> Result<u64, MmioError> {
        let address = self.pointer(offset, 8)?;
        // SAFETY: as above, 8-byte aligned.
        Ok(unsafe { core::ptr::read_volatile(address as *const u64) })
    }

    pub fn write_u8(&self, offset: u64, value: u8) -> Result<(), MmioError> {
        let address = self.pointer(offset, 1)?;
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile(address as *mut u8, value) };
        Ok(())
    }

    pub fn write_u32(&self, offset: u64, value: u32) -> Result<(), MmioError> {
        let address = self.pointer(offset, 4)?;
        // SAFETY: as above, 4-byte aligned.
        unsafe { core::ptr::write_volatile(address as *mut u32, value) };
        Ok(())
    }

    pub fn write_u64(&self, offset: u64, value: u64) -> Result<(), MmioError> {
        let address = self.pointer(offset, 8)?;
        // SAFETY: as above, 8-byte aligned.
        unsafe { core::ptr::write_volatile(address as *mut u64, value) };
        Ok(())
    }
}

impl Drop for MmioMapping {
    fn drop(&mut self) {
        // Unmap (each unmap invalidates its page) before the window range or
        // the type reservation can be reused.
        for page in 0..self.pages {
            let _ = vm::unmap_page(self.base + page * PAGE_SIZE);
        }
        release(self.base - MMIO_BASE);
        if self.reserved {
            let bytes = self.pages_total() * PAGE_SIZE;
            memtype::release(self.phys_base, bytes, self.kind)
                .expect("releasing an MMIO memory-type reservation");
        }
    }
}

impl MmioMapping {
    fn pages_total(&self) -> u64 {
        (self.offset + self.len).div_ceil(PAGE_SIZE)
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

/// Map device memory `[phys, phys + len)` with memory type `kind` (UC or
/// WC; WC becomes UC without PAT). Sub-page starts and lengths are allowed;
/// the mapping covers every page they touch.
pub fn map_mmio(phys: u64, len: u64, kind: MemoryType) -> Result<MmioMapping, MmioError> {
    if len == 0 {
        return Err(MmioError::Empty);
    }
    if kind == MemoryType::WriteBack {
        return Err(MmioError::WriteBackRefused);
    }
    let kind = crate::arch::x86_64::paging::effective_type(kind);
    let end = phys.checked_add(len).ok_or(MmioError::Overflow)?;
    let first = phys & !(PAGE_SIZE - 1);
    let last = end
        .checked_next_multiple_of(PAGE_SIZE)
        .ok_or(MmioError::Overflow)?;
    if last > cpu::caps().phys_limit() {
        return Err(MmioError::BeyondPhysLimit);
    }
    let bytes = last - first;
    let pages = bytes / PAGE_SIZE;
    // Order: window (MmioWindow) -> type reservation (MemTypes) -> page
    // tables (PageTables -> Frames). No lock is held across steps.
    let offset = reserve(bytes).ok_or(MmioError::WindowFull)?;
    let mut mapping = MmioMapping {
        base: MMIO_BASE + offset,
        pages: 0,
        phys_base: first,
        offset: phys - first,
        len,
        kind,
        reserved: false,
    };
    // On any error below, dropping `mapping` undoes what was done so far.
    memtype::reserve(first, bytes, kind).map_err(|error| match error {
        MemTypeError::ConflictsWithRam => MmioError::OverlapsRam,
        MemTypeError::Conflict(other) => MmioError::TypeConflict(other),
        _ => MmioError::WindowFull,
    })?;
    mapping.reserved = true;
    let flags = PageFlags::WRITABLE.with_type(kind);
    for page in 0..pages {
        let frame = PhysFrame::from_start(first + page * PAGE_SIZE).expect("page-aligned");
        vm::map_mmio_page(mapping.base + page * PAGE_SIZE, frame, flags).map_err(MmioError::Map)?;
        mapping.pages += 1;
    }
    Ok(mapping)
}

/// Live MMIO mappings (for audits and tests).
pub fn live_mappings() -> usize {
    WINDOW.lock().iter().filter(|(_, len)| *len != 0).count()
}
