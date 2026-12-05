//! x86_64 4-level page-table mechanics.
//!
//! Only this file knows the entry format. Page-table frames are reached through
//! the kernel's physical-memory window (`memory::phys_to_virt`): the bootstrap
//! identity map during early boot, then the higher-half direct map after the
//! PDX-008H kernel address-space switch (`memory::kspace`).

use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::AtomicU64;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::memory;
use crate::memory::frame::PhysFrame;
use crate::memory::vm::{
    MapError, MapMode, PageFlags, PageSize, Translation, UnmapError, PAGE_SIZE,
};

const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const WRITE_THROUGH: u64 = 1 << 3;
const NO_CACHE: u64 = 1 << 4;
const HUGE: u64 = 1 << 7;
const GLOBAL: u64 = 1 << 8;
const NO_EXECUTE: u64 = 1 << 63;
const ADDRESS_MASK: u64 = 0x000f_ffff_ffff_f000;
const ENTRIES: usize = 512;

const EFER_MSR: u32 = 0xc000_0080;
const EFER_NXE: u64 = 1 << 11;
const CR0_WP: u64 = 1 << 16;

static NX_ENABLED: AtomicBool = AtomicBool::new(false);
static KERNEL_ROOT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug)]
pub struct PagingFeatures {
    pub no_execute: bool,
    pub write_protect: bool,
}

/// Enable EFER.NXE (when the CPU supports NX) and CR0.WP so that read-only
/// mappings also bind ring 0. Called once before any mapping is created.
///
/// # Safety
/// Bootstrap CPU, during early init. The bootstrap map sets no NX bits and
/// maps everything writable, so enabling both is behavior-preserving.
pub unsafe fn init() -> PagingFeatures {
    KERNEL_ROOT.store(active_root(), Ordering::Relaxed);
    let (_, _, _, edx) = super::cpuid(0x8000_0001);
    let no_execute = edx & (1 << 20) != 0;
    unsafe {
        if no_execute {
            let efer = rdmsr(EFER_MSR);
            wrmsr(EFER_MSR, efer | EFER_NXE);
            NX_ENABLED.store(true, Ordering::Relaxed);
        }
        let cr0: u64;
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        asm!("mov cr0, {}", in(reg) cr0 | CR0_WP, options(nostack, preserves_flags));
    }
    PagingFeatures {
        no_execute,
        write_protect: true,
    }
}

unsafe fn rdmsr(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    unsafe {
        asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags))
    };
    (u64::from(high) << 32) | u64::from(low)
}

unsafe fn wrmsr(msr: u32, value: u64) {
    unsafe {
        asm!("wrmsr", in("ecx") msr, in("eax") value as u32, in("edx") (value >> 32) as u32, options(nostack, preserves_flags))
    };
}

/// Canonical 48-bit address: bits 63..47 all equal.
pub fn is_canonical(virt: u64) -> bool {
    let upper = virt >> 47;
    upper == 0 || upper == 0x1ffff
}

fn active_root() -> u64 {
    let cr3: u64;
    // SAFETY: reading CR3 has no side effects.
    unsafe { asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags)) };
    cr3 & ADDRESS_MASK
}

/// PDX-008H: a zeroed page-table frame for building the kernel root.
pub(crate) fn new_table() -> Option<u64> {
    let frame = memory::allocate_page_table_frame()?;
    let pointer = table(frame.start());
    // SAFETY: fresh frame inside the physical window.
    unsafe { pointer.write_bytes(0, ENTRIES) };
    Some(frame.start())
}

/// PDX-008H: install a 4 KiB leaf in an unpublished root.
///
/// # Safety
/// `root` is not active and has no other writers.
pub(crate) unsafe fn map_4k_into(
    root: u64,
    virt: u64,
    phys: u64,
    flags: PageFlags,
) -> Result<(), MapError> {
    let frame = PhysFrame::from_start(phys).ok_or(MapError::Misaligned)?;
    unsafe {
        map_in(
            root,
            virt,
            frame,
            flags,
            MapMode::FailIfMapped,
            memory::allocate_page_table_frame,
        )
    }
}

/// PDX-008H: install a 2 MiB leaf in an unpublished root (direct map).
///
/// # Safety
/// As for [`map_4k_into`]; `virt` and `phys` are 2 MiB aligned.
pub(crate) unsafe fn map_2m_into(
    root: u64,
    virt: u64,
    phys: u64,
    flags: PageFlags,
) -> Result<(), MapError> {
    const SIZE: u64 = 2 << 20;
    if !virt.is_multiple_of(SIZE) || !phys.is_multiple_of(SIZE) {
        return Err(MapError::Misaligned);
    }
    let bits = leaf_bits(flags)? | HUGE;
    let [i4, i3, i2, _] = indices(virt);
    let mut allocate = memory::allocate_page_table_frame;
    unsafe {
        let p3 = next_table(table(root).add(i4), false, &mut allocate)?;
        let p2 = next_table(table(p3).add(i3), false, &mut allocate)?;
        let entry = table(p2).add(i2);
        if entry.read_volatile() & PRESENT != 0 {
            return Err(MapError::AlreadyMapped);
        }
        entry.write_volatile(phys | bits);
    }
    Ok(())
}

/// Raw P4 entry `index` of `root`.
pub(crate) fn p4_entry(root: u64, index: usize) -> u64 {
    // SAFETY: index < 512 within a valid table.
    unsafe { table(root).add(index).read_volatile() }
}

/// Copy P4 entry `index` (a whole shared subtree) from `from` into `to`.
///
/// # Safety
/// `to` is unpublished; the subtree stays valid for both roots.
pub(crate) unsafe fn copy_p4_entry(from: u64, to: u64, index: usize) {
    unsafe { table(to).add(index).write_volatile(p4_entry(from, index)) };
}

/// Load `root` as the kernel address space (PDX-008H switch). The caller
/// must move the physical window to the new root's direct map before any
/// other page-table access.
///
/// # Safety
/// Interrupts disabled; `root` maps the running code, stack, GDT/IDT/TSS.
pub(crate) unsafe fn activate_kernel_root(root: u64) {
    switch_root(root);
    KERNEL_ROOT.store(root, Ordering::Relaxed);
}

/// Count the leaves under P4 entry `index` of `root`:
/// (4 KiB leaves, huge leaves, leaves or tables with USER set).
pub(crate) fn audit_p4_slot(root: u64, index: usize) -> (usize, usize, usize) {
    let (mut small, mut huge, mut user) = (0, 0, 0);
    let entry = p4_entry(root, index);
    if entry & PRESENT == 0 {
        return (0, 0, 0);
    }
    user += usize::from(entry & USER != 0);
    let p3 = entry & ADDRESS_MASK;
    for i3 in 0..ENTRIES {
        // SAFETY: valid tables reached through the physical window.
        let e3 = unsafe { table(p3).add(i3).read_volatile() };
        if e3 & PRESENT == 0 {
            continue;
        }
        user += usize::from(e3 & USER != 0);
        if e3 & HUGE != 0 {
            huge += 1;
            continue;
        }
        for i2 in 0..ENTRIES {
            let e2 = unsafe { table(e3 & ADDRESS_MASK).add(i2).read_volatile() };
            if e2 & PRESENT == 0 {
                continue;
            }
            user += usize::from(e2 & USER != 0);
            if e2 & HUGE != 0 {
                huge += 1;
                continue;
            }
            for i1 in 0..ENTRIES {
                let e1 = unsafe { table(e2 & ADDRESS_MASK).add(i1).read_volatile() };
                if e1 & PRESENT != 0 {
                    small += 1;
                    user += usize::from(e1 & USER != 0);
                }
            }
        }
    }
    (small, huge, user)
}

/// Physical address of the active top-level table (for diagnostics).
pub fn active_root_phys() -> u64 {
    active_root()
}

pub fn kernel_root_phys() -> u64 {
    KERNEL_ROOT.load(Ordering::Relaxed)
}

/// Switch the active address space. `root` is a P4 physical address.
pub fn switch_root(root: u64) {
    // SAFETY: all roots published here contain valid supervisor mappings,
    // and CR3 is switched only with interrupts disabled.
    unsafe {
        asm!(
            "mov cr3, {}",
            in(reg) root,
            options(nostack, preserves_flags)
        );
    }
}

fn invalidate(virt: u64) {
    // SAFETY: INVLPG only drops cached translations for `virt`.
    unsafe { asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags)) };
}

/// Pointer to the page table at physical `phys`, via the physical window.
fn table(phys: u64) -> *mut u64 {
    match crate::memory::phys_to_virt(phys, 4096) {
        Some(pointer) => pointer.cast(),
        // Every table we follow was created inside the window or by boot.s.
        None => panic!("page table {phys:#x} outside the physical window"),
    }
}

fn indices(virt: u64) -> [usize; 4] {
    [
        ((virt >> 39) & 0x1ff) as usize,
        ((virt >> 30) & 0x1ff) as usize,
        ((virt >> 21) & 0x1ff) as usize,
        ((virt >> 12) & 0x1ff) as usize,
    ]
}

fn decode(flags_and: u64, nx_any: bool) -> PageFlags {
    let mut flags = PageFlags::READ_ONLY;
    if flags_and & WRITABLE != 0 {
        flags = flags | PageFlags::WRITABLE;
    }
    if flags_and & USER != 0 {
        flags = flags | PageFlags::USER;
    }
    if !nx_any {
        flags = flags | PageFlags::EXECUTABLE;
    }
    flags
}

/// Walk the tables. Effective W and U are the AND across levels; NX is the OR.
pub fn translate(virt: u64) -> Translation {
    translate_from(active_root(), virt)
}

fn translate_from(root: u64, virt: u64) -> Translation {
    let mut table_phys = root;
    let mut and_bits = WRITABLE | USER;
    let mut nx_any = false;
    let nx = NX_ENABLED.load(Ordering::Relaxed);
    for (level, index) in indices(virt).into_iter().enumerate() {
        // SAFETY: `table` returns a valid 512-entry table; index < 512.
        let entry = unsafe { table(table_phys).add(index).read_volatile() };
        if entry & PRESENT == 0 {
            return Translation::NotMapped;
        }
        and_bits &= entry;
        nx_any |= nx && entry & NO_EXECUTE != 0;
        let size = match level {
            1 if entry & HUGE != 0 => Some(PageSize::Size1G),
            2 if entry & HUGE != 0 => Some(PageSize::Size2M),
            3 => Some(PageSize::Size4K),
            _ => None,
        };
        if let Some(size) = size {
            let offset = virt & (size.bytes() - 1);
            let base = entry & ADDRESS_MASK & !(size.bytes() - 1);
            return Translation::Mapped {
                phys: base + offset,
                size,
                flags: decode(and_bits, nx_any),
            };
        }
        table_phys = entry & ADDRESS_MASK;
    }
    Translation::NotMapped
}

fn leaf_bits(flags: PageFlags) -> Result<u64, MapError> {
    let mut bits = PRESENT;
    if flags.contains(PageFlags::WRITABLE) {
        bits |= WRITABLE;
    }
    if flags.contains(PageFlags::USER) {
        bits |= USER;
    }
    if flags.contains(PageFlags::NO_CACHE) {
        bits |= NO_CACHE | WRITE_THROUGH;
    }
    if flags.contains(PageFlags::GLOBAL) {
        bits |= GLOBAL;
    }
    if !flags.contains(PageFlags::EXECUTABLE) {
        if !NX_ENABLED.load(Ordering::Relaxed) {
            return Err(MapError::NoExecuteUnsupported);
        }
        bits |= NO_EXECUTE;
    }
    Ok(bits)
}

/// Return the next-level table for `entry_pointer`, creating it if absent.
/// Intermediate entries are PRESENT|WRITABLE, plus USER only when a user leaf
/// needs it; NX is never set on intermediates, so the leaf decides.
unsafe fn next_table(
    entry_pointer: *mut u64,
    user: bool,
    allocate_table: &mut impl FnMut() -> Option<PhysFrame>,
) -> Result<u64, MapError> {
    let entry = unsafe { entry_pointer.read_volatile() };
    if entry & PRESENT != 0 {
        if entry & HUGE != 0 {
            return Err(MapError::HugePageConflict);
        }
        if user && entry & USER == 0 {
            unsafe { entry_pointer.write_volatile(entry | USER) };
        }
        return Ok(entry & ADDRESS_MASK);
    }
    let frame = allocate_table().ok_or(MapError::OutOfFrames)?;
    let new_table = table(frame.start());
    for index in 0..ENTRIES {
        // SAFETY: freshly allocated frame inside the physical window.
        unsafe { new_table.add(index).write_volatile(0) };
    }
    let mut bits = PRESENT | WRITABLE;
    if user {
        bits |= USER;
    }
    unsafe { entry_pointer.write_volatile(frame.start() | bits) };
    Ok(frame.start())
}

/// # Safety
/// Caller holds the page-table lock and has rejected protected ranges.
pub unsafe fn map_4k(
    virt: u64,
    frame: PhysFrame,
    flags: PageFlags,
    mode: MapMode,
) -> Result<(), MapError> {
    // SAFETY: the caller holds the page-table lock for this active root.
    unsafe {
        map_in(
            active_root(),
            virt,
            frame,
            flags,
            mode,
            memory::allocate_page_table_frame,
        )
    }?;
    // Active translations can be cached, including paging-structure entries.
    invalidate(virt);
    Ok(())
}

/// Install a leaf. The caller owns the inactive root or serializes active
/// writers, and handles invalidation for live translations.
unsafe fn map_in(
    root: u64,
    virt: u64,
    frame: PhysFrame,
    flags: PageFlags,
    mode: MapMode,
    mut allocate_table: impl FnMut() -> Option<PhysFrame>,
) -> Result<(), MapError> {
    let bits = leaf_bits(flags)?;
    let user = flags.contains(PageFlags::USER);
    let [i4, i3, i2, i1] = indices(virt);

    // Check for a conflicting leaf before allocating any intermediate table.
    match translate_from(root, virt) {
        Translation::Mapped { size, .. } if size != PageSize::Size4K => {
            return Err(MapError::HugePageConflict)
        }
        Translation::Mapped { .. } if mode == MapMode::FailIfMapped => {
            return Err(MapError::AlreadyMapped)
        }
        _ => {}
    }

    unsafe {
        let p3 = next_table(table(root).add(i4), user, &mut allocate_table)?;
        let p2 = next_table(table(p3).add(i3), user, &mut allocate_table)?;
        let p1 = next_table(table(p2).add(i2), user, &mut allocate_table)?;
        let leaf = table(p1).add(i1);
        leaf.write_volatile(frame.start() | bits);
    }
    Ok(())
}

/// One initialized page in a new process. The rest of the page is zeroed.
pub(crate) struct UserPage<'a> {
    pub(crate) address: u64,
    pub(crate) contents: &'a [u8],
    pub(crate) executable: bool,
}

struct OwnedFrame(PhysFrame);

impl OwnedFrame {
    fn new() -> Option<Self> {
        // Data frames also need to be writable through the kernel's physical
        // window when initializing the image or copying syscall arguments.
        memory::allocate_page_table_frame().map(Self)
    }
}

impl Drop for OwnedFrame {
    fn drop(&mut self) {
        memory::free_frame(self.0).expect("freeing a process-owned physical frame");
    }
}

/// Private low-half tables and user pages, with borrowed upper-half mappings.
pub(crate) struct UserAddressSpace {
    root: OwnedFrame,
    owned: Vec<OwnedFrame>,
}

impl UserAddressSpace {
    /// Construct on the kernel CR3, after kernel stack/heap top-level entries
    /// are established. No active CPU uses the new root until this returns.
    pub(crate) fn new(pages: &[UserPage<'_>]) -> Result<Self, MapError> {
        let kernel_root = active_root();
        let mut space = Self {
            root: OwnedFrame::new().ok_or(MapError::OutOfFrames)?,
            owned: Vec::new(),
        };
        let root = space.root_phys();
        // SAFETY: the new root is exclusively owned. P4 slot 1 is reserved for
        // private process mappings. Copy P4 slot 0 for the kernel identity
        // window, and slots 256+ for kernel high mappings; clear USER at every
        // shared P4 entry so ring 3 cannot reach supervisor-only mappings.
        unsafe {
            for index in 0..ENTRIES {
                let entry = if index == 0 || index >= ENTRIES / 2 {
                    table(kernel_root).add(index).read_volatile() & !USER
                } else {
                    0
                };
                table(root).add(index).write_volatile(entry);
            }
        }

        for page in pages {
            // Use private lower-half slots distinct from the kernel image.
            if !(1 << 39..1 << 47).contains(&page.address) {
                return Err(MapError::ProtectedRange);
            }
            if !page.address.is_multiple_of(PAGE_SIZE) || page.contents.len() > PAGE_SIZE as usize {
                return Err(MapError::Misaligned);
            }
            let frame = space.allocate_owned().ok_or(MapError::OutOfFrames)?;
            let destination = table(frame.start()).cast::<u8>();
            // SAFETY: this fresh frame is private and accessible by the
            // current kernel through its physical window. No user runs yet.
            unsafe {
                destination.write_bytes(0, PAGE_SIZE as usize);
                core::ptr::copy_nonoverlapping(
                    page.contents.as_ptr(),
                    destination,
                    page.contents.len(),
                );
            }
            let flags = if page.executable {
                PageFlags::EXECUTABLE
            } else {
                PageFlags::WRITABLE
            };
            space.map_owned_leaf(page.address, frame, PageFlags::USER | flags)?;
        }
        Ok(space)
    }

    fn allocate_owned(&mut self) -> Option<PhysFrame> {
        self.owned.try_reserve(1).ok()?;
        let frame = OwnedFrame::new()?;
        let physical = frame.0;
        self.owned.push(frame);
        Some(physical)
    }

    fn map_owned_leaf(
        &mut self,
        address: u64,
        frame: PhysFrame,
        flags: PageFlags,
    ) -> Result<(), MapError> {
        // SAFETY: this private, unpublished root has no concurrent writers,
        // and only lower-half entries outside shared kernel subtrees change.
        unsafe {
            map_in(
                self.root_phys(),
                address,
                frame,
                flags,
                MapMode::FailIfMapped,
                || self.allocate_owned(),
            )
        }
    }

    pub(crate) fn root_phys(&self) -> u64 {
        self.root.0.start()
    }

    /// PDX-008: map one fresh zeroed private page at `address` (P4 slot 1
    /// only) with `USER | flags`, returning its kernel physical-window alias.
    /// Used by the image loader and BRK; also valid on the active root, as
    /// new leaves need no TLB invalidation and the caller serializes access.
    pub(crate) fn map_zeroed(
        &mut self,
        address: u64,
        flags: PageFlags,
    ) -> Result<*mut u8, MapError> {
        if !(1 << 39..1 << 40).contains(&address) {
            return Err(MapError::ProtectedRange);
        }
        if !address.is_multiple_of(PAGE_SIZE) {
            return Err(MapError::Misaligned);
        }
        let frame = self.allocate_owned().ok_or(MapError::OutOfFrames)?;
        let alias = table(frame.start()).cast::<u8>();
        // SAFETY: the fresh frame is private and reachable through the
        // kernel's physical window; nothing maps it yet.
        unsafe { alias.write_bytes(0, PAGE_SIZE as usize) };
        self.map_owned_leaf(address, frame, PageFlags::USER | flags)?;
        Ok(alias)
    }

    /// Physical frames owned by this address space (pages and tables).
    pub(crate) fn owned_frames(&self) -> usize {
        self.owned.len() + 1
    }

    pub(crate) fn translate(&self, address: u64) -> Translation {
        if is_canonical(address) {
            translate_from(self.root_phys(), address)
        } else {
            Translation::NotMapped
        }
    }
}

impl Drop for UserAddressSpace {
    fn drop(&mut self) {
        assert_ne!(self.root_phys(), active_root(), "freeing the active CR3");
        // Fields free only private frames. CR3 switches flush their non-global
        // translations. Shared high-half and kernel image frames stay live.
    }
}

/// # Safety
/// Caller holds the page-table lock and has rejected protected ranges.
pub unsafe fn unmap_4k(virt: u64) -> Result<PhysFrame, UnmapError> {
    let [i4, i3, i2, i1] = indices(virt);
    let mut table_phys = active_root();
    for (level, index) in [i4, i3, i2].into_iter().enumerate() {
        let entry = unsafe { table(table_phys).add(index).read_volatile() };
        if entry & PRESENT == 0 {
            return Err(UnmapError::NotMapped);
        }
        if level > 0 && entry & HUGE != 0 {
            return Err(UnmapError::HugePageConflict);
        }
        table_phys = entry & ADDRESS_MASK;
    }
    let leaf = unsafe { table(table_phys).add(i1) };
    let entry = unsafe { leaf.read_volatile() };
    if entry & PRESENT == 0 {
        return Err(UnmapError::NotMapped);
    }
    unsafe { leaf.write_volatile(0) };
    invalidate(virt);
    // Intermediate tables are kept; reclaiming empty ones is future work.
    PhysFrame::from_start(entry & ADDRESS_MASK).ok_or(UnmapError::NotMapped)
}

/// Raw leaf entry bits for diagnostics/tests (None if no 4 KiB leaf).
pub fn leaf_entry(virt: u64) -> Option<u64> {
    let [i4, i3, i2, i1] = indices(virt);
    let mut table_phys = active_root();
    for (level, index) in [i4, i3, i2].into_iter().enumerate() {
        let entry = unsafe { table(table_phys).add(index).read_volatile() };
        if entry & PRESENT == 0 || (level > 0 && entry & HUGE != 0) {
            return None;
        }
        table_phys = entry & ADDRESS_MASK;
    }
    let entry = unsafe { table(table_phys).add(i1).read_volatile() };
    (entry & PRESENT != 0).then_some(entry)
}

pub const ENTRY_WRITABLE: u64 = WRITABLE;
pub const ENTRY_USER: u64 = USER;
pub const ENTRY_NO_EXECUTE: u64 = NO_EXECUTE;
