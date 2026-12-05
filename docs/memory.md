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
52-bit physical limit. Any violation returns a `BootInfoError` and the kernel
panics with a COM1 diagnostic rather than guessing. A UEFI adapter would fill
the same `RegionList`; nothing above `boot/` changes.

## Allocator design

One bit per 4 KiB frame (set = free) for physical addresses below 4 GiB
(`MAX_TRACKED_PHYS`, 128 KiB static bitmap). Only frames lying wholly inside a
`Usable` region are ever set (regions are rounded inward). Allocation is
lowest-address-first from a search hint; `free` re-validates the frame against
the map (`NotAllocatable`) and the bitmap (`DoubleFree`), and moves the hint
down so the lowest freed frame is reused next (deterministic). Page-table
frames come from `allocate_below(PHYS_WINDOW_LIMIT)` so the kernel can always
reach them. The allocator and page tables are guarded by `sync::IrqLock`
(spin lock that disables interrupts while held). A buddy allocator was not
justified at this stage; contiguous multi-frame allocation is future work.

## Page-table design

`vm` expresses intent; `arch::x86_64::paging` encodes it:

| `PageFlags` | x86_64 PTE |
|---|---|
| (none) | present, read-only, supervisor, NX |
| `WRITABLE` | RW |
| `EXECUTABLE` | NX clear |
| `USER` | US |
| `NO_CACHE` | PCD+PWT |
| `GLOBAL` | G |

- Intermediate tables are created zeroed, `PRESENT|WRITABLE`, `USER` only if
  a user leaf needs it, never NX (the leaf decides).
- `translate` walks all levels and reports the effective permissions
  (W and U are ANDed across levels, NX is ORed) and the page size (4 KiB,
  2 MiB, 1 GiB).
- `map_page` refuses an existing mapping unless `MapMode::Replace` is passed,
  refuses to split a 2 MiB/1 GiB page (`HugePageConflict`), and executes
  INVLPG after every leaf change. `unmap_page` clears the PTE, INVLPGs, and
  returns the frame to the caller (it does not free it).
- `paging::init` sets EFER.NXE (when CPUID reports NX) and CR0.WP.
- Empty intermediate tables are not reclaimed yet.

## Page-size strategy

The mapping API creates 4 KiB pages: fine-grained kernel mappings (per-section
permissions, stacks with guard pages, MMIO windows, heap growth) need them.
Large pages are not prohibited: `PageSize` already models 2 MiB and 1 GiB
leaves, `translate` reports them, and the bootstrap identity map is 2 MiB
pages. Planned uses of large pages: the higher-half direct map of physical
memory and large contiguous kernel regions. Adding `map_large`/`map_range`
extends the API without changing existing callers.

## Bootstrap identity-map migration

Current state (PDX-002 trampoline): P4[0] -> P3[0] -> one P2 with 512 x 2 MiB
writable, executable pages identity-mapping 0..1 GiB. The kernel (linked at
1 MiB), its stacks, the IDT/GDT/TSS, VGA, the Multiboot2 info and the boot
page tables all live there.

Phase 0 — PDX-004 (now, coexistence):
- The identity map stays untouched and is the physical-memory window
  (`PHYS_WINDOW_OFFSET = 0`, `PHYS_WINDOW_LIMIT = 1 GiB`).
- `vm::map_page`/`unmap_page` reject any address below 1 GiB
  (`ProtectedRange`), so nothing can unmap kernel code, stacks, VGA, boot
  structures or live page tables. New mappings live elsewhere (tests use the
  higher-half scratch page 0xffffc00000000000) and are built with new 4 KiB
  tables hanging off the same P4.
- The boot page tables, boot stack and boot info are reserved in the map.

Phase 1 — kernel address space milestone (future):
1. Add large-page mapping to the API.
2. Build a fresh P4 with: a higher-half direct map of RAM (e.g. at
   0xffff800000000000) using 2 MiB/1 GiB pages, RW+NX; the kernel image with
   per-section 4 KiB permissions (text RX, rodata R+NX, data/bss RW+NX);
   VGA/MMIO with NO_CACHE; a temporary identity mapping only for the page(s)
   holding the CR3-switch code and current stack.
3. Load CR3 (full non-global TLB flush), then set `PHYS_WINDOW_OFFSET` to
   the direct-map base. Page-table and allocator code are unaffected.
4. Remove the temporary identity mapping so low addresses (including null)
   fault.
Phase 2 — reclaim: copy anything still needed from the Multiboot2 info,
then free the `BootInfo`, `BootstrapPageTables` and `BootstrapStack` frames
(after switching to kernel stacks and the new P4). Legacy low memory stays
withheld; an SMP AP trampoline will need one page below 1 MiB.
Optionally relink the kernel to the higher half (0xffffffff80000000), which
needs a boot.s change.

Invariant at every step: never unmap the page holding the current RIP or RSP,
the active page tables, or the IDT/GDT/TSS, and switch address spaces with a
single CR3 load.

## Security invariants

- The allocator can only return frames wholly inside `Usable` regions;
  kernel, boot, legacy, firmware-reserved, ACPI and bad frames are never in
  the pool, and `free` cannot inject them (`NotAllocatable`). Double frees
  are rejected.
- Writable and executable are distinct flags and W^X is enforced
  (`WritableExecutable`). The restrictive default is read-only, NX,
  supervisor.
- User and supervisor mappings are distinct (`USER`); intermediate tables get
  US only when a user leaf requires it. No user mappings are created yet.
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
- The Multiboot2 info and every page-table frame are below 1 GiB.
- Kernel loaded at 1 MiB physical, identity-mapped, linked at the same address.
- The CPU supports NX (QEMU's default CPU does).
- Physical RAM above 4 GiB is reported but not tracked by the bitmap.
- 0..1 MiB is withheld wholesale.
- Single CPU: no TLB shootdown, `IrqLock` is not SMP-validated.
- Physical address mask assumes up to 52 bits; CPUID MAXPHYADDR is not
  consulted yet.
- QEMU's map includes a 12 GiB reserved HyperTransport hole at
  0xfd00000000; it is counted in "discovered" and "reserved".
- PAT is not configured; `NO_CACHE` uses PCD+PWT.
