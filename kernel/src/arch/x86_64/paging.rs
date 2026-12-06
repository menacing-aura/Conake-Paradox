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
    MapError, MapMode, MemoryType, PageFlags, PageSize, Translation, UnmapError, PAGE_SIZE,
};

const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const WRITE_THROUGH: u64 = 1 << 3;
const NO_CACHE: u64 = 1 << 4;
const HUGE: u64 = 1 << 7;
const GLOBAL: u64 = 1 << 8;
/// PAT index bit in a 4 KiB leaf (bit 7, where large leaves keep PS).
const PAT_4K: u64 = 1 << 7;
/// PAT index bit in a 2 MiB / 1 GiB leaf.
const PAT_LARGE: u64 = 1 << 12;
const NO_EXECUTE: u64 = 1 << 63;
const ENTRIES: usize = 512;

/// PDX-008M: entry address mask for the detected MAXPHYADDR. Starts at the
/// architectural 52-bit maximum for the bootstrap tables and is narrowed by
/// `init` from CPUID 0x80000008.
static ADDRESS_MASK: AtomicU64 = AtomicU64::new(0x000f_ffff_ffff_f000);

fn address_mask() -> u64 {
    ADDRESS_MASK.load(Ordering::Relaxed)
}

/// PDX-008M PAT layout (IA32_PAT, MSR 0x277). Entries 0-3 keep the
/// power-on defaults, so every PAT=0 encoding means what it meant before
/// PAT was programmed; entry 5 becomes write-combining.
///
/// | index (PAT,PCD,PWT) | type | used for |
/// |---|---|---|
/// | 0 (0,0,0) | WB  | RAM, kernel image, direct map |
/// | 1 (0,0,1) | WT  | `MemoryType::WriteThrough` |
/// | 2 (0,1,0) | UC- | unused |
/// | 3 (0,1,1) | UC  | `MemoryType::Uncached` (MMIO, VGA) |
/// | 4 (1,0,0) | WB  | unused |
/// | 5 (1,0,1) | WC  | `MemoryType::WriteCombining` |
/// | 6 (1,1,0) | UC- | unused |
/// | 7 (1,1,1) | UC  | unused |
pub const PAT_VALUE: u64 = 0x0007_0106_0007_0406;
const PAT_MSR: u32 = 0x277;
static PAT_ENABLED: AtomicBool = AtomicBool::new(false);

const EFER_MSR: u32 = 0xc000_0080;
const EFER_NXE: u64 = 1 << 11;
const CR0_WP: u64 = 1 << 16;
const CR0_NW: u64 = 1 << 29;
const CR0_CD: u64 = 1 << 30;
const CR4_PGE: u64 = 1 << 7;

/// Flush every TLB entry, global ones included (toggle CR4.PGE when set,
/// otherwise reload CR3).
unsafe fn flush_all_tlb() {
    unsafe {
        let cr4: u64;
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        if cr4 & CR4_PGE != 0 {
            asm!("mov cr4, {}", in(reg) cr4 & !CR4_PGE, options(nostack, preserves_flags));
            asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags));
        } else {
            let cr3: u64;
            asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags));
            asm!("mov cr3, {}", in(reg) cr3, options(nostack, preserves_flags));
        }
    }
}

static NX_ENABLED: AtomicBool = AtomicBool::new(false);
static KERNEL_ROOT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug)]
pub struct PagingFeatures {
    pub no_execute: bool,
    pub write_protect: bool,
    pub pat: bool,
}

/// Enable EFER.NXE (when the CPU supports NX) and CR0.WP so that read-only
/// mappings also bind ring 0. Called once before any mapping is created.
///
/// # Safety
/// Bootstrap CPU, during early init. The bootstrap map sets no NX bits and
/// maps everything writable, so enabling both is behavior-preserving.
pub unsafe fn init(caps: super::cpu::CpuCaps) -> PagingFeatures {
    KERNEL_ROOT.store(active_root(), Ordering::Relaxed);
    ADDRESS_MASK.store(caps.entry_address_mask(), Ordering::Relaxed);
    let no_execute = caps.nx;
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
    // PDX-008M: program PAT with the SDM sequence for changing memory
    // types: interrupts off, CR0.CD=1 and CR0.NW=0 (no new cache fills and
    // no invalid CD=0/NW=1 state), WBINVD, write
    // IA32_PAT, WBINVD, flush the TLB (CR3 reload; global pages too by
    // toggling CR4.PGE), CR0.CD=0 and CR0.NW=0. Preserve CR0.WP and every
    // unrelated CR0 bit. Only entries 4-7 change and nothing maps with PAT=1
    // yet. Without PAT the power-on PCD/PWT meanings stay and WC requests
    // fall back to UC (`effective_type`).
    let pat = caps.pat;
    if pat {
        let interrupts = super::disable_interrupts_saved();
        unsafe {
            let cr0: u64;
            asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
            asm!(
                "mov cr0, {}",
                in(reg) (cr0 | CR0_CD) & !CR0_NW,
                options(nostack, preserves_flags)
            );
            asm!("wbinvd", options(nostack, preserves_flags));
            wrmsr(PAT_MSR, PAT_VALUE);
            asm!("wbinvd", options(nostack, preserves_flags));
            flush_all_tlb();
            let current_cr0: u64;
            asm!(
                "mov {}, cr0",
                out(reg) current_cr0,
                options(nomem, nostack, preserves_flags)
            );
            asm!(
                "mov cr0, {}",
                in(reg) current_cr0 & !(CR0_CD | CR0_NW),
                options(nostack, preserves_flags)
            );
        }
        super::restore_interrupts(interrupts);
        PAT_ENABLED.store(true, Ordering::Relaxed);
    }
    PagingFeatures {
        no_execute,
        write_protect: true,
        pat,
    }
}

/// Sample the live controls after paging and PAT initialization.
pub fn protection_status() -> (bool, bool, bool, bool) {
    let cr0: u64;
    let efer: u64;
    // SAFETY: read-only queries in long mode at CPL0. EFER exists in long mode.
    unsafe {
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        efer = rdmsr(EFER_MSR);
    }
    (
        cr0 & CR0_WP != 0,
        efer & EFER_NXE != 0,
        cr0 & CR0_CD != 0,
        cr0 & CR0_NW != 0,
    )
}

/// Current IA32_PAT value (0 when the CPU has no PAT).
pub fn pat_msr() -> u64 {
    if PAT_ENABLED.load(Ordering::Relaxed) {
        // SAFETY: PAT exists (checked at init); reading it has no effect.
        unsafe { rdmsr(PAT_MSR) }
    } else {
        0
    }
}

/// The type a request actually gets: WC needs PAT and falls back to UC
/// (the safe direction: never cached) when the CPU has none.
pub fn effective_type(kind: MemoryType) -> MemoryType {
    if kind == MemoryType::WriteCombining && !PAT_ENABLED.load(Ordering::Relaxed) {
        MemoryType::Uncached
    } else {
        kind
    }
}

/// Cache-control bits for `kind` in a leaf of `size`. The PAT index bit is
/// bit 7 (`PAT_4K`) in a 4 KiB PTE and bit 12 (`PAT_LARGE`) in a 2 MiB
/// entry, where bit 7 is PS; the two are never interchangeable.
fn type_bits_with(kind: MemoryType, size: PageSize, pat_enabled: bool) -> u64 {
    let pat = if size == PageSize::Size4K {
        PAT_4K
    } else {
        PAT_LARGE
    };
    match kind {
        MemoryType::WriteBack => 0,
        MemoryType::Uncached => NO_CACHE | WRITE_THROUGH,
        MemoryType::WriteCombining if pat_enabled => pat | WRITE_THROUGH,
        MemoryType::WriteCombining => NO_CACHE | WRITE_THROUGH, // UC fallback
    }
}

fn type_bits(kind: MemoryType, size: PageSize) -> Result<u64, MapError> {
    Ok(type_bits_with(
        kind,
        size,
        PAT_ENABLED.load(Ordering::Relaxed),
    ))
}

/// Memory type of a leaf entry of `size`, decoded through [`PAT_VALUE`].
fn decode_type(entry: u64, size: PageSize) -> MemoryType {
    let pat = if size == PageSize::Size4K {
        PAT_4K
    } else {
        PAT_LARGE
    };
    let index = (u64::from(entry & pat != 0) << 2)
        | (u64::from(entry & NO_CACHE != 0) << 1)
        | u64::from(entry & WRITE_THROUGH != 0);
    let value = if PAT_ENABLED.load(Ordering::Relaxed) {
        PAT_VALUE
    } else {
        0x0007_0406_0007_0406 // power-on default
    };
    match (value >> (index * 8)) & 0xff {
        0x06 => MemoryType::WriteBack,
        0x01 => MemoryType::WriteCombining,
        // UC (0x00), UC- (0x07), and WT (0x04), which Paradox never maps
        // (not exposed); all are reported as not write-back.
        _ => MemoryType::Uncached,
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
    cr3 & address_mask()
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
    unsafe { map_large_into(root, virt, phys, flags, PageSize::Size2M) }
}

unsafe fn map_large_into(
    root: u64,
    virt: u64,
    phys: u64,
    flags: PageFlags,
    size: PageSize,
) -> Result<(), MapError> {
    if !virt.is_multiple_of(size.bytes()) || !phys.is_multiple_of(size.bytes()) {
        return Err(MapError::Misaligned);
    }
    check_phys(phys + size.bytes() - 1)?;
    if size != PageSize::Size2M {
        // 1 GiB direct-map pages are deferred (PDX-008M amendment).
        return Err(MapError::HugePageConflict);
    }
    let bits = leaf_bits(flags, size)? | HUGE;
    let [i4, i3, i2, _] = indices(virt);
    let mut allocate = memory::allocate_page_table_frame;
    unsafe {
        let p3 = next_table(table(root).add(i4), false, &mut allocate)?;
        let entry = {
            let p2 = next_table(table(p3).add(i3), false, &mut allocate)?;
            table(p2).add(i2)
        };
        if entry.read_volatile() & PRESENT != 0 {
            return Err(MapError::AlreadyMapped);
        }
        entry.write_volatile(phys | bits);
    }
    Ok(())
}

/// Reject physical addresses beyond the detected MAXPHYADDR.
fn check_phys(last_byte: u64) -> Result<(), MapError> {
    check_phys_with_mask(last_byte, address_mask())
}

pub(crate) fn check_phys_with_mask(last_byte: u64, entry_mask: u64) -> Result<(), MapError> {
    if last_byte & !(entry_mask | 0xfff) != 0 {
        return Err(MapError::PhysicalOutOfRange);
    }
    Ok(())
}

/// PDX-008M: make sure P4 slot `index` of an unpublished root has a (possibly
/// empty) P3, so mappings created there later are visible to every process
/// root that copies the kernel half.
///
/// # Safety
/// `root` is not active and has no other writers.
pub(crate) unsafe fn reserve_p4_slot(root: u64, index: usize) -> Result<(), MapError> {
    let mut allocate = memory::allocate_page_table_frame;
    unsafe { next_table(table(root).add(index), false, &mut allocate) }.map(|_| ())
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
    let p3 = entry & address_mask();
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
            let e2 = unsafe { table(e3 & address_mask()).add(i2).read_volatile() };
            if e2 & PRESENT == 0 {
                continue;
            }
            user += usize::from(e2 & USER != 0);
            if e2 & HUGE != 0 {
                huge += 1;
                continue;
            }
            for i1 in 0..ENTRIES {
                let e1 = unsafe { table(e2 & address_mask()).add(i1).read_volatile() };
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
    // PDX-008M: CR3 must be a page-aligned root inside MAXPHYADDR.
    assert!(
        root & !address_mask() == 0,
        "CR3 root {root:#x} misaligned or beyond MAXPHYADDR"
    );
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
    super::tlb::invalidate_page(virt);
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

fn decode(flags_and: u64, nx_any: bool, kind: MemoryType) -> PageFlags {
    let mut flags = PageFlags::READ_ONLY.with_type(kind);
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
            let base = entry & address_mask() & !(size.bytes() - 1);
            return Translation::Mapped {
                phys: base + offset,
                size,
                flags: decode(and_bits, nx_any, decode_type(entry, size)),
            };
        }
        table_phys = entry & address_mask();
    }
    Translation::NotMapped
}

fn leaf_bits(flags: PageFlags, size: PageSize) -> Result<u64, MapError> {
    let mut bits = PRESENT | type_bits(flags.memory_type(), size)?;
    if flags.contains(PageFlags::WRITABLE) {
        bits |= WRITABLE;
    }
    if flags.contains(PageFlags::USER) {
        bits |= USER;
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
        return Ok(entry & address_mask());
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
    check_phys(frame.start() + PAGE_SIZE - 1)?;
    let bits = leaf_bits(flags, PageSize::Size4K)?;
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
        // SAFETY: the new root is exclusively owned. The lower half belongs to
        // the process (P4 slot 0 stays empty: PDX-008HH moved the kernel
        // image to slot 511). Copy slots 256+ for kernel high mappings; clear
        // USER at every shared P4 entry so ring 3 cannot reach them.
        unsafe {
            for index in 0..ENTRIES {
                let entry = if index >= ENTRIES / 2 {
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
    // Table physical addresses along the walk: P4, P3, P2, P1.
    let mut tables = [active_root(), 0, 0, 0];
    for (level, index) in [i4, i3, i2].into_iter().enumerate() {
        let entry = unsafe { table(tables[level]).add(index).read_volatile() };
        if entry & PRESENT == 0 {
            return Err(UnmapError::NotMapped);
        }
        if level > 0 && entry & HUGE != 0 {
            return Err(UnmapError::HugePageConflict);
        }
        tables[level + 1] = entry & address_mask();
    }
    let leaf = unsafe { table(tables[3]).add(i1) };
    let entry = unsafe { leaf.read_volatile() };
    if entry & PRESENT == 0 {
        return Err(UnmapError::NotMapped);
    }
    unsafe { leaf.write_volatile(0) };
    invalidate(virt);
    // PDX-008M: reclaim emptied intermediate tables, kernel half only.
    // P1 and P2 tables in the upper half are kernel-owned (allocated by
    // map/kspace, reached through shared P3s, never owned by a process).
    // P3 tables are never freed: every process root copies the P4 entries
    // that point at them. Lower-half tables belong to a process address
    // space, which frees them itself.
    if i4 >= ENTRIES / 2 {
        let mut gather = super::tlb::Gather::new();
        unsafe { reclaim_empty(&tables, [i2, i3], virt, &mut gather) };
        gather.finish();
    }
    PhysFrame::from_start(entry & address_mask()).ok_or(UnmapError::NotMapped)
}

static TABLES_RECLAIMED: AtomicU64 = AtomicU64::new(0);

/// Intermediate page tables returned by [`unmap_4k`] so far.
pub fn tables_reclaimed() -> u64 {
    TABLES_RECLAIMED.load(Ordering::Relaxed)
}

fn table_is_empty(phys: u64) -> bool {
    // SAFETY: a valid table reached through the physical window.
    (0..ENTRIES).all(|index| unsafe { table(phys).add(index).read_volatile() } & PRESENT == 0)
}

/// Free the P1 (and then the P2) of a just-unmapped kernel address when it
/// has no present entry left. `parents` are the entry indices in P2 and P3.
///
/// # Safety
/// Page-table lock held; `tables` is the walk of `virt` in the active root.
unsafe fn reclaim_empty(
    tables: &[u64; 4],
    parents: [usize; 2],
    virt: u64,
    gather: &mut super::tlb::Gather,
) {
    // tables[3] = P1 (entry parents[0] of tables[2] = P2),
    // tables[2] = P2 (entry parents[1] of tables[1] = P3).
    for (child, (parent, index)) in [
        (tables[3], (tables[2], parents[0])),
        (tables[2], (tables[1], parents[1])),
    ] {
        if !table_is_empty(child) {
            break;
        }
        // Unlink and queue; the frame is freed only after the flush below.
        unsafe { table(parent).add(index).write_volatile(0) };
        gather.defer_free(PhysFrame::from_start(child).expect("aligned table"));
        TABLES_RECLAIMED.fetch_add(1, Ordering::Relaxed);
    }
    if !gather.is_empty() {
        // INVLPG drops the TLB entry and the paging-structure-cache entries
        // for `virt`, the only address the unlinked P1/P2 served.
        gather.flush(virt);
    }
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
        table_phys = entry & address_mask();
    }
    let entry = unsafe { table(table_phys).add(i1).read_volatile() };
    (entry & PRESENT != 0).then_some(entry)
}

pub const ENTRY_WRITABLE: u64 = WRITABLE;
pub const ENTRY_USER: u64 = USER;
pub const ENTRY_NO_EXECUTE: u64 = NO_EXECUTE;

/// PDX-008M: one present leaf found by [`for_each_leaf`].
#[derive(Clone, Copy, Debug)]
pub struct Leaf {
    pub virt: u64,
    pub phys: u64,
    pub size: PageSize,
    /// Effective permissions (W and U ANDed, NX ORed) and memory type.
    pub flags: PageFlags,
}

fn sign_extend(virt: u64) -> u64 {
    if virt & (1 << 47) != 0 {
        virt | 0xffff_0000_0000_0000
    } else {
        virt
    }
}

/// Visit every present leaf under P4 slots `slots` of `root`.
pub fn for_each_leaf(root: u64, slots: core::ops::Range<usize>, mut visit: impl FnMut(Leaf)) {
    let nx = NX_ENABLED.load(Ordering::Relaxed);
    let mask = address_mask();
    let read = |phys: u64, index: usize| -> u64 {
        // SAFETY: valid tables reached through the physical window.
        unsafe { table(phys).add(index).read_volatile() }
    };
    for i4 in slots {
        let e4 = read(root, i4);
        if e4 & PRESENT == 0 {
            continue;
        }
        for i3 in 0..ENTRIES {
            let e3 = read(e4 & mask, i3);
            if e3 & PRESENT == 0 {
                continue;
            }
            let v3 = sign_extend(((i4 as u64) << 39) | ((i3 as u64) << 30));
            let and3 = e4 & e3;
            let nx3 = nx && (e4 | e3) & NO_EXECUTE != 0;
            if e3 & HUGE != 0 {
                visit(Leaf {
                    virt: v3,
                    phys: e3 & mask & !((1 << 30) - 1),
                    size: PageSize::Size1G,
                    flags: decode(and3, nx3, decode_type(e3, PageSize::Size1G)),
                });
                continue;
            }
            for i2 in 0..ENTRIES {
                let e2 = read(e3 & mask, i2);
                if e2 & PRESENT == 0 {
                    continue;
                }
                let v2 = v3 | ((i2 as u64) << 21);
                let and2 = and3 & e2;
                let nx2 = nx3 || (nx && e2 & NO_EXECUTE != 0);
                if e2 & HUGE != 0 {
                    visit(Leaf {
                        virt: v2,
                        phys: e2 & mask & !((2 << 20) - 1),
                        size: PageSize::Size2M,
                        flags: decode(and2, nx2, decode_type(e2, PageSize::Size2M)),
                    });
                    continue;
                }
                for i1 in 0..ENTRIES {
                    let e1 = read(e2 & mask, i1);
                    if e1 & PRESENT == 0 {
                        continue;
                    }
                    visit(Leaf {
                        virt: v2 | ((i1 as u64) << 12),
                        phys: e1 & mask,
                        size: PageSize::Size4K,
                        flags: decode(
                            and2 & e1,
                            nx2 || (nx && e1 & NO_EXECUTE != 0),
                            decode_type(e1, PageSize::Size4K),
                        ),
                    });
                }
            }
        }
    }
}

/// Count the intermediate tables (P3/P2/P1) under `slots` of `root`.
pub fn count_tables(root: u64, slots: core::ops::Range<usize>) -> usize {
    let mask = address_mask();
    let read = |phys: u64, index: usize| -> u64 {
        // SAFETY: valid tables reached through the physical window.
        unsafe { table(phys).add(index).read_volatile() }
    };
    let mut count = 0;
    for i4 in slots {
        let e4 = read(root, i4);
        if e4 & PRESENT == 0 {
            continue;
        }
        count += 1;
        for i3 in 0..ENTRIES {
            let e3 = read(e4 & mask, i3);
            if e3 & PRESENT == 0 || e3 & HUGE != 0 {
                continue;
            }
            count += 1;
            for i2 in 0..ENTRIES {
                let e2 = read(e3 & mask, i2);
                if e2 & PRESENT != 0 && e2 & HUGE == 0 {
                    count += 1;
                }
            }
        }
    }
    count
}

/// Raw cache-control bits a leaf of `size` would get for `kind`, with or
/// without PAT (PDX-008M self-test of the encoding and the fallback).
pub fn encode_type_for_test(kind: MemoryType, size: PageSize, pat_enabled: bool) -> u64 {
    type_bits_with(kind, size, pat_enabled)
}

/// Decode raw cache-control bits back to a memory type (self-test).
pub fn decode_type_for_test(bits: u64, size: PageSize) -> MemoryType {
    decode_type(bits, size)
}
