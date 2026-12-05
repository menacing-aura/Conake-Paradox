//! Processes own address spaces. The scheduler runs threads that may share a
//! process through an Arc.

pub(crate) mod demo;

use alloc::sync::Arc;
use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::paging::{self, UserAddressSpace, UserPage};
use crate::memory::{
    self,
    vm::{MapError, PageFlags, Translation, PAGE_SIZE},
};

pub(crate) const CODE_BASE: u64 = 0x0000_0080_0000_0000;
pub(crate) const DATA_BASE: u64 = CODE_BASE + PAGE_SIZE;
pub(crate) const GUARD_BASE: u64 = DATA_BASE + PAGE_SIZE;
pub(crate) const STACK_BASE: u64 = GUARD_BASE + PAGE_SIZE;
pub(crate) const STACK_TOP: u64 = STACK_BASE + PAGE_SIZE;

static NEXT_PID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub(crate) enum CreateError {
    InvalidImage,
    NoPid,
    Mapping(MapError),
}

impl fmt::Display for CreateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidImage => formatter.write_str("invalid process image size"),
            Self::NoPid => formatter.write_str("process IDs exhausted"),
            Self::Mapping(error) => write!(formatter, "process mapping failed: {error:?}"),
        }
    }
}

#[derive(Debug)]
pub(crate) enum UserMemoryError {
    InvalidRange,
    Unmapped,
    SupervisorPage,
}

pub(crate) struct Process {
    id: u64,
    address_space: UserAddressSpace,
}

impl Process {
    /// Construct a process with the initial fixed-layout image. All code,
    /// data and stack frames are private. No thread can run it until it is
    /// separately published to the scheduler.
    pub(crate) fn create(code: &[u8], data: &[u8]) -> Result<Arc<Self>, CreateError> {
        if code.is_empty() || code.len() > PAGE_SIZE as usize || data.len() > PAGE_SIZE as usize {
            return Err(CreateError::InvalidImage);
        }
        let address_space = UserAddressSpace::new(&[
            UserPage {
                address: CODE_BASE,
                contents: code,
                executable: true,
            },
            UserPage {
                address: DATA_BASE,
                contents: data,
                executable: false,
            },
            UserPage {
                address: STACK_BASE,
                contents: &[],
                executable: false,
            },
        ])
        .map_err(CreateError::Mapping)?;
        let id = NEXT_PID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| CreateError::NoPid)?;
        Ok(Arc::new(Self { id, address_space }))
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn root(&self) -> u64 {
        self.address_space.root_phys()
    }

    pub(crate) fn translate(&self, address: u64) -> Translation {
        self.address_space.translate(address)
    }

    pub(crate) fn data_phys(&self) -> Option<u64> {
        match self.translate(DATA_BASE) {
            Translation::Mapped { phys, .. } => Some(phys),
            _ => None,
        }
    }

    /// Copy from a process on the kernel CR3. Check all required pages before
    /// reading anything, then use their physical-window aliases. Private user
    /// mappings are immutable after creation.
    pub(crate) fn copy_from_user(
        &self,
        address: u64,
        destination: &mut [u8],
    ) -> Result<(), UserMemoryError> {
        let end = address
            .checked_add(destination.len() as u64)
            .ok_or(UserMemoryError::InvalidRange)?;
        if !paging::is_canonical(address)
            || !(DATA_BASE..STACK_TOP).contains(&address)
            || end > STACK_TOP
        {
            return Err(UserMemoryError::InvalidRange);
        }
        for (virt, len) in page_chunks(address, end) {
            self.readable_alias(virt, len)?;
        }

        let mut offset = 0;
        for (virt, len) in page_chunks(address, end) {
            let source = self.readable_alias(virt, len)?;
            // SAFETY: the requested span stays within one frame and was
            // validated as user-readable. The kernel CR3 maps that frame in
            // the physical window, and destination has room for the span.
            unsafe { source.copy_to(destination.as_mut_ptr().add(offset), len) };
            offset += len;
        }
        Ok(())
    }

    fn readable_alias(&self, address: u64, len: usize) -> Result<*const u8, UserMemoryError> {
        let Translation::Mapped { phys, flags, .. } = self.translate(address) else {
            return Err(UserMemoryError::Unmapped);
        };
        if !flags.contains(PageFlags::USER) {
            return Err(UserMemoryError::SupervisorPage);
        }
        if !flags.contains(PageFlags::WRITABLE) {
            return Err(UserMemoryError::SupervisorPage);
        }
        // Present user pages have read access on the reference x86_64 paging
        // model. USER here is the effective permission across every level.
        memory::phys_to_virt(phys, len as u64)
            .map(|pointer| pointer.cast_const())
            .ok_or(UserMemoryError::Unmapped)
    }
}

fn page_chunks(start: u64, end: u64) -> impl Iterator<Item = (u64, usize)> {
    let mut cursor = start;
    core::iter::from_fn(move || {
        if cursor == end {
            return None;
        }
        let address = cursor;
        let len = (PAGE_SIZE - address % PAGE_SIZE).min(end - address);
        cursor += len;
        Some((address, len as usize))
    })
}
