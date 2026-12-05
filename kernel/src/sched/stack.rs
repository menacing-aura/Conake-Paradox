//! Kernel thread stacks with unmapped guard pages.
//!
//! Each stack owns one 32 KiB slot of the kernel-stack region: the lower
//! 16 KiB is never mapped (guard) and the upper 16 KiB is backed by four
//! frames mapped RW, NX, supervisor-only. Overflowing a stack therefore
//! faults on the guard instead of silently corrupting a neighbour.

use crate::memory::{
    self,
    frame::PhysFrame,
    vm::{self, MapError, MapMode, PageFlags, Translation, PAGE_SIZE},
};
use crate::sync::IrqLock;

pub const REGION_START: u64 = 0xffff_e000_0000_0000;
pub const SLOT_SIZE: u64 = 32 * 1024;
pub const GUARD_SIZE: u64 = 16 * 1024;
pub const STACK_SIZE: u64 = SLOT_SIZE - GUARD_SIZE;
pub const MAX_STACKS: usize = 64;
const PAGES: usize = (STACK_SIZE / PAGE_SIZE) as usize;

static SLOTS: IrqLock<u64> = IrqLock::new(0);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StackError {
    NoSlot,
    OutOfFrames,
    Map(MapError),
}

pub struct KernelStack {
    slot: usize,
}

impl KernelStack {
    pub fn new() -> Result<Self, StackError> {
        let slot = {
            let mut used = SLOTS.lock();
            let slot = (!*used).trailing_zeros() as usize;
            if slot >= MAX_STACKS {
                return Err(StackError::NoSlot);
            }
            *used |= 1 << slot;
            slot
        };
        let stack = Self { slot };
        for page in 0..PAGES {
            let virt = stack.bottom() + page as u64 * PAGE_SIZE;
            let Some(frame) = memory::allocate_frame() else {
                return Err(StackError::OutOfFrames); // Drop unmaps what exists.
            };
            if let Err(error) =
                vm::map_page(virt, frame, PageFlags::WRITABLE, MapMode::FailIfMapped)
            {
                let _ = memory::free_frame(frame);
                return Err(StackError::Map(error));
            }
            // SAFETY: the page was just mapped writable and is owned here.
            unsafe { core::ptr::write_bytes(virt as *mut u8, 0, PAGE_SIZE as usize) };
        }
        Ok(stack)
    }

    fn slot_base(&self) -> u64 {
        REGION_START + self.slot as u64 * SLOT_SIZE
    }

    /// Lowest mapped address (the guard ends here).
    pub fn bottom(&self) -> u64 {
        self.slot_base() + GUARD_SIZE
    }

    /// One past the highest mapped byte; 16-byte aligned.
    pub fn top(&self) -> u64 {
        self.slot_base() + SLOT_SIZE
    }

    pub fn guard(&self) -> (u64, u64) {
        (self.slot_base(), self.bottom())
    }
}

impl Drop for KernelStack {
    fn drop(&mut self) {
        for page in 0..PAGES {
            let virt = self.bottom() + page as u64 * PAGE_SIZE;
            if let Translation::Mapped { .. } = vm::translate(virt) {
                match vm::unmap_page(virt) {
                    Ok(frame) => free(frame),
                    Err(error) => panic!("kernel stack unmap {virt:#x} failed: {error:?}"),
                }
            }
        }
        *SLOTS.lock() &= !(1 << self.slot);
    }
}

fn free(frame: PhysFrame) {
    if let Err(error) = memory::free_frame(frame) {
        panic!(
            "kernel stack frame {:#x} free failed: {error:?}",
            frame.start()
        );
    }
}
