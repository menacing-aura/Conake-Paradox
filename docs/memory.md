# Paradox memory management (PDX-004)

Status: implemented and tested in QEMU (`-machine pc`, BIOS, GRUB Multiboot2)
in debug and release. Not tested on real hardware.

## Layers

```text
boot/multiboot2.rs        protocol adapter (only place that knows Multiboot2)
        │  RegionList (raw, possibly overlapping ranges)
        ▼
memory/map.rs             MemoryMap: sorted, disjoint, merged, one RegionKind per byte
        │
        ▼
memory/frame.rs           FrameAllocator: 4 KiB frames from Usable regions only
        │
        ▼
memory/vm.rs              arch-neutral mapping API: PageFlags, map/unmap/translate
        │
        ▼
arch/x86_64/paging.rs     4-level page-table entries, CR3, INVLPG, NXE/WP
```

Public kernel interfaces (for PDX-005 heap work):

- `memory::allocate_frame() -> Option<PhysFrame>`
- `memory::free_frame(PhysFrame) -> Result<(), FreeError>`
- `memory::frame_stats()`
- `memory::vm::map_page(virt, frame, PageFlags, MapMode) -> Result<(), MapError>`
- `memory::vm::unmap_page(virt) -> Result<PhysFrame, UnmapError>`
- `memory::vm::translate(virt) -> Translation`
- `memory::phys_to_virt(phys, len)` (physical-memory window)

## Memory-map design

A boot adapter converts protocol data into raw ranges. `memory::init` adds
kernel overlays (frame-rounded outward):

| Overlay | Source |
|---|---|
| `LegacyLowMemory` 0..1 MiB | fixed PC fact (IVT/BDA/EBDA, VGA 0xA0000-0xBFFFF, ROMs) |
| `KernelImage` | linker symbols `__paradox_kernel_start/end` (includes .bss and segment padding) |
| `BootstrapPageTables` | `paradox_boot_page_tables_start/end` (boot.s) |
| `BootstrapStack` | `paradox_boot_stack_bottom/top` (boot.s) |
| `BootInfo` | Multiboot2 info structure range |

`MemoryMap::rebuild` does a boundary sweep: every elementary interval takes
the highest-priority kind of the inputs covering it, and equal neighbours are
merged. Priority (low to high): Usable < LegacyLowMemory < AcpiReclaimable <
KernelImage < BootInfo < BootstrapStack < BootstrapPageTables <
Reserved = Unknown < AcpiNvs < BadMemory. Consequences:

- Usable never wins an overlap, so malformed or overlapping firmware entries
  cannot make reserved memory allocatable.
- Addresses no entry describes (holes, MMIO) are absent and never usable.
- Unknown Multiboot2 types become `Unknown` (treated as reserved).

Multiboot2 validation: magic, non-null 8-byte-aligned info pointer, total size
16 B..1 MiB and inside the readable physical window, every tag size >= 8 and
within the structure, an end tag of size 8, exactly one memory-map tag with
entry size >= 24 and a multiple of 8. Lengths that overflow are clipped at the
detected MAXPHYADDR limit (PDX-008M; never above 2^52). Any violation returns a `BootInfoError` and the kernel
panics with a COM1 diagnostic rather than guessing. A UEFI adapter would fill
the same `RegionList`; nothing above `boot/` changes.

## Allocator design

Redesigned in PDX-008M; see "Memory + CPU platform modernization" below.
In short: per-segment bitmaps (one bit per 4 KiB frame, set = free) sized
from the discovered map, metadata carved from usable RAM, three zones
(DMA < 16 MiB, DMA32 < 4 GiB, Normal), lowest-free-frame allocation inside a
segment, Normal-first generic preference, contiguous aligned allocation.
`free` re-validates the frame against the map (`NotAllocatable`) and the
bitmap (`DoubleFree`). The allocator and page tables are guarded by
`sync::IrqLock` (spin lock that disables interrupts while held).

## Page-table design

`vm` expresses intent; `arch::x86_64::paging` encodes it:

| `PageFlags` | x86_64 PTE |
|---|---|
| (none) | present, read-only, supervisor, NX |
| `WRITABLE` | RW |
| `EXECUTABLE` | NX clear |
| `USER` | US |
| `GLOBAL` | G |
| `.with_type(MemoryType)` | PAT/PCD/PWT, see the PAT layout below (default WB) |

- Intermediate tables are created zeroed, `PRESENT|WRITABLE`, `USER` only if
  a user leaf needs it, never NX (the leaf decides).
- `translate` walks all levels and reports the effective permissions
  (W and U are ANDed across levels, NX is ORed) and the page size (4 KiB,
  2 MiB, 1 GiB).
- `map_page` refuses an existing mapping unless `MapMode::Replace` is passed,
  refuses to split a 2 MiB/1 GiB page (`HugePageConflict`), and executes
  INVLPG after every leaf change. `unmap_page` clears the PTE, INVLPGs, and
  returns the frame to the caller (it does not free it).
- `paging::init` sets EFER.NXE (when CPUID reports NX), CR0.WP and the
  PDX-008M PAT layout, and narrows the entry address mask to MAXPHYADDR.
- PDX-008M: `unmap_page` reclaims emptied P1 and P2 tables in the kernel half
  (see "Page-table ownership" below).

## Page-size strategy

The mapping API creates 4 KiB pages for fine-grained kernel mappings
(per-section permissions, stacks with guard pages, MMIO, heap growth). The
direct map uses the largest safe page (PDX-008M): 1 GiB, then 2 MiB, then
4 KiB; see "Direct map and page sizes" below.

## Kernel address space (PDX-008H, implemented)

Status: implemented and tested in QEMU (debug and release, 128 MiB, 2 GiB,
5 GiB). Not tested on real hardware.

History: the PDX-002 trampoline maps 0..1 GiB with 512 writable, executable
2 MiB identity pages (P4[0] -> P3[0] -> P2). PDX-004..008 used that window
for everything (page tables, VGA, boot info). PDX-008H retires it.

`memory::kspace::harden()` runs once, after the memory and heap self-tests
and before the scheduler, with interrupts disabled:

1. Build a fresh kernel P4 (frames from the allocator):

   | Range | P4 slot | Mapping |
   |---|---:|---|
   | `0xffffffff80100000 .. __paradox_kernel_end` | 511 | kernel image at its higher-half link address (PDX-008HH, virtual = physical + `KERNEL_VMA`), 4 KiB pages: `.boot` (Multiboot2 header + 32-bit trampoline) R+NX, `.text` R+X, `.rodata` R+NX, `.data`/`.bss` R+W+NX; the bootstrap page tables are left out |
   | `0xffff800000000000 + P` | 256 | direct map of RAM-type regions only (Usable, AcpiReclaimable, KernelImage, BootInfo, BootstrapStack, BootstrapPageTables), R+W+NX, 2 MiB pages where a whole block is RAM and outside the image's text/rodata, 4 KiB elsewhere; text/rodata frames are aliased R+NX |
   | `0xffffc00040000000` | 384 | VGA text page 0xB8000, R+W+NX, uncached (PCD+PWT) |
   | `0xffffc000..`, `0xffffd000..`, `0xffffe000..` | 384, 416, 448 | memory self-test scratch, kernel heap, kernel stacks: the existing subtrees, shared unchanged |

   Everything is supervisor-only. Reserved, ACPI NVS, MMIO holes and legacy
   low memory are not in the direct map (map them explicitly, with the
   right cache type, when a driver needs them).
2. Load CR3 with the new root and, before any other page-table access, move
   the physical window to the direct map (`phys_to_virt(P) =
   0xffff800000000000 + P`, limit = end of the highest mapped RAM run).
   Page-table code, the frame allocator, process copies and user address
   spaces all go through `phys_to_virt`, so they moved with it. VGA output
   (`vga.rs`, console) uses the VGA window.
3. Reclaim the four bootstrap page-table frames (16 KiB: P4, identity P3,
   higher-half P3, shared P2): no root references them any more.
4. Reclaim the Multiboot2 information when it lies outside the kernel
   image's page span. Under QEMU+GRUB it lies inside the image span (GRUB
   places it in `.bss` space), so 0 KiB is reclaimed: those bytes are image
   memory already, and nothing reads the structure after `memory::init`.
5. `sched::run_idle` moves the idle thread from the 64 KiB bootstrap stack
   to a guarded 16 KiB kernel stack, then `kspace::reclaim_boot_stack`
   unmaps the bootstrap stack from the image mapping and returns its 16
   frames (64 KiB) to the allocator.

Low mappings that remain: **none** (PDX-008HH). The kernel root's lower
half (P4[0..255]) is empty. Page 0, legacy low memory, `0xB8000`, the old
1 MiB image address and the rest of 0..1 GiB fault, for the kernel and for
userspace.

User address spaces copy P4[256..511] (direct map, VGA, heap, stacks,
kernel image) from the kernel root, with USER cleared; the lower half is the
process's own (today P4[1]; P4[0] stays empty). New top-level kernel slots
created after a process exists would not appear in it (none are created
today).

### Higher-half kernel (PDX-008HH, implemented)

Status: implemented and tested in QEMU (debug and release). Real-hardware
re-test on the PDX-008H laptop pending.

- `kernel/linker.ld`: `KERNEL_VMA = 0xffffffff80000000`. Only `.boot`
  (Multiboot2 header, 32-bit trampoline, its GDT) is linked at its physical
  address 1 MiB. `.text`, `.rodata`, `.data`, `.bss` are linked at
  `KERNEL_VMA + physical` with `AT()` load addresses, so GRUB still loads the
  ELF at 1 MiB (program headers carry physical `p_paddr`). Rust is built
  with `-C code-model=kernel` (top 2 GiB, sign-extended 32-bit addresses).
- `boot.s`: paging is off, so the trampoline uses linker-defined `*_phys`
  symbols for its stack, page tables and the saved Multiboot2 values. It
  maps physical 0..1 GiB twice with one shared P2 of 2 MiB pages: identity
  (P4[0] -> P3 low[0]) for itself and early physical access, and
  `KERNEL_VMA` (P4[511] -> P3 high[510]). In long mode it loads the
  higher-half stack and jumps to the higher-half `_start` with an absolute
  `movabs` + `call`.
- `arch::KernelLayout` reports physical addresses (`kernel_phys(v) = v -
  KERNEL_VMA`); `kspace` maps image frame `P` at `KERNEL_VMA + P`, skips the
  bootstrap P4[511] when sharing kernel slots, and leaves P4[0] empty.
- `vm::map_page`/`unmap_page` refuse the image window (`>= KERNEL_VMA`) as
  well as the old low 1 GiB.
- Early boot (before `harden`) still reaches physical memory and VGA
  through the trampoline's identity half; nothing uses it afterwards.

Invariants kept: never unmap the running RIP/RSP, the active tables or the
GDT/IDT/TSS; switch with a single CR3 load; W^X everywhere (no writable
alias of kernel code); supervisor-only kernel mappings; `vm::map_page` still
refuses virtual addresses below 1 GiB and the kernel image window.

Verification: `tools/test-address-space.py` checks the boot self-test
(`kspace::selftest`: old identity addresses and the old 1 MiB image
address unmapped, kernel lower half empty, only image pages in P4[511],
no huge or user entries there, section permissions, direct-map
permissions and the read-only text alias, data coherence between the direct
map and a second mapping, VGA window, reclaim counts) at 128 MiB, 2 GiB and
5 GiB, then init and the shell. `--identity-fault` boots an image whose
kernel reads 0x30000000 and expects `#PF error=0x0 cr2=0x30000000` and a
halt. `utest attack` adds user reads of the higher-half image, the old low
image address, the direct map and a retired identity address (all must
crash the process with #PF).

## Memory + CPU platform modernization (PDX-008M, implemented, QEMU-verified, amended)

PDX-008M removes the remaining fixed assumptions (52-bit physical width,
4 GiB allocator ceiling, PCD/PWT-only caching, no zones, no contiguous or
MMIO API, page-table leaks). The manager's amendment (independent review)
added hard requirements A1-A16; each is marked below.

### Higher-half partition (fixed, documented)

| P4 slots | Base | Region | Size / guard |
|---|---|---|---|
| 0..255 | 0x0000_0000_0000_0000 | user (process-owned) | kernel lower half empty |
| 256 | 0xffff_8000_0000_0000 | direct map of RAM | 512 GiB; slots 257..383 unmapped guard |
| 384 | 0xffff_c000_0000_0000 | scratch / VGA window (0xffff_c000_4000_0000) | 512 GiB |
| 385 | 0xffff_c080_0000_0000 | MMIO arena | 64 GiB used of the slot; 386..415 unmapped guard |
| 416 | 0xffff_d000_0000_0000 | kernel heap | |
| 448 | 0xffff_e000_0000_0000 | kernel stacks (guard pages) | |
| 511 | 0xffff_ffff_8000_0000 | kernel image | top 2 GiB |

### A1. One physical ceiling for the PMM and the direct map

`memory::direct_map_capacity() = min(2^MAXPHYADDR, 512 GiB)` (4-level paging,
one P4 slot). It is the frame allocator's managed limit and the direct-map
build capacity, so every allocatable frame is direct-mapped
(`phys_to_virt` cannot fail for a PMM frame). Usable RAM above it is counted
as `unmanaged-usable`, printed with a boot `WARNING` line, never mapped,
never allocated. MMIO may still target physical addresses above the RAM
limit (up to MAXPHYADDR) through the MMIO arena. Boot check: `managed limit
== capacity`, highest managed/allocated frame <= direct-map limit.

### A2. Sparse allocator metadata, heapless bootstrap

Per-segment bitmaps (`memory/frame.rs`): every frame-aligned run of
pool-capable RAM below the ceiling is a segment (split at 16 MiB and 4 GiB,
so each lies in one zone); one bit per segment frame, set = free. Metadata
is proportional to managed RAM, never to the highest address: RAM at 0 and
at 256 GiB costs 4092 words (31 KiB), not 8 MiB flat (torture
`sparse-high`); 16 GiB costs 516 KiB.

Bootstrap sequence (no heap, no allocator needed to start the allocator):
1. `cpu::detect()` (CPUID) and Multiboot2 parse through the 1 GiB
   bootstrap identity window.
2. Firmware entries normalized into a fixed-size `RegionList` (A7) plus
   kernel/boot/AP-trampoline overlays; `MemoryMap::rebuild` sorts and
   resolves overlaps in place (fixed arrays, static storage).
3. Segments are computed from the map; the bitmap size is known.
4. The bitmap is carved from usable RAM below 1 GiB (reachable through the
   identity window), marked `frame-bitmap` in the map, the map is rebuilt,
   segments recomputed (the bitmap can never be handed out).
5. The bitmap is zeroed and usable segments filled. Allocation works.
6. Heap init, then the PDX-008H switch builds the direct map (tables from
   the allocator) and the bitmap moves with the physical window.

Inside a segment the lowest free frame is taken; a per-segment hint never
passes a free frame, so reuse is deterministic. `check_consistency()`
recounts everything from the bitmap. A buddy allocator is not justified yet.

### Zones

| Zone | Range | Use |
|---|---|---|
| DMA | 0 .. 16 MiB | legacy ISA DMA; taken last |
| DMA32 | 16 MiB .. 4 GiB | 32-bit DMA engines, future AP bootstrap PML4 |
| Normal | 4 GiB and up | generic allocations first (A12: DMA32 preserved while Normal is free) |

APIs: `allocate_frame()`, `allocate_below(limit)`, `allocate_from_zone(z)`,
`free_frame()`, `allocate_contiguous(ContiguousRequest) -> ContiguousFrames`.
None are reachable from ring 3.

### A3. Direct-map security

Every direct-map leaf is supervisor-only, NX and WB. The kernel image's
frames are mapped with 4 KiB pages only; .text/.rodata frames are aliased
read-only, so they never gain a writable alias. The boot audit walks every
direct-map leaf and fails on: USER, executable, non-WB, not identity-offset,
not wholly RAM, or a kernel text/rodata alias that is writable or not 4 KiB.

### A4. Page sizes (1 GiB deferred)

`kspace::plan_direct_map` merges RAM-type regions (`RegionKind::is_ram`)
into runs; any gap or non-RAM region (reserved, MMIO hole, ACPI NVS, bad,
unknown, legacy low memory) ends a run. A page is 2 MiB only when the whole
aligned block lies inside one run and does not touch the kernel image;
otherwise 4 KiB (edges, holes, firmware boundaries, kernel frames). The
direct map uses the WB PAT selector, while non-WB PAT mappings live only in
the MMIO arena / VGA window. This does not establish the effective memory type:
the kernel does not inspect firmware MTRRs, and QEMU does not prove the
physical MTRR layout. Hardware preflight must check effective MTRR ranges
against each planned 2 MiB span. Full in-kernel MTRR-aware 4 KiB fallback is
deferred hardening unless preflight finds a real conflict. 1 GiB pages are
not used even when CPUID reports them (`map_large_into` refuses them).
Example counts: 5 GiB `2558 x 2 MiB, 737 x 4 KiB`.

### A5. Active memory-type enforcement (`memory/memtype.rs`)

Invariant: each physical page has at most one memory type across all
mappings. RAM is implicitly WB (the direct map). Every non-WB mapping must
first reserve its physical range in the registry: overlapping RAM, or an
overlapping reservation of another type, is refused; same range and type is
reference-counted. `vm::map_page` maps only WB and only RAM frames
(`NotRam` otherwise) and refuses pages the registry holds non-WB
(`CacheAlias`). The VGA page is reserved UC for the kernel's lifetime. The
boot audit cross-checks every non-WB leaf against its reservation.

### A6. PAT

`IA32_PAT = 0x0007010600070406` (index: 0 WB, 1 WT, 2 UC-, 3 UC, 4 WB,
5 WC, 6 UC-, 7 UC). Entries 0-3 equal the power-on defaults, so PAT=0
encodings keep their meaning. Public types are only `WriteBack`,
`Uncached`, `WriteCombining` (WT is not exposed). Encoding: UC = PCD|PWT;
WC = PAT|PWT where the PAT bit is **bit 7 in a 4 KiB PTE** (`PAT_4K`) and
**bit 12 in a 2 MiB entry** (`PAT_LARGE`, bit 7 is PS there). Programming
follows the SDM sequence: interrupts off, set CR0.CD and clear CR0.NW,
WBINVD, WRMSR, WBINVD, full TLB flush (CR4.PGE toggle or CR3 reload), then
clear CR0.CD and CR0.NW together. CR0.WP and unrelated CR0 bits are preserved.
Without PAT (CPUID), nothing is written and WC requests fall back to UC
(`paging::effective_type`), never to a cached type. MTRRs are untouched and
not inspected; see the hardware preflight caveat in A4.

### A7. Firmware map normalization

- `firmware_region`: clip to MAXPHYADDR; when base+length overflows, a usable
  entry is rejected and any other kind is clipped to the limit.
- `RegionList::push_firmware`: zero-length entries ignored; usable rounds
  inward to pages, every other kind rounds outward (a page touched by a
  reserved byte is reserved).
- Overlap precedence (semantic, `RegionKind::priority`): bad > ACPI NVS >
  reserved/unknown > frame bitmap > AP trampoline > boot page tables > boot
  stack > boot info > kernel > ACPI reclaimable > legacy low memory > usable.
  Reserved wins over ACPI reclaimable; ACPI reclaimable stays unavailable
  (no reclaim operation exists until ACPI parsing does).
- Overlays: 0..1 MiB legacy (includes frame 0), kernel image, boot info,
  boot stack, boot page tables, AP trampoline, frame bitmap. Multiboot2
  modules are not used by Paradox (none loaded).

### A8 / A13. Contiguous allocation (`ContiguousFrames`)

`allocate_contiguous(ContiguousRequest { frames, alignment, min_phys,
max_phys, boundary })` returns an owned, non-Copy `ContiguousFrames`;
dropping it frees the whole run (no partial or double free is expressible).
Checks: count > 0 and its byte size fits (`BadCount`); alignment a power of
two >= 4 KiB (`BadAlignment`); boundary 0 or a power of two >= the run
(`BadBoundary`); `min_phys < max_phys` (`BadRange`). The run never crosses a
gap, a non-usable region or a multiple of `boundary`, may cross the 4 GiB
zone split when RAM is continuous, prefers Normal unless `max_phys` <= 4 GiB,
and frames are taken only after a whole run is found (atomic).

### A9. MMIO (`memory/mmio.rs`)

`map_mmio(phys, len, kind)` -> owned `MmioMapping` (aligned physical base,
byte offset, requested length, virtual range, effective type, reservation).
Sub-page starts/lengths map every page they touch. Pages: supervisor, NX,
writable, explicit UC/WC (WC -> UC without PAT), inside the MMIO arena only
(`vm::map_mmio_page`). Rejected: empty, overflow, beyond MAXPHYADDR, RAM
(including the kernel), WB, type conflicts. Access only through bounds- and
alignment-checked volatile `read_u8/u32/u64` / `write_u8/u32/u64` on raw
pointers; no `&T`/`&mut T`. Drop: unmap every page (each invalidated),
release the arena range, release the reservation. Callers must quiesce the
device first.

### A10. Page-table reclamation (`arch/x86_64/tlb.rs`)

| Tables | Owner | Reclaimed |
|---|---|---|
| kernel P4 | kernel | never |
| P3 under kernel P4 slots 256..511 | shared by every process root | never (pinned) |
| P2/P1 in the kernel half | kernel | when emptied by `unmap_page` |
| lower-half tables of a process | that `UserAddressSpace` | when the process is destroyed |

Order: unlink the parent entry -> queue the frame in `tlb::Gather` ->
`Gather::flush` (INVLPG, which also drops paging-structure-cache entries) ->
`Gather::finish` frees. `finish` panics if a frame was queued after the last
flush. All invalidation goes through `tlb::invalidate_page`; SMP will make
`Gather::flush` a shootdown that completes before `finish`, without changing
callers.

### A11. Lock hierarchy

`MmioWindow (0) -> MemTypes (1) -> PageTables (2) -> Frames (3)`
(`sync::LockLevel`, `OrderedLock`). Taking a lock while holding one at the
same or a higher level panics ("lock order violation"), in release builds
too. Paths: `map_mmio` takes window, registry, page tables (-> frames) one
after another, never nested in reverse; page-table code may allocate or free
frames (PageTables -> Frames); the frame lock never calls into the VMM. No
lock is held while waiting for a (future) shootdown. Single CPU: the held
set is global; SMP makes it per-CPU.

### A12. Low memory and SMP groundwork (no SMP)

One firmware-usable page below 1 MiB (highest in 0x1000..0x9f000, not frame
0, not boot info) is reserved as `ap-trampoline` (0x9e000 in QEMU), never
allocatable, direct-mapped WB. `allocate_below(4 GiB)` keeps a future AP
bootstrap PML4 placeable below 4 GiB. Generic allocations prefer Normal.

### A14. MAXPHYADDR

`CpuCaps` from CPUID 0x80000008 (36-bit default without it; 32..=52
accepted; linear width 48/57; LA57 recorded, not enabled). The entry
address mask is `((1 << M) - 1) & !0xfff` (set at `paging::init`), every
leaf target is checked (`PhysicalOutOfRange`), CR3 loads are checked
(aligned, inside M), firmware entries and MMIO are clipped/checked. QEMU
widths tested: 36, 39, 40. Synthetic decoder, mask, exclusive limit and
above-width rejection checks cover 36, 39, 40, 46 and 48 bits without
allocating large guests.

### Verification (tools/test-memory-modern.py)

Boot self-test `memory/modern.rs` plus `memory/torture.rs`:

- CPUID decoder (valid, 31/53-bit and 52-bit-linear rejected, 36 default,
  LA57 recorded).
- PAT MSR; WB/UC/WC encodings for 4 KiB (bit 7) and 2 MiB (bit 12, PS
  untouched), round trip, WC->UC fallback without PAT; live types.
- Above 4 GiB: a generic frame > 0xffffffff zeroed via the direct map,
  mapped elsewhere, read/written both ways, unmapped, freed, reused.
- Zones; bootstrap-PML4 frame below 4 GiB; 256 generic frames all Normal
  with DMA32/DMA untouched (when Normal exists).
- `ContiguousFrames`: 1, 16 @64 KiB, 512 @2 MiB below 4 GiB, 16 no-cross
  64 KiB; invalid requests rejected without allocation; drop frees.
- Page tables: 64 map/unmap rounds reclaim 128 tables, each freed strictly
  after its invalidation; free frames and table count back to baseline.
- MMIO: QEMU TCG alone writes IOREGSEL and reads IOWIN through volatile
  helpers (24 redirection entries); all other platforms map the IOAPIC range
  only and inspect translation/flags/reservations without device access.
  Both paths test WC/UC conflict behavior, same-type reservation, page
  straddling and near-MAXPHYADDR mapping metadata, drop/unmap cleanup,
  invalid requests and map_page alias rejection.
- Synthetic DMA contract: owned DMA32 ring/buffer with alignment and
  no-cross constraints, descriptors < 2^32 (no device).
- Kernel-space audit (W^X, USER, registry cross-check, direct-map
  supervisor/NX/WB/RAM, text/rodata aliases 4 KiB read-only, no 1 GiB).
- Holes not direct-mapped; PMM ceiling = direct-map capacity; AP trampoline.
- Lock order: holding Frames forbids outer locks; nothing held at the end.
- Torture (13 maps): overlap, mid-page, tiny, partial-page islands,
  ACPI/NVS/bad/unknown, duplicates/shuffled, around 4 GiB, near a 36-bit
  limit, arithmetic overflow and semantic rounding, reserved-vs-ACPI
  overlap, sparse high RAM (256 GiB and 65 TiB), zone exhaustion,
  contiguous edge cases (272 MiB across 4 GiB, no-cross, min address,
  fragmentation, 10 invalid requests), direct-map plan over holes and the
  kernel image with a capacity clamp, a 64 GiB region with a bad frame.

`tools/test-memory-modern.py` defaults: 128 MiB, 5 GiB (40-bit), 5 GiB
36-bit, 5 GiB 39-bit, 8 GiB with the 1 GiB-page flag (detected, unused).
Guests >= 4 GiB use a `reserve=off` memory backend. 12 GiB and 16 GiB were
also run on the unamended build.

### Remaining limitations

- Direct map and allocator limited to 512 GiB (one P4 slot).
- Early (pre-switch) allocations limited to the low 1 GiB window.
- Single CPU: shootdown abstraction only; held-lock set global.
- MTRRs neither read nor changed; PAT types combine with firmware MTRRs.
- No NUMA, hotplug, ACPI reclaim, IOMMU; no real DMA or PCI device yet
  (DMA/MMIO contracts tested synthetically; IOAPIC register access is QEMU-TCG-only).
- Contiguous search is linear first-fit.
- QEMU verifies configuration, not cache timing; no hardware run yet. The
  first PDX-008M hardware pass is observational and RAM-only for the memory
  checks: the kernel performs no disk I/O, MTRR writes, DMA, PCI probing,
  peripheral-register reads from these checks, active MMIO register access,
  or intentional ring-0 fault. Existing early-boot VGA/serial and
  PIC/PIT/PS/2 paths remain unchanged; firmware/GRUB reads the boot medium.
  Text/rodata protection is verified by PTE inspection.

## Security invariants

- The allocator can only return frames wholly inside `Usable` regions;
  kernel, boot, legacy, firmware-reserved, ACPI and bad frames are never in
  the pool, and `free` cannot inject them (`NotAllocatable`). Double frees
  are rejected.
- Writable and executable are distinct flags and W^X is enforced
  (`WritableExecutable`). The restrictive default is read-only, NX,
  supervisor.
- User and supervisor mappings are distinct (`USER`); intermediate tables get
  US only when a user leaf requires it. User mappings exist only in each
  process's private P4[1] (PDX-007/008).
- CR0.WP is set, so read-only pages bind ring 0 too. EFER.NXE is set; if the
  CPU lacked NX, non-executable mappings fail (`NoExecuteUnsupported`) rather
  than silently becoming executable.
- Existing mappings are never overwritten without `MapMode::Replace`; huge
  pages are never split implicitly; protected ranges are refused.
- Invalid map/unmap requests fail with a specific error, never partially.

## Verification (tools/test-memory.py)

The boot self-test (`memory/selftest.rs`) checks map normalization, audits
every protected/non-usable frame, allocates 64 distinct frames, frees and
reuses them, rejects invalid frees, drains the whole pool (every frame checked
against an independent oracle built from linker symbols and fixed PC facts),
checks exhaustion returns `None`, restores the pool, then exercises
translate, guards, map, data visibility both ways, refused overwrite,
explicit replace (TLB invalidation), unmap, double unmap, and PTE flag
encodings. `tools/test-memory.py` runs it at 128 MiB, 2 GiB and 5 GiB and
then proves the kernel still takes timer and keyboard IRQs and idles.
`--unmapped-fault` reads the unmapped scratch page and expects
`#PF error=0x0 cr2=0xffffc00000000000`.

## Assumptions that are QEMU/boot-path specific

- BIOS boot through GRUB Multiboot2 with a memory-map tag; no UEFI adapter.
- The Multiboot2 info and every page-table frame are below 1 GiB (the info is
  parsed before the PDX-008H switch).
- Kernel loaded at 1 MiB physical and linked at the same address; after
  PDX-008H only its own pages stay mapped low.
- The direct map covers RAM-type regions only, up to min(MAXPHYADDR,
  512 GiB); RAM above that is reported and unused.
- The CPU supports NX (QEMU's default CPU does).
- 0..1 MiB is withheld wholesale.
- Single CPU: no TLB shootdown, `IrqLock` is not SMP-validated.
- QEMU's map includes a 12 GiB reserved HyperTransport hole at
  0xfd00000000; it is counted in "discovered" and "reserved".
- PAT is programmed (PDX-008M); MTRRs are left as firmware set them.
