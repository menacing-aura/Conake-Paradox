//! Multiboot2 boot-information parser (temporary GRUB handoff).
//!
//! Reads the Multiboot2 information structure once, validates it, and converts
//! its memory map (tag type 6) into a Paradox [`RegionList`]. The rest of the
//! kernel only sees [`BootMemoryInfo`]; a future UEFI adapter fills the same
//! type from the UEFI memory map.

use crate::memory::map::{MapError, RegionKind, RegionList};

pub const BOOT_MAGIC: u32 = 0x36d7_6289;

const TAG_END: u32 = 0;
const TAG_MEMORY_MAP: u32 = 6;
/// Generous sanity bound; GRUB's structure is normally a few KiB.
const MAX_INFO_SIZE: u64 = 1 << 20;
/// Architectural maximum physical address width on x86_64 (52 bits).
/// Architectural ceiling of x86_64 physical addresses (MAXPHYADDR <= 52).
const MAX_PHYS: u64 = 1 << 52;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BootInfoError {
    BadMagic(u32),
    NullInfo,
    MisalignedInfo(u64),
    BadTotalSize(u32),
    /// The structure is not inside the physical window the kernel can read.
    Unreadable,
    BadTag {
        offset: u32,
        size: u32,
    },
    MissingEndTag,
    MissingMemoryMap,
    DuplicateMemoryMap,
    BadMemoryMapEntrySize(u32),
    Map(MapError),
}

impl From<MapError> for BootInfoError {
    fn from(error: MapError) -> Self {
        Self::Map(error)
    }
}

/// Protocol-neutral boot memory facts.
pub struct BootMemoryInfo {
    /// Firmware-reported physical ranges (may overlap; not yet normalized).
    pub firmware: RegionList,
    /// Physical range of the boot information structure itself.
    pub boot_info: (u64, u64),
    /// Raw firmware entries seen (including zero-length ones).
    pub firmware_entries: usize,
    /// PDX-008M: usable entries rejected because base + length overflows.
    pub rejected_entries: usize,
}

/// Parse the Multiboot2 handoff.
///
/// `read` maps a physical range to a readable pointer, or `None` when the
/// range is outside the memory the kernel can currently access.
pub fn parse(
    magic: u32,
    info: u64,
    read: impl Fn(u64, u64) -> Option<*const u8>,
) -> Result<BootMemoryInfo, BootInfoError> {
    if magic != BOOT_MAGIC {
        return Err(BootInfoError::BadMagic(magic));
    }
    if info == 0 {
        return Err(BootInfoError::NullInfo);
    }
    if !info.is_multiple_of(8) {
        return Err(BootInfoError::MisalignedInfo(info));
    }

    let header = read(info, 8).ok_or(BootInfoError::Unreadable)?;
    // SAFETY: `read` vouched for 8 readable bytes at `header`.
    let total_size = unsafe { header.cast::<u32>().read_unaligned() };
    if u64::from(total_size) < 16 || u64::from(total_size) > MAX_INFO_SIZE || total_size % 8 != 0 {
        return Err(BootInfoError::BadTotalSize(total_size));
    }
    let base = read(info, u64::from(total_size)).ok_or(BootInfoError::Unreadable)?;
    // SAFETY: `read` vouched for `total_size` readable bytes at `base`, and the
    // bootloader's structure is not modified while it is reserved.
    let bytes = unsafe { core::slice::from_raw_parts(base, total_size as usize) };

    let mut info_out = BootMemoryInfo {
        firmware: RegionList::new(),
        boot_info: (info, info + u64::from(total_size)),
        firmware_entries: 0,
        rejected_entries: 0,
    };
    let mut saw_memory_map = false;
    let mut offset = 8u32;
    loop {
        if offset + 8 > total_size {
            return Err(BootInfoError::MissingEndTag);
        }
        let tag_type = read_u32(bytes, offset);
        let size = read_u32(bytes, offset + 4);
        if size < 8 || u64::from(offset) + u64::from(size) > u64::from(total_size) {
            return Err(BootInfoError::BadTag { offset, size });
        }
        match tag_type {
            TAG_END => {
                if size != 8 {
                    return Err(BootInfoError::BadTag { offset, size });
                }
                break;
            }
            TAG_MEMORY_MAP => {
                if saw_memory_map {
                    return Err(BootInfoError::DuplicateMemoryMap);
                }
                saw_memory_map = true;
                parse_memory_map(bytes, offset, size, &mut info_out)?;
            }
            _ => {}
        }
        // Tags are padded to 8-byte alignment.
        offset = match offset.checked_add(size.div_ceil(8) * 8) {
            Some(next) => next,
            None => return Err(BootInfoError::BadTag { offset, size }),
        };
    }

    if !saw_memory_map {
        return Err(BootInfoError::MissingMemoryMap);
    }
    Ok(info_out)
}

fn parse_memory_map(
    bytes: &[u8],
    offset: u32,
    size: u32,
    out: &mut BootMemoryInfo,
) -> Result<(), BootInfoError> {
    if size < 16 {
        return Err(BootInfoError::BadTag { offset, size });
    }
    let entry_size = read_u32(bytes, offset + 8);
    if entry_size < 24 || !entry_size.is_multiple_of(8) {
        return Err(BootInfoError::BadMemoryMapEntrySize(entry_size));
    }
    let mut entry = offset + 16;
    while entry + entry_size <= offset + size {
        out.firmware_entries += 1;
        match firmware_region(
            read_u64(bytes, entry),
            read_u64(bytes, entry + 8),
            read_u32(bytes, entry + 16),
            crate::arch::x86_64::cpu::caps().phys_limit(),
        ) {
            Some((start, end, kind)) => out.firmware.push_firmware(start, end, kind)?,
            None => out.rejected_entries += 1,
        }
        entry += entry_size;
    }
    Ok(())
}

/// Convert one Multiboot2 memory-map entry (PDX-008M). The range is clipped
/// to the detected MAXPHYADDR limit (`phys_limit`, never above 2^52). When
/// `base + length` overflows, a usable entry is rejected (`None`: never
/// trust overflowing RAM) and any other kind is clipped to the limit (the
/// safe direction: more stays reserved).
pub fn firmware_region(
    base: u64,
    length: u64,
    kind: u32,
    phys_limit: u64,
) -> Option<(u64, u64, RegionKind)> {
    let kind = match kind {
        1 => RegionKind::Usable,
        2 => RegionKind::Reserved,
        3 => RegionKind::AcpiReclaimable,
        4 => RegionKind::AcpiNvs,
        5 => RegionKind::BadMemory,
        _ => RegionKind::Unknown,
    };
    let limit = phys_limit.min(MAX_PHYS);
    let end = match base.checked_add(length) {
        Some(end) => end,
        None if kind == RegionKind::Usable => return None,
        None => u64::MAX,
    };
    Some((base.min(limit), end.min(limit), kind))
}

fn read_u32(bytes: &[u8], offset: u32) -> u32 {
    let offset = offset as usize;
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap_or([0; 4]))
}

fn read_u64(bytes: &[u8], offset: u32) -> u64 {
    let offset = offset as usize;
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap_or([0; 8]))
}
