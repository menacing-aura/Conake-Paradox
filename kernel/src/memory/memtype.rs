//! PDX-008M: physical memory-type registry (active cache-alias enforcement).
//!
//! Invariant: at any instant every physical page has at most one memory type
//! across all of its virtual mappings. RAM (every `RegionKind::is_ram`
//! region) is implicitly reserved write-back: the direct map maps it WB. Any
//! non-WB mapping (MMIO, VGA) must first reserve its physical range here
//! with its type; a reservation that overlaps RAM or an existing
//! reservation of a different type is refused. Reservations of the same
//! range and type are reference-counted. `vm::map_page` only creates WB
//! mappings and refuses pages held non-WB here.
//!
//! Lock level `MemTypes` (after `MmioWindow`, before `PageTables` and
//! `Frames`; it reads the RAM map under the frame lock).

use super::vm::MemoryType;
use crate::sync::{LockLevel, OrderedLock};

const CAPACITY: usize = 64;

#[derive(Clone, Copy)]
struct Reservation {
    start: u64,
    end: u64,
    kind: MemoryType,
    refs: u32,
}

const NONE: Reservation = Reservation {
    start: 0,
    end: 0,
    kind: MemoryType::WriteBack,
    refs: 0,
};

static REGISTRY: OrderedLock<[Reservation; CAPACITY]> =
    OrderedLock::new(LockLevel::MemTypes, [NONE; CAPACITY]);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MemTypeError {
    /// Empty or overflowing range, or not page-aligned.
    BadRange,
    /// The range contains RAM (implicitly write-back).
    ConflictsWithRam,
    /// An overlapping reservation has a different memory type.
    Conflict(MemoryType),
    /// The registry is full.
    Full,
    /// Release of a range that was not reserved with that type.
    NotReserved,
}

fn check_range(start: u64, len: u64) -> Result<u64, MemTypeError> {
    let end = start.checked_add(len).ok_or(MemTypeError::BadRange)?;
    if len == 0 || !start.is_multiple_of(4096) || !end.is_multiple_of(4096) {
        return Err(MemTypeError::BadRange);
    }
    Ok(end)
}

/// Reserve `[start, start + len)` (page-aligned) as `kind`.
pub fn reserve(start: u64, len: u64, kind: MemoryType) -> Result<(), MemTypeError> {
    let end = check_range(start, len)?;
    let mut registry = REGISTRY.lock();
    if kind != MemoryType::WriteBack && super::is_ram(start, len) {
        return Err(MemTypeError::ConflictsWithRam);
    }
    for entry in registry.iter().filter(|entry| entry.refs > 0) {
        if entry.start < end && start < entry.end && entry.kind != kind {
            return Err(MemTypeError::Conflict(entry.kind));
        }
    }
    if let Some(entry) = registry
        .iter_mut()
        .find(|entry| entry.refs > 0 && entry.start == start && entry.end == end)
    {
        entry.refs += 1;
        return Ok(());
    }
    let slot = registry
        .iter_mut()
        .find(|entry| entry.refs == 0)
        .ok_or(MemTypeError::Full)?;
    *slot = Reservation {
        start,
        end,
        kind,
        refs: 1,
    };
    Ok(())
}

/// Drop one reference to a reservation made by [`reserve`].
pub fn release(start: u64, len: u64, kind: MemoryType) -> Result<(), MemTypeError> {
    let end = check_range(start, len)?;
    let mut registry = REGISTRY.lock();
    let entry = registry
        .iter_mut()
        .find(|entry| {
            entry.refs > 0 && entry.start == start && entry.end == end && entry.kind == kind
        })
        .ok_or(MemTypeError::NotReserved)?;
    entry.refs -= 1;
    Ok(())
}

/// True when mapping `[phys, phys + len)` as `kind` would give some page a
/// second memory type.
pub fn conflicts(phys: u64, len: u64, kind: MemoryType) -> bool {
    let Some(end) = phys.checked_add(len) else {
        return true;
    };
    let registry = REGISTRY.lock();
    let reserved_other = registry
        .iter()
        .any(|entry| entry.refs > 0 && entry.start < end && phys < entry.end && entry.kind != kind);
    drop(registry);
    reserved_other || (kind != MemoryType::WriteBack && super::is_ram(phys, len))
}

/// The type the registry assigns to page `phys`: Some(WB) for RAM, the
/// reserved type for a reserved page, None for anything else.
pub fn type_of(phys: u64) -> Option<MemoryType> {
    let registry = REGISTRY.lock();
    if let Some(entry) = registry
        .iter()
        .find(|entry| entry.refs > 0 && entry.start <= phys && phys < entry.end)
    {
        return Some(entry.kind);
    }
    drop(registry);
    super::is_ram(phys, 1).then_some(MemoryType::WriteBack)
}

/// Live reservations (for tests and reports).
pub fn live() -> usize {
    REGISTRY
        .lock()
        .iter()
        .filter(|entry| entry.refs > 0)
        .count()
}
