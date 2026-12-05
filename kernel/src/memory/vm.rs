//! Architecture-neutral virtual-memory interface.
//!
//! Callers express intent with [`PageFlags`]; the architecture backend
//! (`arch::x86_64::paging`) turns that into page-table bits. Policy checks that
//! do not depend on the page-table format (alignment, protected ranges) live
//! here so every backend enforces them.
//!
//! Page sizes: the API maps 4 KiB pages for fine-grained kernel mappings.
//! [`PageSize`] already models 2 MiB and 1 GiB leaves because the bootstrap
//! identity map uses 2 MiB pages and a future direct map / large kernel
//! regions should use them; adding `map_large` later does not change callers.

use core::ops::BitOr;

use super::frame::{PhysFrame, FRAME_SIZE};
use crate::arch::x86_64::paging;
use crate::sync::{LockLevel, OrderedLock};

pub const PAGE_SIZE: u64 = 4096;

/// End of the temporary bootstrap identity map (0..1 GiB, 2 MiB pages, built by
/// `boot.s`). The API refuses to map or unmap inside it, so code, stacks, VGA,
/// boot structures and the live page tables cannot be unmapped by accident.
pub const BOOTSTRAP_IDENTITY_END: u64 = 1 << 30;

/// PDX-008M: the memory (cache) type of a mapping. Architecture code turns
/// it into PAT/PCD/PWT bits (see `arch::x86_64::paging` for the PAT layout);
/// generic callers never see raw PAT combinations.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MemoryType {
    /// Normal RAM. The default.
    WriteBack,
    /// Strong uncacheable: device MMIO, VGA.
    Uncached,
    /// Write-combining: future framebuffers. Falls back to UC without PAT.
    WriteCombining,
}

impl MemoryType {
    pub const fn name(self) -> &'static str {
        match self {
            Self::WriteBack => "WB",
            Self::Uncached => "UC",
            Self::WriteCombining => "WC",
        }
    }

    const fn bits(self) -> u8 {
        match self {
            Self::WriteBack => 0,
            Self::Uncached => 1,
            Self::WriteCombining => 2,
        }
    }
}

/// Intent-level mapping permissions plus a memory type. Absence of a flag is
/// the restrictive default: read-only, non-executable, supervisor-only,
/// write-back.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PageFlags(u8);

impl PageFlags {
    /// Read-only, no-execute, supervisor-only, write-back.
    pub const READ_ONLY: Self = Self(0);
    pub const WRITABLE: Self = Self(1 << 0);
    pub const EXECUTABLE: Self = Self(1 << 1);
    /// Accessible from user mode (ring 3).
    pub const USER: Self = Self(1 << 2);
    pub const GLOBAL: Self = Self(1 << 4);
    const TYPE_SHIFT: u8 = 5;
    const TYPE_MASK: u8 = 0b11 << Self::TYPE_SHIFT;

    /// Permission bits of `other` are all present (the memory type is
    /// compared with [`PageFlags::memory_type`], not here).
    pub const fn contains(self, other: Self) -> bool {
        let other = other.0 & !Self::TYPE_MASK;
        self.0 & other == other
    }

    /// The same permissions with memory type `kind`.
    pub const fn with_type(self, kind: MemoryType) -> Self {
        Self(self.0 & !Self::TYPE_MASK | kind.bits() << Self::TYPE_SHIFT)
    }

    pub const fn memory_type(self) -> MemoryType {
        match (self.0 & Self::TYPE_MASK) >> Self::TYPE_SHIFT {
            0 => MemoryType::WriteBack,
            1 => MemoryType::Uncached,
            _ => MemoryType::WriteCombining,
        }
    }

    pub const fn bits(self) -> u8 {
        self.0
    }
}

impl BitOr for PageFlags {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PageSize {
    Size4K,
    Size2M,
    Size1G,
}

impl PageSize {
    pub const fn bytes(self) -> u64 {
        match self {
            Self::Size4K => 4 << 10,
            Self::Size2M => 2 << 20,
            Self::Size1G => 1 << 30,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Translation {
    NotMapped,
    Mapped {
        /// Physical address corresponding to the queried virtual address.
        phys: u64,
        size: PageSize,
        /// Effective permissions across every paging level.
        flags: PageFlags,
    },
}

/// What to do when the target page is already mapped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MapMode {
    /// Fail with `AlreadyMapped` (the default, safe choice).
    FailIfMapped,
    /// Replace the existing 4 KiB mapping and invalidate its TLB entry.
    Replace,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MapError {
    Misaligned,
    NonCanonical,
    /// Inside the bootstrap identity map or another protected range.
    ProtectedRange,
    AlreadyMapped,
    /// W^X policy: a mapping may be writable or executable, never both.
    WritableExecutable,
    /// A 2 MiB / 1 GiB page already covers the address; it is not split.
    HugePageConflict,
    /// No frame available for an intermediate page table.
    OutOfFrames,
    /// Non-executable mapping requested but the CPU lacks NX support.
    NoExecuteUnsupported,
    /// PDX-008M: the physical address is beyond the CPU's MAXPHYADDR.
    PhysicalOutOfRange,
    /// PDX-008M: the mapping would give a physical page a second, different
    /// memory type (rejected by the memory-type registry), or a non-WB type
    /// was requested outside `mmio::map_mmio`.
    CacheAlias,
    /// PDX-008M: `map_page` maps RAM frames only; device memory uses
    /// `mmio::map_mmio`.
    NotRam,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnmapError {
    Misaligned,
    NonCanonical,
    ProtectedRange,
    NotMapped,
    HugePageConflict,
}

/// Serializes every page-table modification on the active address space.
/// Level `PageTables` in the PDX-008M memory lock order (`sync::LockLevel`).
static PAGE_TABLE_LOCK: OrderedLock<()> = OrderedLock::new(LockLevel::PageTables, ());

/// For the PDX-008H kernel address-space switch, which edits low kernel
/// mappings that `map_page`/`unmap_page` deliberately refuse.
pub(crate) fn lock_page_tables() -> crate::sync::OrderedGuard<'static, ()> {
    PAGE_TABLE_LOCK.lock()
}

/// The kernel image's link window (PDX-008HH): code, data, stacks of the boot
/// path. Only `kspace` edits it, under the page-table lock.
pub const KERNEL_IMAGE_WINDOW: u64 = crate::arch::x86_64::KERNEL_VMA;

fn in_protected_range(virt: u64) -> bool {
    !(BOOTSTRAP_IDENTITY_END..KERNEL_IMAGE_WINDOW).contains(&virt)
}

/// Map one 4 KiB page `virt` -> `frame` in the active address space.
pub fn map_page(
    virt: u64,
    frame: PhysFrame,
    flags: PageFlags,
    mode: MapMode,
) -> Result<(), MapError> {
    if !virt.is_multiple_of(PAGE_SIZE) {
        return Err(MapError::Misaligned);
    }
    if !paging::is_canonical(virt) {
        return Err(MapError::NonCanonical);
    }
    if in_protected_range(virt) {
        return Err(MapError::ProtectedRange);
    }
    if flags.contains(PageFlags::WRITABLE) && flags.contains(PageFlags::EXECUTABLE) {
        return Err(MapError::WritableExecutable);
    }
    // PDX-008M: non-write-back memory is mapped only through
    // `mmio::map_mmio`, which reserves the physical range in the memory-type
    // registry first. Here only write-back is accepted, and a frame the
    // registry holds as UC/WC (MMIO, VGA) cannot get a WB alias.
    // Only RAM frames are mapped here (device memory goes through MMIO).
    let mmio = super::mmio::MMIO_BASE..super::mmio::MMIO_BASE + super::mmio::MMIO_SIZE;
    if mmio.contains(&virt) {
        return Err(MapError::ProtectedRange);
    }
    if flags.memory_type() != MemoryType::WriteBack
        || super::memtype::conflicts(frame.start(), FRAME_SIZE, MemoryType::WriteBack)
    {
        return Err(MapError::CacheAlias);
    }
    if !super::is_ram_page(frame.start()) {
        return Err(MapError::NotRam);
    }
    let _guard = PAGE_TABLE_LOCK.lock();
    // SAFETY: the lock serializes page-table writers; protected ranges that
    // hold live kernel state are rejected above.
    unsafe { paging::map_4k(virt, frame, flags, mode) }
}

/// Remove the 4 KiB mapping at `virt` and return the frame it pointed to.
/// The frame is not freed; ownership returns to the caller.
pub fn unmap_page(virt: u64) -> Result<PhysFrame, UnmapError> {
    if !virt.is_multiple_of(PAGE_SIZE) {
        return Err(UnmapError::Misaligned);
    }
    if !paging::is_canonical(virt) {
        return Err(UnmapError::NonCanonical);
    }
    if in_protected_range(virt) {
        return Err(UnmapError::ProtectedRange);
    }
    let _guard = PAGE_TABLE_LOCK.lock();
    // SAFETY: as in `map_page`.
    unsafe { paging::unmap_4k(virt) }
}

/// PDX-008M: map one MMIO page (only `mmio::map_mmio`, after it reserved
/// the physical range's memory type). Supervisor, NX, non-WB, inside the
/// MMIO window only.
pub(crate) fn map_mmio_page(virt: u64, frame: PhysFrame, flags: PageFlags) -> Result<(), MapError> {
    let window = super::mmio::MMIO_BASE..super::mmio::MMIO_BASE + super::mmio::MMIO_SIZE;
    if !window.contains(&virt)
        || flags.contains(PageFlags::USER)
        || flags.contains(PageFlags::EXECUTABLE)
        || flags.memory_type() == MemoryType::WriteBack
    {
        return Err(MapError::ProtectedRange);
    }
    if !virt.is_multiple_of(PAGE_SIZE) {
        return Err(MapError::Misaligned);
    }
    let _guard = PAGE_TABLE_LOCK.lock();
    // SAFETY: the page-table lock is held and the address is in the MMIO window.
    unsafe { paging::map_4k(virt, frame, flags, MapMode::FailIfMapped) }
}

/// Walk the active page tables for `virt`.
pub fn translate(virt: u64) -> Translation {
    if !paging::is_canonical(virt) {
        return Translation::NotMapped;
    }
    let _guard = PAGE_TABLE_LOCK.lock();
    paging::translate(virt)
}
