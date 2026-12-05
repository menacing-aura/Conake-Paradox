# Paradox kernel heap (PDX-005)

## Virtual region and initialization

The kernel owns the half-open virtual range
`0xffff_d000_0000_0000..0xffff_d000_0010_0000`. This is a fixed 1 MiB
range outside the bootstrap identity map and the PDX-004 scratch region.

After PDX-004 initializes the frame allocator and paging, the bootstrap CPU
allocates 256 physical frames and maps one at each successive 4 KiB heap page.
The physical frames can be discontiguous. The heap maps with
`PageFlags::WRITABLE` and `MapMode::FailIfMapped`, yielding supervisor-only,
writable, non-executable pages through the PDX-004 VM interface. Heap setup
leaves CR0.WP and EFER.NXE enabled.

The inherited 0..1 GiB identity window maps physical memory as supervisor
read/write/execute. Heap frames below 1 GiB therefore also have a writable,
executable alias, including every heap frame in the reference 128 MiB guest.
The NX guarantee applies at the heap virtual addresses. Global physical W^X
requires the PDX-004 address space migration to remove or restrict that alias.

Initialization zeroes the mapped bytes and publishes the allocator before
the kernel enables maskable interrupts. If frame allocation or mapping fails,
the allocator stays unavailable. Setup returns any frame whose mapping failed,
then unmaps previously installed heap pages and returns their data frames.
The rollback removes the installed heap leaves. PDX-004 retains any
intermediate page tables created along the mapping path.

## Allocation and reuse

The Rust kernel registers a `GlobalAlloc` backed by a static 8 KiB bitmap.
Each bit tracks one 16-byte heap granule. An allocation rounds its size up to
a whole number of granules and selects the lowest-addressed free run that
meets the requested alignment. Allocation metadata lives outside the heap.
`Box`, `Vec`, `String`, and other `alloc` clients use this allocator.

Deallocation uses the original pointer and layout to clear the allocation's
bits. Adjacent freed granules automatically form longer candidate runs.
`IrqLock` serializes bitmap access and restores the previous interrupt
state when released. The allocator performs no recursive allocation or
unwinding inside the lock. The current kernel keeps heap allocation outside
NMI and fatal exception paths.

The search cost is bounded by the fixed heap size. Each allocation can waste
up to 15 bytes through size rounding, and alignment can leave gaps between live
allocations. Large requests can fail if the available granules are fragmented.
The kernel retains the data frames after successful initialization and reuses
freed space within the heap. Allocation does not grow the mapped region.

## Out of memory

The global allocator returns a null pointer when it cannot find a suitable
run. Fallible collection operations such as `Vec::try_reserve` report an
allocation error. An infallible operation that encounters OOM enters the
default freestanding Rust panic path. The kernel reports the panic over COM1
and halts with interrupts disabled. [Rust allocation error behavior](https://doc.rust-lang.org/std/alloc/fn.handle_alloc_error.html)

## Heap verification

Run the normal heap test and the deliberate OOM test against both profiles.

```bash
for profile in debug release; do
    tools/build-image.sh "$profile"
    tools/test-heap.py
    tools/build-image.sh "$profile" --heap-oom
    tools/test-heap.py --oom
done
```

The kernel runs the heap self-tests at boot. The normal QEMU test checks their
markers and reaches interruptible idle. The dedicated OOM image checks the
panic and halt path in a separate guest. Both tests read the CPU registers
through QMP to verify that CR0.WP and EFER.NXE are still enabled. The README
lists the full regression suite.
