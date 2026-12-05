//! Embedded userspace program registry and the PXI1 image format (PDX-008).
//!
//! There is no storage yet, so kernel/build.rs compiles ../user and embeds
//! each program as a PXI1 image: a small internal description of the code and
//! data segments, entry point and stack requirement. This is deliberately not
//! a public executable format; PDX-011 replaces it with a real loader.
//!
//! Layout (little endian):
//!   header  magic "PXI1" | u32 segments | u64 entry | u32 stack_pages | u32 0
//!   segment u64 vaddr | u64 mem_size | u32 file_offset | u32 file_size | u32 flags | u32 0
//!   then the segment file bytes.

use alloc::vec::Vec;

use paradox_abi::{image as pxi, layout};

use crate::memory::vm::PAGE_SIZE;

mod generated {
    include!(concat!(env!("OUT_DIR"), "/programs.rs"));
}

pub(crate) use generated::BUILD_ID;

/// Registry lookup: the static name and image of program `name`.
pub(crate) fn find(name: &[u8]) -> Option<(&'static str, &'static [u8])> {
    generated::PROGRAMS
        .iter()
        .find(|(program, _)| program.as_bytes() == name)
        .copied()
}

pub(crate) fn names() -> impl Iterator<Item = &'static str> {
    generated::PROGRAMS.iter().map(|(name, _)| *name)
}

pub(crate) struct Segment<'a> {
    pub(crate) vaddr: u64,
    pub(crate) mem_size: u64,
    pub(crate) bytes: &'a [u8],
    pub(crate) writable: bool,
    pub(crate) executable: bool,
}

pub(crate) struct Image<'a> {
    pub(crate) entry: u64,
    pub(crate) stack_pages: u64,
    pub(crate) segments: Vec<Segment<'a>>,
}

#[derive(Debug)]
pub(crate) struct InvalidImage(pub(crate) &'static str);

fn read_u32(bytes: &[u8], at: usize) -> Result<u32, InvalidImage> {
    let field = bytes.get(at..at + 4).ok_or(InvalidImage("truncated"))?;
    Ok(u32::from_le_bytes([field[0], field[1], field[2], field[3]]))
}

fn read_u64(bytes: &[u8], at: usize) -> Result<u64, InvalidImage> {
    Ok(u64::from(read_u32(bytes, at)?) | u64::from(read_u32(bytes, at + 4)?) << 32)
}

/// Validate everything the loader relies on; reject rather than trust.
pub(crate) fn parse(bytes: &[u8]) -> Result<Image<'_>, InvalidImage> {
    if bytes.get(..4) != Some(&pxi::MAGIC[..]) {
        return Err(InvalidImage("bad magic"));
    }
    let count = read_u32(bytes, 4)? as usize;
    let entry = read_u64(bytes, 8)?;
    let stack_pages = u64::from(read_u32(bytes, 16)?);
    if count == 0 || count > pxi::MAX_SEGMENTS {
        return Err(InvalidImage("segment count"));
    }
    if stack_pages == 0 || stack_pages > 64 {
        return Err(InvalidImage("stack size"));
    }
    let mut segments: Vec<Segment<'_>> = Vec::with_capacity(count);
    let mut previous_end = layout::IMAGE_BASE;
    for index in 0..count {
        let at = pxi::HEADER_BYTES + index * pxi::SEGMENT_BYTES;
        let vaddr = read_u64(bytes, at)?;
        let mem_size = read_u64(bytes, at + 8)?;
        let offset = read_u32(bytes, at + 16)? as usize;
        let file_size = read_u32(bytes, at + 20)? as usize;
        let flags = read_u32(bytes, at + 24)?;
        let end = vaddr
            .checked_add(mem_size)
            .ok_or(InvalidImage("overflow"))?;
        if !vaddr.is_multiple_of(PAGE_SIZE) || vaddr < previous_end || end > layout::IMAGE_END {
            return Err(InvalidImage("segment range"));
        }
        if file_size as u64 > mem_size || mem_size == 0 {
            return Err(InvalidImage("segment size"));
        }
        let writable = flags & pxi::FLAG_WRITE != 0;
        let executable = flags & pxi::FLAG_EXEC != 0;
        if writable && executable {
            return Err(InvalidImage("writable and executable"));
        }
        let data = offset
            .checked_add(file_size)
            .and_then(|stop| bytes.get(offset..stop))
            .ok_or(InvalidImage("segment data"))?;
        previous_end = end.next_multiple_of(PAGE_SIZE);
        segments.push(Segment {
            vaddr,
            mem_size,
            bytes: data,
            writable,
            executable,
        });
    }
    if !segments
        .iter()
        .any(|s| s.executable && (s.vaddr..s.vaddr + s.mem_size).contains(&entry))
    {
        return Err(InvalidImage("entry outside code"));
    }
    Ok(Image {
        entry,
        stack_pages,
        segments,
    })
}
