//! Processes own address spaces, handle tables and exit status. The
//! scheduler runs threads that may share a process through an Arc.
//!
//! PDX-007 introduced the fixed-layout demo processes (`Process::create`).
//! PDX-008 adds processes loaded from the embedded program registry, a
//! process table with parent/child relationships, exit/crash/kill outcomes,
//! WAIT, resource release, BRK heaps, handles and resource limits.

pub(crate) mod demo;
pub(crate) mod handle;
pub(crate) mod image;
pub(crate) mod pipe;

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

use paradox_abi::{errno, exit_kind, layout, limits, privilege, proc_state, ExitInfo, ProcInfo};

use crate::arch::x86_64::paging::{self, UserAddressSpace, UserPage};
use crate::memory::{
    self,
    vm::{MapError, PageFlags, Translation, PAGE_SIZE},
};
use crate::sched::{self, wait::WaitQueue};
use crate::sync::IrqLock;
use handle::{Handle, HandleTable};

pub(crate) const CODE_BASE: u64 = 0x0000_0080_0000_0000;
pub(crate) const DATA_BASE: u64 = CODE_BASE + PAGE_SIZE;
pub(crate) const GUARD_BASE: u64 = DATA_BASE + PAGE_SIZE;
pub(crate) const STACK_BASE: u64 = GUARD_BASE + PAGE_SIZE;
pub(crate) const STACK_TOP: u64 = STACK_BASE + PAGE_SIZE;

/// PID 1 is reserved for paradox-init.
pub(crate) const INIT_PID: u64 = 1;
static NEXT_PID: AtomicU64 = AtomicU64::new(2);

/// Every process, live or zombie, until its parent collects it with WAIT.
static TABLE: IrqLock<Vec<Arc<Process>>> = IrqLock::new(Vec::new());
/// Woken when any process changes state toward collection.
pub(crate) static CHILD_EXIT: WaitQueue = WaitQueue::new();
/// Pending power request for init (`u64::MAX` = none).
static POWER_REQUEST: AtomicU64 = AtomicU64::new(u64::MAX);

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

struct Life {
    live_threads: usize,
    exit: Option<ExitInfo>,
    killed: bool,
    /// Address space and handles have been freed.
    released: bool,
}

pub(crate) struct Process {
    id: u64,
    name: &'static str,
    parent: AtomicU64,
    /// Registry image (PDX-008 layout) rather than the PDX-007 fixed layout.
    image: bool,
    root: u64,
    space: IrqLock<Option<UserAddressSpace>>,
    pages: AtomicU64,
    heap_end: AtomicU64,
    privileges: u64,
    handles: IrqLock<HandleTable>,
    life: IrqLock<Life>,
    cpu_ticks: AtomicU64,
}

impl Process {
    fn new(
        id: u64,
        name: &'static str,
        parent: u64,
        image: bool,
        space: UserAddressSpace,
        privileges: u64,
        handles: HandleTable,
    ) -> Self {
        Self {
            id,
            name,
            parent: AtomicU64::new(parent),
            image,
            root: space.root_phys(),
            pages: AtomicU64::new(space.owned_frames() as u64),
            space: IrqLock::new(Some(space)),
            heap_end: AtomicU64::new(layout::HEAP_BASE),
            privileges,
            handles: IrqLock::new(handles),
            life: IrqLock::new(Life {
                live_threads: 0,
                exit: None,
                killed: false,
                released: false,
            }),
            cpu_ticks: AtomicU64::new(0),
        }
    }

    /// Construct a process with the PDX-007 fixed-layout image. All code,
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
        let process = Arc::new(Self::new(
            id,
            "pdx007-demo",
            0,
            false,
            address_space,
            0,
            HandleTable::console(),
        ));
        // Kernel-owned demo processes stay out of the process table: nobody
        // waits for them, and they are released when their thread is reaped.
        process.life.lock().live_threads = 1;
        Ok(process)
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn root(&self) -> u64 {
        self.root
    }

    pub(crate) fn privileges(&self) -> u64 {
        self.privileges
    }

    pub(crate) fn translate(&self, address: u64) -> Translation {
        match self.space.lock().as_ref() {
            Some(space) => space.translate(address),
            None => Translation::NotMapped,
        }
    }

    pub(crate) fn data_phys(&self) -> Option<u64> {
        match self.translate(DATA_BASE) {
            Translation::Mapped { phys, .. } => Some(phys),
            _ => None,
        }
    }

    /// Copy from a process on any CR3. Check all required pages before
    /// reading anything, then use their physical-window aliases.
    ///
    /// PDX-007 fixed-layout processes may only pass their data/stack pages
    /// (unchanged). Registry processes may pass any user-readable page of
    /// their private range, so string literals in read-only data work.
    pub(crate) fn copy_from_user(
        &self,
        address: u64,
        destination: &mut [u8],
    ) -> Result<(), UserMemoryError> {
        let end = self.check_range(address, destination.len())?;
        let space = self.space.lock();
        let space = space.as_ref().ok_or(UserMemoryError::Unmapped)?;
        let need_writable = !self.image;
        for (virt, len) in page_chunks(address, end) {
            user_alias(space, virt, len, need_writable)?;
        }
        let mut offset = 0;
        for (virt, len) in page_chunks(address, end) {
            let source = user_alias(space, virt, len, need_writable)?;
            // SAFETY: the span stays within one validated user frame, reached
            // through the kernel physical window; destination has room.
            unsafe { source.copy_to(destination.as_mut_ptr().add(offset), len) };
            offset += len;
        }
        Ok(())
    }

    /// Copy into user memory. Every destination page must be present, USER
    /// and WRITABLE; nothing is written unless the whole range validates.
    pub(crate) fn copy_to_user(&self, address: u64, source: &[u8]) -> Result<(), UserMemoryError> {
        let end = self.check_range(address, source.len())?;
        let space = self.space.lock();
        let space = space.as_ref().ok_or(UserMemoryError::Unmapped)?;
        for (virt, len) in page_chunks(address, end) {
            user_alias(space, virt, len, true)?;
        }
        let mut offset = 0;
        for (virt, len) in page_chunks(address, end) {
            let target = user_alias(space, virt, len, true)?.cast_mut();
            // SAFETY: validated writable user frame through the physical
            // window; the span does not cross the frame.
            unsafe { source.as_ptr().add(offset).copy_to(target, len) };
            offset += len;
        }
        Ok(())
    }

    fn check_range(&self, address: u64, len: usize) -> Result<u64, UserMemoryError> {
        let end = address
            .checked_add(len as u64)
            .ok_or(UserMemoryError::InvalidRange)?;
        let (low, high) = if self.image {
            (layout::IMAGE_BASE, layout::USER_END)
        } else {
            (DATA_BASE, STACK_TOP)
        };
        if len == 0 || !paging::is_canonical(address) || address < low || end > high {
            return Err(UserMemoryError::InvalidRange);
        }
        Ok(end)
    }

    /// BRK: grow the heap to `new_end` (0 queries). The heap never shrinks;
    /// freed memory is reused by the userspace allocator.
    pub(crate) fn brk(&self, new_end: u64) -> Result<u64, i64> {
        let current = self.heap_end.load(Ordering::Acquire);
        if new_end == 0 || new_end <= current {
            return Ok(current);
        }
        let limit = layout::HEAP_BASE + limits::MAX_HEAP_PAGES * PAGE_SIZE;
        if !self.image || new_end > limit {
            return Err(errno::ENOMEM);
        }
        let mut space = self.space.lock();
        let space = space.as_mut().ok_or(errno::ENOMEM)?;
        let mut page = current.next_multiple_of(PAGE_SIZE);
        while page < new_end {
            if space.map_zeroed(page, PageFlags::WRITABLE).is_err() {
                self.heap_end.store(page, Ordering::Release);
                self.pages
                    .store(space.owned_frames() as u64, Ordering::Relaxed);
                return Err(errno::ENOMEM);
            }
            page += PAGE_SIZE;
        }
        self.heap_end.store(new_end, Ordering::Release);
        self.pages
            .store(space.owned_frames() as u64, Ordering::Relaxed);
        Ok(new_end)
    }

    pub(crate) fn heap_bytes(&self) -> u64 {
        self.heap_end.load(Ordering::Acquire) - layout::HEAP_BASE
    }

    pub(crate) fn pages(&self) -> u64 {
        self.pages.load(Ordering::Relaxed)
    }

    pub(crate) fn handle(&self, handle: u64) -> Option<Handle> {
        self.handles.lock().get(handle)
    }

    pub(crate) fn has_free_handle(&self) -> bool {
        self.handles.lock().has_capacity()
    }

    pub(crate) fn insert_handle(&self, value: Handle) -> Result<u64, i64> {
        let result = self.handles.lock().insert(value);
        result.map_err(|(error, value)| {
            drop(value);
            error
        })
    }

    pub(crate) fn close_handle(&self, handle: u64) -> Result<(), i64> {
        let removed = self.handles.lock().take(handle);
        removed.map(drop).ok_or(errno::EBADF)
    }

    fn is_zombie(&self) -> bool {
        let life = self.life.lock();
        life.exit.is_some() && life.live_threads == 0
    }

    fn info(&self) -> ProcInfo {
        let life = self.life.lock();
        ProcInfo {
            pid: self.id,
            parent: self.parent.load(Ordering::Relaxed),
            state: if life.live_threads == 0 {
                proc_state::ZOMBIE
            } else {
                proc_state::RUNNING
            },
            threads: life.live_threads as u64,
            exit_status: life.exit.map_or(0, |exit| exit.status),
            pages: self.pages(),
            cpu_ticks: self.cpu_ticks.load(Ordering::Relaxed),
            privileges: self.privileges,
            name: paradox_abi::fill_name(self.name),
        }
    }
}

fn user_alias(
    space: &UserAddressSpace,
    address: u64,
    len: usize,
    writable: bool,
) -> Result<*const u8, UserMemoryError> {
    let Translation::Mapped { phys, flags, .. } = space.translate(address) else {
        return Err(UserMemoryError::Unmapped);
    };
    if !flags.contains(PageFlags::USER) || (writable && !flags.contains(PageFlags::WRITABLE)) {
        return Err(UserMemoryError::SupervisorPage);
    }
    // USER here is the effective permission across every paging level.
    memory::phys_to_virt(phys, len as u64)
        .map(|pointer| pointer.cast_const())
        .ok_or(UserMemoryError::Unmapped)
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

/// A request to start a registry program.
pub(crate) struct Spawn<'a> {
    pub(crate) name: &'a [u8],
    /// NUL-separated arguments after the program name.
    pub(crate) args: &'a [u8],
    pub(crate) parent: Option<&'a Arc<Process>>,
    pub(crate) handles: HandleTable,
    pub(crate) privileges: u64,
}

/// Load and start a registry program; returns its PID. The first call
/// (from the kernel, with no parent) creates PID 1.
pub(crate) fn spawn(request: Spawn<'_>) -> Result<u64, i64> {
    let (name, bytes) = image::find(request.name).ok_or(errno::ENOENT)?;
    let image = image::parse(bytes).map_err(|error| {
        sched::print_line(format_args!(
            "[paradox] spawn: {name}: invalid image: {}",
            error.0
        ));
        errno::EINVAL
    })?;
    if request.args.len() > limits::MAX_ARGS {
        return Err(errno::E2BIG);
    }
    let (parent_id, privileges) = match request.parent {
        Some(parent) => (parent.id, request.privileges & parent.privileges),
        None => (0, request.privileges & privilege::ALL),
    };
    let id = if request.parent.is_none() && !TABLE.lock().iter().any(|p| p.id == INIT_PID) {
        INIT_PID
    } else {
        NEXT_PID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| errno::EAGAIN)?
    };

    let mut space = UserAddressSpace::new(&[]).map_err(|_| errno::ENOMEM)?;
    load_image(&mut space, &image, name, request.args).map_err(|_| errno::ENOMEM)?;
    let process = Arc::new(Process::new(
        id,
        name,
        parent_id,
        true,
        space,
        privileges,
        request.handles,
    ));
    process.life.lock().live_threads = 1;
    {
        let mut table = TABLE.lock();
        if table.len() >= limits::MAX_PROCESSES {
            drop(table);
            discard(process);
            return Err(errno::EAGAIN);
        }
        table.push(process.clone());
    }
    let stack = layout::STACK_TOP - 64;
    if sched::spawn_user(name, process.clone(), image.entry, stack).is_err() {
        TABLE.lock().retain(|p| p.id != id);
        process.life.lock().live_threads = 0;
        discard(process);
        return Err(errno::EAGAIN);
    }
    sched::print_line(format_args!(
        "[paradox] spawn: {name} pid={id} parent={parent_id} pages={}",
        process.pages()
    ));
    if name == "shell" && parent_id == INIT_PID && crate::diag::last_checkpoint() == 8 {
        crate::diag::checkpoint(9, format_args!("pid {id}"));
    }
    Ok(id)
}

/// Free a process that never ran.
fn discard(process: Arc<Process>) {
    let space = process.space.lock().take();
    drop(space);
    let handles = process.handles.lock().clear();
    drop(handles);
}

fn load_image(
    space: &mut UserAddressSpace,
    image: &image::Image<'_>,
    name: &str,
    args: &[u8],
) -> Result<(), MapError> {
    for segment in &image.segments {
        let flags = if segment.executable {
            PageFlags::EXECUTABLE
        } else if segment.writable {
            PageFlags::WRITABLE
        } else {
            PageFlags::READ_ONLY
        };
        let mut offset = 0u64;
        while offset < segment.mem_size {
            let alias = space.map_zeroed(segment.vaddr + offset, flags)?;
            let start = (offset as usize).min(segment.bytes.len());
            let stop = ((offset + PAGE_SIZE) as usize).min(segment.bytes.len());
            // SAFETY: alias is a fresh private zeroed frame of PAGE_SIZE.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    segment.bytes[start..stop].as_ptr(),
                    alias,
                    stop - start,
                )
            };
            offset += PAGE_SIZE;
        }
    }
    // Read-only argument page: u64 length, then "name\0arg\0arg...".
    let alias = space.map_zeroed(layout::ARGS_BASE, PageFlags::READ_ONLY)?;
    let total = name.len() + 1 + args.len();
    // SAFETY: the page is 4096 bytes and total <= 32 + 1 + 512 + 8.
    unsafe {
        (alias as *mut u64).write_unaligned(total as u64);
        core::ptr::copy_nonoverlapping(name.as_ptr(), alias.add(8), name.len());
        core::ptr::copy_nonoverlapping(args.as_ptr(), alias.add(9 + name.len()), args.len());
    }
    // Stack below STACK_TOP; the page under it stays unmapped (guard).
    for page in 0..image.stack_pages {
        space.map_zeroed(
            layout::STACK_TOP - (page + 1) * PAGE_SIZE,
            PageFlags::WRITABLE,
        )?;
    }
    Ok(())
}

/// How a process thread ended.
#[derive(Clone, Copy)]
pub(crate) enum Outcome {
    Exited(u8),
    Crashed {
        vector: u64,
        error: u64,
        rip: u64,
        address: u64,
    },
    Killed,
}

/// End the current user thread with `outcome`. If it was the process's last
/// thread, the process becomes a zombie: handles close now, memory is
/// released once the thread is reaped, and the parent is woken.
pub(crate) fn exit_current(outcome: Outcome) -> ! {
    let Some(process) = sched::current_process() else {
        sched::exit()
    };
    let last = {
        let mut life = process.life.lock();
        if life.exit.is_none() {
            let outcome = if life.killed {
                Outcome::Killed
            } else {
                outcome
            };
            life.exit = Some(exit_info(process.id, outcome));
        }
        life.live_threads = life.live_threads.saturating_sub(1);
        life.live_threads == 0
    };
    if last {
        let handles = process.handles.lock().clear();
        drop(handles);
        let orphans_to_init = process.id != INIT_PID;
        for child in TABLE.lock().iter() {
            if child.parent.load(Ordering::Relaxed) == process.id {
                child.parent.store(
                    if orphans_to_init { INIT_PID } else { 0 },
                    Ordering::Relaxed,
                );
            }
        }
        crate::console::process_exited(process.id, process.parent.load(Ordering::Relaxed));
        if process.id == INIT_PID {
            sched::print_line(format_args!(
                "[paradox] init (PID 1) exited; no userspace remains"
            ));
        }
    }
    drop(process);
    CHILD_EXIT.wake_all();
    sched::exit()
}

fn exit_info(pid: u64, outcome: Outcome) -> ExitInfo {
    let mut info = ExitInfo {
        pid,
        error: u64::MAX,
        ..ExitInfo::default()
    };
    match outcome {
        Outcome::Exited(status) => {
            info.kind = exit_kind::EXITED;
            info.status = u64::from(status);
        }
        Outcome::Crashed {
            vector,
            error,
            rip,
            address,
        } => {
            info.kind = exit_kind::CRASHED;
            info.status = 128 + vector;
            info.vector = vector;
            info.error = error;
            info.rip = rip;
            info.address = address;
        }
        Outcome::Killed => {
            info.kind = exit_kind::KILLED;
            info.status = 128 + 9;
        }
    }
    info
}

/// Called by the scheduler after reaping a user thread (never on that
/// thread's own CR3). Releases the address space of a finished process.
pub(crate) fn thread_reaped(process: Arc<Process>, cpu_ticks: u64) {
    process.cpu_ticks.fetch_add(cpu_ticks, Ordering::Relaxed);
    let release = {
        let mut life = process.life.lock();
        let release = life.live_threads == 0 && !life.released;
        life.released |= release;
        release
    };
    if !release {
        return;
    }
    let space = process.space.lock().take();
    drop(space); // Frees every private page and page table.
    process.pages.store(0, Ordering::Relaxed);
    CHILD_EXIT.wake_all();
}

/// Kernel check at interrupt/syscall exit to ring 3.
pub(crate) fn exit_if_killed() {
    if sched::current_process().is_some() && sched::current_killed() {
        exit_current(Outcome::Killed);
    }
}

fn find(pid: u64) -> Option<Arc<Process>> {
    TABLE.lock().iter().find(|p| p.id == pid).cloned()
}

fn is_descendant(pid: u64, ancestor: u64) -> bool {
    let table = TABLE.lock();
    let mut cursor = pid;
    for _ in 0..limits::MAX_PROCESSES + 1 {
        let Some(process) = table.iter().find(|p| p.id == cursor) else {
            return false;
        };
        let parent = process.parent.load(Ordering::Relaxed);
        if parent == ancestor {
            return true;
        }
        if parent == 0 {
            return false;
        }
        cursor = parent;
    }
    false
}

/// Terminate `pid`. `by` is the requesting process, or None for the kernel
/// (Ctrl+C on the console). PID 1 cannot be killed.
pub(crate) fn kill(pid: u64, by: Option<&Process>) -> Result<(), i64> {
    if pid == INIT_PID {
        return Err(errno::EPERM);
    }
    let target = find(pid).ok_or(errno::ESRCH)?;
    if let Some(caller) = by {
        let allowed = caller.privileges & privilege::TTY_CONTROL != 0
            || is_descendant(pid, caller.id)
            || pid == caller.id;
        if !allowed {
            return Err(errno::EPERM);
        }
    }
    {
        let mut life = target.life.lock();
        if life.live_threads == 0 {
            return Ok(());
        }
        life.killed = true;
    }
    sched::kill_process_threads(pid);
    Ok(())
}

pub(crate) enum Waited {
    Child(ExitInfo),
    /// Init only: a power request (`paradox_abi::power`) is pending.
    Power(u64),
}

/// WAIT for child `pid` (0 = any). Returns the collected child's exit info.
/// Init additionally receives `Waited::Power` when a power request is pending.
pub(crate) fn wait(caller: &Arc<Process>, pid: u64, nonblocking: bool) -> Result<Waited, i64> {
    loop {
        sched::reap();
        {
            let mut table = TABLE.lock();
            let mut any_child = false;
            let mut found = None;
            for (index, process) in table.iter().enumerate() {
                if process.parent.load(Ordering::Relaxed) != caller.id
                    || (pid != 0 && process.id != pid)
                {
                    continue;
                }
                any_child = true;
                let life = process.life.lock();
                if life.released {
                    found = life.exit.map(|info| (index, info));
                    if found.is_some() {
                        break;
                    }
                }
            }
            if let Some((index, info)) = found {
                table.remove(index);
                return Ok(Waited::Child(info));
            }
            if !any_child && !(caller.id == INIT_PID && power_pending()) {
                return Err(errno::ECHILD);
            }
        }
        if caller.id == INIT_PID && power_pending() {
            return Ok(Waited::Power(
                POWER_REQUEST.swap(u64::MAX, Ordering::AcqRel),
            ));
        }
        if nonblocking {
            return Err(errno::EAGAIN);
        }
        CHILD_EXIT
            .wait_until(|| {
                (caller.id == INIT_PID && power_pending())
                    || TABLE.lock().iter().any(|p| {
                        p.parent.load(Ordering::Relaxed) == caller.id
                            && (pid == 0 || p.id == pid)
                            && p.is_zombie()
                    })
            })
            .map_err(|_| errno::EINTR)?;
    }
}

fn power_pending() -> bool {
    POWER_REQUEST.load(Ordering::Acquire) != u64::MAX
}

/// A privileged process asks init to shut down or reboot.
pub(crate) fn request_power(kind: u64) {
    POWER_REQUEST.store(kind, Ordering::Release);
    CHILD_EXIT.wake_all();
}

/// Copy up to `out.capacity()` process records.
pub(crate) fn list(out: &mut Vec<ProcInfo>) {
    for process in TABLE.lock().iter() {
        if out.len() == out.capacity() {
            break;
        }
        out.push(process.info());
    }
}

/// (process count, total user pages).
pub(crate) fn totals() -> (u64, u64) {
    let table = TABLE.lock();
    (table.len() as u64, table.iter().map(|p| p.pages()).sum())
}

/// Start PID 1 (`init`) with console handles and every privilege.
pub(crate) fn start_init() -> Result<u64, i64> {
    spawn(Spawn {
        name: b"init",
        args: &[],
        parent: None,
        handles: HandleTable::console(),
        privileges: privilege::ALL,
    })
}

/// Resolve a SpawnRequest handle source in `parent` (or inherit `own`).
pub(crate) fn child_handle(parent: &Process, source: i64, own: u64) -> Result<Option<Handle>, i64> {
    let number = if source == paradox_abi::handle::INHERIT {
        own
    } else {
        u64::try_from(source).map_err(|_| errno::EBADF)?
    };
    match parent.handle(number) {
        Some(handle) => Ok(Some(handle)),
        None if source == paradox_abi::handle::INHERIT => Ok(None),
        None => Err(errno::EBADF),
    }
}
