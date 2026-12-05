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

## Memory + CPU platform modernization (PDX-008M, implemented, QEMU-verified)

PDX-008M removes the remaining fixed assumptions: a 52-bit physical width, a
4 GiB allocator ceiling, PCD/PWT-only caching, no zones, no contiguous or MMIO
API, and page-table leaks on unmap.

### CPU capabilities (`arch/x86_64/cpu.rs`)

`cpu::detect()` runs first in `memory::init` and decodes CPUID into
`CpuCaps`: MAXPHYADDR and linear width (0x80000008), NX and 1 GiB pages
(0x80000001), PAT/PGE/PSE (leaf 1), LA57 (leaf 7). Without leaf 0x80000008
the SDM default of 36 bits is used. MAXPHYADDR outside 32..=52, a linear
width other than 48/57, or no extended leaves is rejected (`CpuCapsError`),
and boot stops with a diagnostic. LA57 is recorded only; Paradox stays on
4-level paging. Every user of the physical width reads it from here: the page
table entry mask (`paging::ADDRESS_MASK`, set at `paging::init`), leaf
validation (`MapError::PhysicalOutOfRange`), firmware-entry clipping
(`multiboot2::firmware_region`), the managed limit and MMIO checks. The
QEMU qemu64 CPU reports 40 bits; the reference i5-2520M reports 36.

### Physical allocator: per-segment bitmaps (`memory/frame.rs`)

- After normalization, every frame-aligned run of pool-capable memory
  (usable, plus boot-only regions that are reclaimed later) below the
  managed limit becomes a segment, split at 16 MiB and 4 GiB so each
  segment lies in one zone. At most `MAX_SEGMENTS` (200).
- One shared bitmap, one bit per segment frame (set = free). Metadata
  scales with RAM the map describes: 32 KiB per GiB (8 KiB at 128 MiB,
  164 KiB at 5 GiB, 516 KiB at 16 GiB), never with the address space.
- The bitmap is carved from usable RAM below the early 1 GiB window
  (preferring >= 16 MiB), marked `frame-bitmap` (`RegionKind::AllocatorMetadata`)
  in the map, and only then are segments built, so it can never be handed
  out. It is reached through `phys_to_virt` on each access and moves with
  the physical window at the PDX-008H switch.
- Inside a segment the lowest free frame is taken (a per-segment hint never
  passes a free frame); frees move the hint down, so reuse is deterministic.
- `check_consistency()` recomputes every count from the bitmap and checks
  segment order, zone purity and stray bits (run after the boot drain and
  every torture case).
- Why not a buddy allocator: nothing needs high-order allocation at speed
  yet; contiguous requests are rare (drivers at init). Bitmaps keep the
  allocator small, bounded and easy to audit.

APIs (`memory`): `allocate_frame()` (Normal, then DMA32, then DMA, always
inside the current physical window), `allocate_below(limit)` (lowest frame
under a limit), `allocate_from_zone(zone)`, `free_frame()`,
`allocate_contiguous(count, alignment, max_phys)` / `free_contiguous(range)`.
None of these are reachable from ring 3.

### Zones

| Zone | Range | Use |
|---|---|---|
| DMA | 0 .. 16 MiB | legacy ISA DMA; generic allocation takes it last |
| DMA32 | 16 MiB .. 4 GiB | 32-bit DMA engines (`allocate_from_zone(Dma32)` / `allocate_below(4 GiB)`) |
| Normal | 4 GiB and up | preferred by the generic allocator |

Per-zone totals and free counts are kept; a free returns the frame to the
zone its address belongs to.

### Contiguous allocation

`allocate_contiguous(count, alignment, max_phys)`: `count` > 0 and
`count * 4 KiB` must not overflow or exceed the managed range (`BadCount`);
alignment must be a power of two >= 4 KiB and not larger than the managed
range (`BadAlignment`). The search walks runs of physically adjacent segments
(so a run may cross the 4 GiB zone split when RAM is continuous there) and
never crosses a gap or a non-usable region. It tries Normal-only placement,
then from 16 MiB, then from 0 (a `max_phys` at or below 4 GiB skips the
first pass). Frames are taken only after a whole run is found (all or
nothing). `free_contiguous` validates every frame before freeing any.

### Direct map and page sizes

The direct map keeps P4 slot 256 (`DIRECT_MAP_BASE + P`). Its capacity is
`memory::direct_map_capacity() = min(2^MAXPHYADDR, 512 GiB)`. The frame
allocator manages the same range (managed limit), so every allocatable frame
is direct-mapped. Usable RAM above the limit is counted as
`unmanaged-usable` and printed with a `WARNING` line at boot; it is neither
mapped nor allocated (no silent truncation). Raising the limit means using
more than one P4 slot for the direct map.

`kspace::plan_direct_map` merges RAM-type regions (`RegionKind::is_ram`:
usable, ACPI reclaimable, kernel, boot info/stack/tables, frame bitmap) into
runs; any gap or non-RAM region (reserved, MMIO holes, ACPI NVS, bad,
unknown, legacy low memory) ends a run. Inside a run each page is the largest
of 1 GiB (if the CPU has them), 2 MiB, 4 KiB that is naturally aligned, lies
wholly inside the run and does not overlap the kernel text/rodata span
(aliased read-only with 4 KiB pages). So a large page can never bridge a hole.
The boot line reports the counts, e.g. QEMU 16 GiB with 1 GiB pages:
`14 x 1 GiB, 1022 x 2 MiB, 736 x 4 KiB`; 5 GiB without: `0 x 1 GiB, 2558 x
2 MiB, 736 x 4 KiB`. The PDX-008M audit walks the live tables and recounts.

### PAT and memory types

`vm::MemoryType` is the only cache interface generic code sees:
`WriteBack` (RAM, default), `WriteThrough`, `Uncached` (MMIO, VGA),
`WriteCombining` (future framebuffers). `PageFlags::with_type(kind)` carries
it; `paging` encodes it. IA32_PAT is programmed once in `paging::init`
(caches flushed with WBINVD around the write, TLB reloaded); MTRRs are not
touched.

| PAT index (PAT,PCD,PWT) | Type | Used for |
|---|---|---|
| 0 (0,0,0) | WB | RAM, kernel image, direct map |
| 1 (0,0,1) | WT | `WriteThrough` |
| 2 (0,1,0) | UC- | unused |
| 3 (0,1,1) | UC | `Uncached` |
| 4 (1,0,0) | WB | unused |
| 5 (1,0,1) | WC | `WriteCombining` |
| 6 (1,1,0) | UC- | unused |
| 7 (1,1,1) | UC | unused |

`IA32_PAT = 0x0007010600070406`. Entries 0-3 equal the power-on defaults, so
every PAT=0 encoding (all mappings made before PAT is set) keeps its meaning.
The PAT bit is bit 7 in a 4 KiB PTE and bit 12 in a 2 MiB / 1 GiB entry.
Without CPU PAT support `WriteCombining` fails (`MemoryTypeUnsupported`).
`translate` and the leaf walker decode the type back from the entry.

### Cache-alias rule and audit

RAM is direct-mapped WB, so any other mapping of a RAM frame must be WB:
`vm::map_page` rejects a non-WB mapping of RAM (`CacheAlias`) and `map_mmio`
rejects any range containing RAM. The VGA window maps 0xB8000 (legacy low
memory, not RAM, not direct-mapped) UC. The boot audit walks every kernel
leaf (P4 256..511) and checks: no writable+executable leaf, no USER leaf,
no non-WB leaf overlapping RAM, every direct-map leaf identity-offset, WB and
wholly RAM, and the direct-map page counts match the switch.

### MMIO mapping API (`memory/mmio.rs`)

`map_mmio(phys, len, kind) -> MmioMapping` maps device memory into a
dedicated 64 GiB window at `0xffff_c080_0000_0000` (P4 slot 385; its P3 is
created at the address-space switch so later mappings are shared with every
process root). Pages are supervisor-only, NX, writable, with an explicit
non-WB type. Rejected: empty, overflowing, beyond MAXPHYADDR, overlapping RAM
(including the kernel image), or WB requests. Ranges are page-rounded; the
returned `virt()` keeps the sub-page offset. Dropping the mapping unmaps the
pages and releases the window range. No driver uses it yet.

### Page-table ownership and reclamation

| Tables | Owner | Reclaimed |
|---|---|---|
| kernel P4 | kernel | never |
| P3 under kernel P4 slots 256..511 | shared by every process root (copied P4 entries) | never |
| P2/P1 in the kernel half | kernel | when emptied by `unmap_page` (after INVLPG) |
| lower-half tables of a process | that `UserAddressSpace` | when the process is destroyed |

`unmap_page` frees an emptied P1, then an emptied P2, only for kernel-half
addresses; it never frees a P3 or anything in the lower half, so shared or
process-owned structures cannot be freed under a live root.

### Physical memory above 4 GiB

Usable RAM above 4 GiB forms the Normal zone, is direct-mapped and is the
generic allocator's first choice. Before the PDX-008H switch only the low
1 GiB is reachable, so early allocations are confined to the window.

### Verification (tools/test-memory-modern.py)

Boot self-test `memory/modern.rs` (after the switch) plus
`memory/torture.rs`:

- CPUID decoder: valid words, 31/53-bit MAXPHYADDR and a 52-bit linear width
  rejected, 36-bit default without 0x80000008, LA57 recorded.
- PAT MSR value; WB/WT/UC/WC encode/decode for 4 KiB and 2 MiB leaves;
  direct map and kernel WB, VGA UC.
- Above 4 GiB (when present): a generic frame above 0xffffffff zeroed via the
  direct map, mapped elsewhere, read/written both ways, unmapped, freed,
  reused.
- Zones: DMA32 frames below 4 GiB, Normal untouched, frees back to zone.
- Contiguous: 1, 16 (64 KiB aligned), 512 (2 MiB aligned, below 4 GiB),
  impossible/misaligned rejected without allocation, deterministic reuse.
- Page tables: 64 map/unmap rounds in fresh GiBs reclaim 128 tables, free
  frames and the table count return to baseline.
- MMIO: IOAPIC page UC (mapped, never accessed), a 3-page WC mapping,
  unmapped on drop, six invalid requests and a UC alias of RAM rejected.
- Kernel-space audit and direct-map hole probes (start, middle, last page of
  every gap or non-RAM range below the direct-map limit: not mapped).
- Torture: overlapping regions, mid-page bounds, tiny regions, ACPI/NVS/bad/
  unknown types, duplicates and shuffled order, RAM right below/above 4 GiB,
  entries crossing or beyond a 36-bit MAXPHYADDR, overflowing lengths, a
  64 GiB region with a bad frame, zone exhaustion, contiguous edge cases
  (a 272 MiB run across 4 GiB, fragmentation), and a direct-map plan over
  holes inside aligned 1 GiB/2 MiB blocks. Every frame drained is checked
  against an oracle built from the raw entries.
- The PDX-004 boot drain now exhausts every managed frame, including above
  4 GiB, checks uniqueness (ascending per zone) and allocator consistency.

`tools/test-memory-modern.py` checks all of this at 128 MiB and 5 GiB
(qemu64, 40-bit MAXPHYADDR), 5 GiB with a 36-bit MAXPHYADDR (as on the
i5-2520M) and 8 GiB with 1 GiB pages by default (12 GiB and 16 GiB were also
run); guests >= 4 GiB use a
`reserve=off` memory backend so the host only commits touched pages.

### Remaining limitations

- Direct map and allocator limited to 512 GiB (one P4 slot).
- Early (pre-switch) allocations limited to the low 1 GiB window.
- Single CPU: no TLB shootdown for reclaimed tables or MMIO unmaps.
- MTRRs are read neither nor changed; PAT types combine with firmware MTRRs.
- No NUMA, no memory hotplug, no ACPI-reclaimable reuse.
- Contiguous search is a linear first-fit (fine for driver init, not hot paths).
- QEMU verifies mapping configuration, not cache timing; real hardware has
  not run PDX-008M.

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
