# Conake Paradox OS

Conake Paradox OS is a private, experimental operating system built from scratch.

It is **not a Linux distribution**. The project starts with an independent x86_64 kernel and will grow into its own userspace, graphics stack, package format, app platform, and Paradox Shell.

## Current milestone — PDX-010 filesystem/VFS continuation

- [x] Freestanding Rust kernel source
- [x] VGA text output primitive
- [x] Panic handler
- [x] x86_64 bare-metal build target
- [x] Multiboot2 boot path + BIOS ISO image (GRUB loader), tested in QEMU
- [x] COM1 serial debug output, tested in QEMU
- [x] Kernel GDT/TSS, IDT, and recoverable breakpoint, tested in QEMU
- [x] Legacy PIC, PIT timer, and PS/2 keyboard interrupts, tested in QEMU
- [x] Boot memory map, physical frame allocator, 4 KiB virtual map/unmap, tested in QEMU (see docs/memory.md)
- [x] Kernel heap and Rust `alloc` support, tested in QEMU (see [heap design](docs/heap.md))
- [x] Preemptive round-robin scheduler and kernel threads with guarded stacks, tested in QEMU (see [scheduler design](docs/scheduler.md))
- [x] Process abstraction, separate P4 address spaces, and ring-3 threads
- [x] TSS RSP0 switching, CR3 switching, syscall ABI, pointer validation
- [x] Intentional userspace fault isolation in QEMU (see [process model](docs/processes.md), [syscall ABI](docs/syscalls.md))
- [x] PID 1 `paradox-init`, `libparadox` runtime, embedded program registry (PXI1 images)
- [x] Console/TTY (VGA terminal + COM2 mirror), blocking keyboard READ, interactive Paradox Shell
- [x] Spawn/wait/exit status, process table and cleanup, user heap (BRK), wait queues, handles, pipes, limits, crash reports, shutdown/reboot through init — tested in QEMU (see [userspace](docs/userspace.md))
- [x] Higher-half kernel at 0xffffffff80000000, kernel lower half empty (PDX-008HH, QEMU-verified)
- [x] CPUID MAXPHYADDR/capabilities, per-segment bitmap frame allocator managing RAM above 4 GiB, DMA/DMA32/Normal zones, owned contiguous allocation (alignment/min/max/no-cross), 2 MiB/4 KiB direct map with read-only kernel aliases, PAT memory types (WB/UC/WC) with an active memory-type registry, owned MMIO mappings with volatile accessors, post-invalidation page-table reclamation, memory lock order, firmware-map torture tests — tested in QEMU up to 16 GiB (PDX-008M, see docs/memory.md); not yet run on hardware
- [x] Kernel block devices, ATA PIO on QEMU PC, and the shell's `diskinfo` (see [storage](docs/storage.md))
- [x] Fixture-only persistent filesystem, VFS-backed per-process file descriptors, file syscalls, and `ls`/`cat`/`touch`/`mkdir`/`stat`/`writefile` shell commands (QEMU-tested; see [filesystem](docs/filesystem.md))
- [ ] Graphical compositor
- [ ] Paradox Hub app store

## Build and boot

Boot chain: QEMU (SeaBIOS) -> GRUB 2 (temporary Multiboot2 loader, isolated in `boot/`)
-> `_paradox_boot32` trampoline (`kernel/src/arch/x86_64/boot.s`, enters long mode)
-> Rust `_start()`.

Host tools (Debian/Ubuntu). `gcc` (any host `cc`) is needed because
`kernel/build.rs` builds the userspace programs in `user/` and embeds them:

```bash
sudo apt-get install qemu-system-x86 grub-common grub-pc-bin xorriso mtools python3 gcc
curl -sSf https://sh.rustup.rs | sh   # rust-toolchain.toml selects stable
```

`grub-pc-bin` only exists for x86 hosts. On an arm64 host, extract GRUB's
i386-pc modules from the amd64 package and point `GRUB_PC_DIR` at them:

```bash
curl -LO http://deb.debian.org/debian/pool/main/g/grub2/grub-pc-bin_2.12-9+deb13u4_amd64.deb
dpkg-deb -x grub-pc-bin_2.12-9+deb13u4_amd64.deb /tmp/grubpc
export GRUB_PC_DIR=/tmp/grubpc/usr/lib/grub/i386-pc
```

Build the kernel and run the ISO in QEMU.

```bash
cargo build                      # kernel ELF only
tools/build-image.sh             # -> target/paradox.iso (add "release" for a release kernel)
tools/run-qemu.sh                # VGA window + COM1 on this terminal
tools/run-qemu.sh --headless      # COM1 output in the terminal
```

The VGA window is the Paradox console: after the boot self-tests, init starts
the shell there (type `help`). For a headless shell, add a second serial port
and attach a terminal to it, e.g. `-serial file:com1.log -serial stdio`
(keyboard input still comes from the VGA window or QMP; COM2 is output only).

## Verify PDX-002 through PDX-010

PDX-008M memory checks (CPUID, PAT, zones, >4 GiB RAM, contiguous, MMIO,
page-table reclamation, audit, torture): `tools/test-memory-modern.py`
(defaults 128 MiB, 5 GiB, 5 GiB with 36-bit and 39-bit MAXPHYADDR, 8 GiB
with the 1 GiB-page CPU flag; add `--memory 16384:qemu64,+pdpe1gb` etc.).
`tools/test-memory-modern.py --bare-metal` disables QEMU's hypervisor CPUID
bit to exercise the safe mapping-only MMIO branch; it is a branch-safety
simulation, not a substitute for real hardware validation.

The physical PDX-008M checkpoint uses the storage-free candidate at
`780eb44ed2e81887f753bed92ca79fccf85fe06f` after MTRR preflight. See
`docs/hardware-checkpoint.md` for the runbook. Physical validation is pending.
PDX-010 mounts and mutates only the explicit disposable PDX010 QEMU fixture;
the ATA probe remains restricted to QEMU TCG.

Run the boot, interrupts, memory, heap, scheduler, userspace, address-space,
and storage checks against both profiles.

```bash
cargo fmt --all -- --check
cargo build
cargo build --release
cargo clippy -- -D warnings
cargo clippy --release -- -D warnings
cargo clippy --all-features -- -D warnings
cargo clippy --release --all-features -- -D warnings

# userspace workspace (user/), same flags kernel/build.rs uses
UF=$(printf -- "-C\x1frelocation-model=pic\x1f-C\x1flink-arg=--no-pie\x1f-C\x1flink-arg=-T$PWD/user/link.ld")
(cd user && cargo fmt -- --check)
for f in "" --release; do
    (cd user && CARGO_ENCODED_RUSTFLAGS="$UF" cargo clippy $f --bins --target x86_64-unknown-none \
        --target-dir ../target/user-clippy -- -D warnings)
done

for profile in debug release; do
    tools/build-image.sh "$profile"
    tools/test-boot.sh
    tools/test-interrupts.py
    tools/test-memory.py                 # PDX-004, at 128 MiB, 2 GiB and 5 GiB
    tools/test-heap.py
    tools/test-scheduler.py              # PDX-006, 3 boots
    tools/build-image.sh "$profile" --fatal
    tools/test-interrupts.py --fatal
    tools/build-image.sh "$profile" --memory-fault
    tools/test-memory.py --unmapped-fault
    tools/build-image.sh "$profile" --heap-oom
    tools/test-heap.py --oom
    tools/build-image.sh "$profile" --stack-overflow
    tools/test-scheduler.py --stack-overflow
    tools/build-image.sh "$profile"
    tools/test-processes.py
    tools/test-memory-modern.py
    tools/test-memory-modern.py --bare-metal
    tools/test-memory-modern.py --memory 16384:qemu64,+pdpe1gb
    tools/test-shell.py                  # PDX-008 interactive session, then shutdown
    tools/test-shell.py --reboot         # PDX-008 short session, then reboot
    tools/test-shell.py --bare-metal     # PDX-008H: no hypervisor bit, shutdown only halts
    tools/test-address-space.py          # PDX-008H, at 128 MiB, 2 GiB and 5 GiB
    tools/build-image.sh "$profile" --user-fault
    tools/test-processes.py --user-fault
    tools/build-image.sh "$profile" --identity-fault
    tools/test-address-space.py --identity-fault
    tools/build-image.sh "$profile" --storage-test
    tools/test-storage.py
    tools/build-image.sh "$profile"
    tools/test-filesystem.py
done
```

The PDX-009 storage runner generates a temporary raw ATA disk. It checks
capacity, deterministic reads and write persistence, and verifies every
untouched sector on the host after QEMU shuts down. A disk with an altered
fixture signature must stay byte-for-byte unchanged. The runner exercises
the shell's read-only `diskinfo` query with and without a disk. It also
hides the hypervisor bit on a matching fixture to check that the
hardware-default path skips ATA probing and leaves every sector intact.

The PDX-010 filesystem runner creates temporary fixture images, verifies
whole-image mutations and persistence across boots, and checks malformed or
unrecognized media without modifying it. `--create-fixture PATH` creates a
new fixture only when `PATH` does not already exist.

The PDX-008H address-space test checks that the kernel runs on its own root
(kernel image linked in the higher half at `0xffffffff80100000` with the
lower half empty (PDX-008HH), higher-half direct map at
`0xffff800000000000`, uncached VGA window) with the 0..1 GiB bootstrap
identity map retired and the bootstrap page tables and stack reclaimed; see
docs/memory.md.

The PDX-008 shell test boots with COM1 (kernel log) and COM2 (console
mirror), types through the QMP keyboard, and checks PID 1 and the shell,
blocking READ (CPU idles in HLT with IF=1), quoting and `$?`, every builtin
class, registry programs, pipes, the user heap, process isolation, 15
malicious actions (`utest attack`), crash reports, Ctrl+C on a spinning
program, line editing and history, zero frame/kernel-heap leak over 20
launches (`utest spawnloop 20`), no zombies afterwards, and shutdown (ACPI
power-off) or reboot (reset) through init. Design: `docs/userspace.md`.

The PDX-006 scheduler test checks the exact cooperative interleaving of
threads A, B and C, timer preemption of two threads that never yield, thread
exit/reaping with stack frames returned, and that the kernel still idles and
takes keyboard IRQs. The stack-overflow image drives a thread into its guard
page and expects a reported double fault and halt.

The heap test checks the backing mappings, `Box`, `Vec`, `String`, freed
block reuse, data integrity under allocation stress, and recovery from a
fallible OOM. The separate OOM image requests an infallible allocation larger
than the heap and checks that the kernel reports the error and halts.

The PDX-004 memory test checks the boot memory-map summary and every line of
the memory self-test (allocator, reserved-region audit, map/unmap, TLB
invalidation, flag encodings), then confirms the timer, keyboard IRQ and HLT
idle still work. The memory-fault ISO reads the page the self-test unmapped
and must take a page fault with CR2 set to that address. Design, migration
plan and assumptions: `docs/memory.md`.

The boot smoke test checks COM1 and the VGA text buffer. The headless
interrupt test uses QEMU Machine Protocol (QMP) to inject A and B presses
and releases, checks the ordered COM1 output, and verifies that the CPU
halts with interrupts enabled between interrupts. It rejects a guest reset
or unexpected shutdown during the run. The fatal test ISO deliberately
triggers a general protection fault after the IDT loads and verifies that
the CPU halts with interrupts disabled.

Observed COM1 output for the normal test (the Multiboot2 info address varies)

```text
[paradox] _start() reached: Paradox Kernel v0.0.1 (x86_64 long mode)
[paradox] multiboot2 magic=0x36d76289 info=0x...
[paradox] VGA text output written
[paradox] IDT loaded
[paradox] breakpoint handler entered
[paradox] breakpoint test: PASS
[paradox] interrupts initialized
[paradox] memory: ...                     (memory map and summary, see docs/memory.md)
[paradox] memory test: ...                (one line per check group)
[paradox] memory test: PASS
[paradox] heap: ready 0xffffd00000000000-0xffffd00000100000 (256 pages, RW, NX, supervisor)
[paradox] heap test: PASS
[paradox] idle: interrupts enabled
[paradox] timer alive
[paradox] key: A
[paradox] key: B
```

The fatal test logs the vector, hardware error code, and faulting RIP.

```text
[paradox] fatal exception: general protection fault vector=13 error=0xfff8 rip=0x...
[paradox] fatal exception: halted
```

## Reference machine

PDX-003 uses the single-CPU QEMU `-machine pc` BIOS configuration. The
kernel takes over the GDT after the Multiboot2 trampoline, reserves an IST
stack for double faults, and uses stable SysV assembly entry stubs. The
kernel interrupt code has no dependency on the Multiboot2 handoff.

The 8259 PIC delivers PIT IRQ0 and i8042 IRQ1. The PIT runs at about
100 Hz and logs once on tick 10. The i8042 enables Set 1 translation and
relies on SeaBIOS having left the keyboard scanning in Set 2. The decoder
covers unmodified letters and main-row digits.

Verification used Rust 1.100.1 and QEMU 8.2.2 (TCG) on x86_64 Ubuntu.
UEFI, physical hardware, and configurations that require APIC routing
or USB input remain outside the verified configuration.

> Private development repository. Do not publish the repository or release source without explicit project-owner approval.
