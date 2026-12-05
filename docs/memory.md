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
- The direct map uses 2 MiB pages and covers RAM-type regions only; RAM above
  512 GiB is not mapped.
- The CPU supports NX (QEMU's default CPU does).
- Physical RAM above 4 GiB is reported but not tracked by the bitmap.
- 0..1 MiB is withheld wholesale.
- Single CPU: no TLB shootdown, `IrqLock` is not SMP-validated.
- Physical address mask assumes up to 52 bits; CPUID MAXPHYADDR is not
  consulted yet.
- QEMU's map includes a 12 GiB reserved HyperTransport hole at
  0xfd00000000; it is counted in "discovered" and "reserved".
- PAT is not configured; `NO_CACHE` uses PCD+PWT.
