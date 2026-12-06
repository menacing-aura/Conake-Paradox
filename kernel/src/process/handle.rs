//! Per-process handle tables (PDX-008). Userspace names kernel objects by
//! small integers; it never sees kernel pointers. Handles today: the console
//! (input, output, error), pipe ends, and open file and directory descriptions.

use alloc::{sync::Arc, vec::Vec};

use paradox_abi::{errno, limits};

use super::pipe::PipeEnd;

#[derive(Clone)]
pub(crate) enum Handle {
    ConsoleIn,
    ConsoleOut,
    ConsoleErr,
    Pipe(PipeEnd),
    File(Arc<crate::vfs::OpenFile>),
}

pub(crate) struct HandleTable {
    slots: Vec<Option<Handle>>,
}

impl HandleTable {
    pub(crate) fn empty() -> Self {
        let mut slots = Vec::with_capacity(limits::MAX_HANDLES);
        slots.resize_with(limits::MAX_HANDLES, || None);
        Self { slots }
    }

    /// stdin/stdout/stderr on the console.
    pub(crate) fn console() -> Self {
        let mut table = Self::empty();
        table.slots[0] = Some(Handle::ConsoleIn);
        table.slots[1] = Some(Handle::ConsoleOut);
        table.slots[2] = Some(Handle::ConsoleErr);
        table
    }

    pub(crate) fn get(&self, handle: u64) -> Option<Handle> {
        self.slots.get(usize::try_from(handle).ok()?)?.clone()
    }

    pub(crate) fn set(&mut self, handle: usize, value: Option<Handle>) -> Option<Handle> {
        core::mem::replace(&mut self.slots[handle], value)
    }

    pub(crate) fn has_capacity(&self) -> bool {
        self.slots.iter().any(Option::is_none)
    }

    /// Store in the lowest free slot.
    pub(crate) fn insert(&mut self, value: Handle) -> Result<u64, (i64, Handle)> {
        match self.slots.iter().position(Option::is_none) {
            Some(index) => {
                self.slots[index] = Some(value);
                Ok(index as u64)
            }
            None => Err((errno::EMFILE, value)),
        }
    }

    /// Remove a handle; the caller drops it outside the table lock.
    pub(crate) fn take(&mut self, handle: u64) -> Option<Handle> {
        self.slots.get_mut(usize::try_from(handle).ok()?)?.take()
    }

    pub(crate) fn clear(&mut self) -> Vec<Option<Handle>> {
        core::mem::take(&mut self.slots)
    }
}
