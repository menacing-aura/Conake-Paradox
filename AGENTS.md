# AGENTS.md — Conake Paradox OS

This file is the operating guide for AI coding agents working in this repository.

Read this file before making changes.

## Project identity

**Product name:** Conake Paradox OS  
**Short name:** Paradox OS  
**Project type:** From-scratch desktop operating system  
**Primary architecture:** x86_64  
**Primary implementation language:** Rust  
**Repository visibility:** PRIVATE

The repository name currently contains `Conake-Paradow`. That is a repository-name typo/history artifact. The operating system itself is named **Conake Paradox OS**. Do not rename product strings to "Paradow".

## Core rule

Paradox OS is **not a Linux distribution**.

Do not turn this project into Ubuntu, Debian, Arch, Fedora, ChromeOS, or another Linux-based system. Do not add a Linux kernel as the operating-system core.

Using development tools that run on Linux is fine. Using a temporary third-party bootloader or development dependency is also acceptable when clearly isolated and replaceable.

The long-term target is an independent Paradox kernel, Paradox userspace, Paradox graphics stack, Paradox system services, and Paradox application platform.

## Current state

Current kernel version is **v0.0.1**. PDX-002 through PDX-008 are approved
and integrated in `dev/paradox-kernel-current` (`1e47ed1`). PDX-008H has
manager approval for QEMU. The real-hardware checkpoint is pending.
PDX-009 continues separately from the reviewed PDX-008M hardware-safety tip.
The PDX-008M laptop checkpoint and MTRR preflight remain pending. A PDX-010
filesystem/VFS candidate exists on `agent/codex/pdx-010-filesystem-vfs`,
based on the PDX-009 storage tip; it is not integrated and remains behind
the PDX-008M physical gate.

The repository currently contains:

- A Cargo workspace.
- A freestanding Rust kernel crate under `kernel/`.
- `#![no_std]` and `#![no_main]`.
- Kernel entry point: `_start()`.
- Kernel panic handler.
- BIOS GRUB/Multiboot2 boot image, COM1 logging, and VGA text output.
- Kernel GDT/TSS, IDT, legacy PIC/PIT, and PS/2 keyboard IRQs.
- Physical frame allocation and 4 KiB virtual memory mappings.
- A fixed kernel heap with Rust `alloc` support.
- A preemptive round-robin scheduler with kernel threads on guarded stacks.
- Ring-3 processes with private address spaces and the INT 0x80 syscall ABI v1
  (PDX-007).
- Userspace foundation: paradox-init, Paradox Shell, libparadox, ABI v2
  (PDX-008).
- Kernel-owned address space: higher-half direct map, kernel image mapped
  with per-section permissions, bootstrap identity map retired (PDX-008H,
  QEMU only).
- Kernel block-device registry, QEMU ATA PIO, and userspace storage metadata
  on the PDX-009 branch.
- A fixture-gated persistent filesystem/VFS and file descriptors on the
  PDX-010 continuation branch (QEMU-tested; not integrated).
- A custom linker script.
- Rust bare-metal target configuration for `x86_64-unknown-none`.

The existing kernel source is an early bootstrap only. Do **not** claim that Paradox OS is fully bootable, installable, production-ready, or hardware-ready unless that has actually been implemented and tested.

## Agent coordination board

This section is the handoff point between the project manager, Hark, Codex, and other coding agents.

### Roles

- **ScriptGOD / project owner:** final product decisions and approval.
- **ChatGPT / project manager:** architecture, milestone planning, task boundaries, review, and handoffs.
- **Hark:** implementation agent with repository/build/test access. Hark may also handle Cloudflare work when the project actually has a web/deployment milestone.
- **Codex:** implementation agent for bounded coding milestones.

Agents should not silently take an item already assigned to another agent.

### Current queue

#### PDX-002 — Bootable QEMU image + debug path
**Owner:** Hark  
**Status:** APPROVED — PDX-002 acceptance gate met in QEMU; proceed to PDX-003  
**Branch:** `agent/hark/pdx-002-boot`

Goal:
- make the existing Paradox kernel genuinely bootable in QEMU
- add a reproducible boot/image build path
- reach the existing Rust kernel entry point
- preserve the current Paradox VGA output
- establish serial/debug output if practical in the same bounded milestone
- document exact build and run commands

Acceptance gate:
- clean build succeeds
- a bootable image is produced
- QEMU launches it
- the Paradox kernel reaches `_start()`
- visible or serial output proves successful kernel entry
- all commands and test results are recorded truthfully

Do not add keyboard, memory management, heap, userspace, GUI, Linux, or unrelated subsystems in PDX-002.

#### PDX-003 — Exceptions, interrupts, timer, and keyboard input
- **Owner:** Codex
- **Status:** APPROVED — acceptance evidence reviewed; use `dev/paradox-kernel-current` as the integration base
- **Branch:** `agent/codex/pdx-003-interrupts-keyboard`
- **Base:** `agent/hark/pdx-002-boot` @ `621f75e94c0c99000bc545d991c9925d53eae1ae`

Goal:
- establish an IDT/exception path
- handle CPU exceptions safely enough to diagnose failures
- add interrupt-controller/timer groundwork appropriate to the chosen boot/runtime setup
- receive keyboard input through interrupts
- demonstrate key events in QEMU via serial or text output

Acceptance gate:
- exception handling is testable
- timer interrupts are observable
- keyboard interrupt input is observable
- no polling-only fake keyboard milestone
- QEMU test procedure is documented

#### PDX-004 — Physical + virtual memory managers
- **Owner:** Hark
- **Status:** APPROVED AND INTEGRATED — regression suite passed in QEMU
- **Branch:** `agent/hark/pdx-004-memory`
- **Base:** `dev/paradox-kernel-current` @ `eca4108`
- **Integration tip:** `dev/paradox-kernel-current` @ `258596562f5adeb2aece1f7a7f1f356ac5274cb7`

Goal:
- consume the boot-provided memory map correctly
- implement physical frame allocation
- establish controlled page-table / virtual-memory management
- reserve kernel/boot-critical regions
- expose small, documented kernel interfaces for later heap work

Acceptance gate:
- allocator/page mapping tests or deterministic debug checks pass in QEMU
- reserved regions are not allocated
- mapping/unmapping behavior is demonstrated
- assumptions about the boot memory map are documented

#### PDX-005 — Kernel heap
- **Owner:** Codex
- **Status:** APPROVED — heap architecture and QEMU verification reviewed; ready for integration
- **Branch:** `agent/codex/pdx-005-kernel-heap`
- **Base:** `dev/paradox-kernel-current` @ `258596562f5adeb2aece1f7a7f1f356ac5274cb7`

Goal:
- build a kernel heap on top of the verified memory-management layer
- provide bounded allocation/deallocation
- avoid pulling in a heavyweight allocator without justification
- add allocation stress/debug checks suitable for the current kernel stage

Acceptance gate:
- repeated allocations succeed within the configured heap
- deallocation/reuse behavior is demonstrated
- out-of-memory behavior fails safely
- no `std` dependency is introduced

#### PDX-006 — Scheduler + kernel threads
- **Owner:** Hark (assigned by the project owner/manager, 2026-12-04)
- **Status:** APPROVED (manager approval `3290149f6c1281cd4ff189d302efccbd10e6d756`) and INTEGRATED into `dev/paradox-kernel-current`
- **Branch:** `agent/hark/pdx-006-scheduler`
- **Base:** `dev/paradox-kernel-current` @ `8545b98ad7295a8cf1094f26691deacd1d1e7c06`

Goal:
- kernel threads, each with its own kernel stack
- timer-driven preemptive scheduling and context switches
- visible proof of interleaved threads on COM1

Acceptance gate:
- PDX-002 through PDX-005 tests still pass in debug and release
- threads interleave deterministically and a never-yielding thread is preempted
- thread exit reclaims its stack
- no userspace, syscalls, or process isolation (PDX-007)

#### PDX-007 — Processes + syscalls
- **Owner:** Codex + GitHub Copilot continuation
- **Status:** APPROVED (latest manager-approved tip `f67f4e62a9b3c633be3846f2fea350f4dd072cec`) and INTEGRATED into `dev/paradox-kernel-current` by Hark on 2026-12-04 (fast-forward; full PDX-002..007 debug/release regression passed)
- **Branch:** `agent/codex/pdx-007-processes-syscalls`
- **Verified remote head before manager doc fixes:** `acce8a8315cc00e82a2de5e0ff4e973284f01522`

Goal:
- separate user processes/address spaces
- real CPL3 execution
- CR3 + TSS RSP0 switching
- small documented syscall ABI
- isolate user faults from kernel faults

Acceptance evidence:
- full PDX-002 through PDX-007 debug/release QEMU regression matrix passed
- two-process userspace execution verified
- intentional user-fault isolation verified
- process/syscall documentation added

#### PDX-008 — Paradox Userspace Foundation + Shell
- **Owner:** Hark (assigned by the project owner/manager, 2026-12-04)
- **Status:** APPROVED — userspace architecture, isolation/resource-lifecycle paths, and QEMU verification reviewed. Code commit `84a3ae8`; ready for integration.
- **Branch:** `agent/hark/pdx-008-userspace-foundation`
- **Base:** `dev/paradox-kernel-current` @ `f67f4e62a9b3c633be3846f2fea350f4dd072cec` (PDX-007 integrated)

Goal: the first usable Paradox userspace environment. PID 1 `paradox-init`,
initial `libparadox` runtime and syscall wrappers, console/TTY with blocking
keyboard input, interactive shell, process spawn/wait/exit status, process
table, process cleanup, userspace heap, wait queues, handle tables, a simple
pipe IPC primitive, resource limits, crash reporting, uptime/system info APIs,
an embedded userspace program registry, init -> shell boot, and
reboot/shutdown groundwork. Builds on PDX-007 (Ring 3, CR3/RSP0 switching,
INT 0x80 ABI v1) without redesigning it.

Out of scope: storage, filesystems, final executable/package format (PDX-009+).

Acceptance gate (debug and release, QEMU):
- PID 1 starts and launches the shell in ring 3
- keyboard input reaches the shell through a blocking read syscall
- command parsing and multiple commands work
- process spawning, waiting and exit status work
- process memory separation and the user heap work
- process resources reclaim; no frame leak over repeated launches
- invalid pointers and malicious programs cannot hurt the kernel
- a crashing process does not kill the kernel
- scheduler stays preemptive and idle stays interrupt-driven
- PDX-002 through PDX-007 tests still pass

#### PDX-008H — Address-space hardening + real-hardware checkpoint
- **Owner:** Hark (assigned by the project owner/manager, 2026-12-04)
- **Status:** QEMU PORTION APPROVED — address-space design and debug/release QEMU evidence reviewed. Real-hardware portion still REQUIRED before PDX-008H is fully complete. HARDWARE TEST BUILD + CHECKLIST PREPARED (Hark, 2026-12-05): see `docs/hardware-checkpoint.md`; awaiting the physical run by the project owner, then manager review. FIRST HARDWARE RUN (owner report, 2026-12-05, release image from `dce8e2b`): Intel Core i5-2520M laptop, BIOS/CSM, "Bare metal (no hypervisor bit)", 8074 MiB usable, checkpoints 1-9 reached, init PID 1, shell PID 5, `paradox>` prompt. Shell checklist, Ctrl+C, reboot and shutdown results + results form still pending; not yet a full PASS.
- **Branch:** `agent/hark/pdx-008h-address-space-hardening`
- **Base:** `dev/paradox-kernel-current` @ `1e47ed139c2fe9f9bc5fd478470429246101fcce` (PDX-008 integrated)

Goal:
- replace the temporary low 0..1 GiB bootstrap identity dependency with the planned higher-half/direct-map architecture
- preserve only narrowly justified low mappings during transition
- reclaim boot-only page tables/stacks/info when safe
- validate the resulting kernel on QEMU first, then perform a bounded real-hardware smoke test on one sacrificial supported x86_64 machine
- record every hardware assumption/failure without broadening into a driver-development milestone

Acceptance gate:
- full PDX-002 through PDX-008 regression suite passes after address-space migration
- userspace still cannot access physical/kernel aliases
- kernel, heap, stacks, page tables and physical window work without the old broad identity dependency
- boot-only resources are either reclaimed or explicitly documented as still required
- QEMU debug/release pass
- real-hardware smoke reaches kernel entry, interrupts, memory, scheduler, init and shell OR records the first verified hardware blocker with diagnostics
- no PDX-009 storage/filesystem work is added

#### PDX-008HH — Fully higher-half kernel
- **Owner:** Hark (assigned by the manager, 2026-12-05)
- **Status:** QEMU PORTION IMPLEMENTED — awaiting manager review. Real-hardware re-test on the PDX-008H laptop (i5-2520M) REQUIRED. Not merged.
- **Branch:** `agent/hark/pdx-008hh-higher-half-kernel`
- **Base:** `agent/hark/pdx-008h-address-space-hardening` @ `dce8e2b` (PDX-008H is not in dev yet)

Goal:
- link the kernel at 0xffffffff80000000 (top 2 GiB) instead of executing at 0x100000
- new boot trampoline mapping both the load address and the high address
- remove the remaining low kernel-image mapping (kernel lower half empty)
- preserve the physical direct map, W^X and Ring 3 isolation
- full regression suite, then the same real machine

Next after PDX-008HH: PDX-008M (MAXPHYADDR, >4 GiB allocator, PAT), then integrate PDX-009, then Codex PDX-010.

#### PDX-008M — Memory + CPU platform modernization
- **Owner:** Hark (assigned by the manager, 2026-12-05)
- **Status:** Software architecture review complete at `780eb44ed2e81887f753bed92ca79fccf85fe06f`. The first bounded physical run on the i5-2520M remains gated on MTRR preflight and uses the storage-free candidate.
- **Hardware-safety candidate:** `agent/copilot/pdx-008m-hardware-safety`
- **Branch:** `agent/hark/pdx-008m-memory-modernization`
- **Base:** `agent/hark/pdx-008hh-higher-half-kernel` @ `b01c852`

Delivered: CPUID MAXPHYADDR/capabilities (no fixed 52-bit width), one PMM /
direct-map ceiling min(2^MAXPHYADDR, 512 GiB), sparse per-segment bitmap
allocator with heapless carved metadata, DMA/DMA32/Normal zones, owned
`ContiguousFrames` (alignment/min/max/no-cross), 2 MiB/4 KiB direct map
(1 GiB deferred) with supervisor+NX, 4 KiB read-only kernel text/rodata
aliases, PAT (WB/UC/WC, separate 4K/2M PAT bits, SDM CD/WBINVD sequence,
WC->UC fallback), active memory-type registry, owned `MmioMapping` with
volatile accessors, `tlb::Gather` post-invalidation table freeing, memory
lock order, semantic firmware-map normalization, AP trampoline page,
torture tests, MEMINFO v3. Design: docs/memory.md (PDX-008M section).

#### PDX-009 — Storage + block-device foundation
- **Owner:** Codex
- **Branch:** `agent/codex/pdx-009-storage-008m`
- **Base:** `agent/copilot/pdx-008m-hardware-safety` @ `780eb44ed2e81887f753bed92ca79fccf85fe06f`
- **Source approval:** `fa0ea3308e4c9d7a9715550dbbb4943049e4ffb5` approves the original QEMU storage implementation.
- **Integration gate:** The manager must clear the PDX-008M physical checkpoint before integrating the continuation.
- **Goal:** provide kernel block I/O and a safe userspace metadata query.

#### PDX-010 — Disposable filesystem + VFS
- **Owner:** Copilot continuation of Codex's partial implementation
- **Branch:** `agent/codex/pdx-010-filesystem-vfs`
- **Base:** PDX-009 storage tip `bbcc6ba89893ec5c80e4585d9ead9f5d116117b8`
- **Implementation commit:** `833c50dc64f52ef4c65771411f80014c5c094ebf`; local verification fixes are in the current branch tip
- **Status:** Implemented and QEMU-tested in debug/release; not integrated. PDX-008M MTRR/E820 physical gate remains pending.

Goal: add a small persistent filesystem on the explicit PDX010 disposable
QEMU fixture, a VFS-facing kernel API, per-process file/directory handles,
ABI v3-compatible open/read/write/close/stat/mkdir/readdir operations, and
basic shell commands.

Safety/acceptance:
- Never format or mutate an arbitrary disk. Mount only the exact PDX010 model,
  geometry, flush-capable writable device, fixture identity, and valid metadata.
- ATA probing remains QEMU-TCG-only; a hidden hypervisor bit leaves storage
  unavailable and the disk byte-identical.
- Mount validation performs no writes. Filesystem mutations are confined to
  reserved metadata sectors and the slot-derived data extent on the explicit
  fixture.
- Debug/release QEMU tests verify file operations, descriptor semantics,
  persistence, full-table behavior, invalid-media rejection, and whole-image
  mutation bounds. Physical integration remains gated on PDX-008M review and
  MTRR/E820 preflight.

### Critic review backlog — Grok review notes

These items come from the designated adversarial review of the Paradox architecture. Treat them as constraints and future fix requirements, not as proof of bugs unless verified against code/tests.

#### Must influence PDX-003
- Do not treat QEMU success as proof of hardware correctness.
- Exception handling must fail cleanly and produce useful diagnostics instead of triple-faulting.
- Keep interrupt-controller design replaceable; do not hard-wire later architecture around one QEMU-friendly assumption.
- Test debug and release behavior.
- Preserve COM1 as an early diagnostic path.
- Begin documenting assumptions that may differ on real hardware.

#### Must influence PDX-004
- Introduce a clean internal boot/memory-map abstraction so the rest of the kernel does not become permanently Multiboot2-shaped.
- Define the migration plan away from the temporary 0..1 GiB identity map.
- Decide deliberately how 4 KiB and large pages will be used; do not default blindly to one size.
- Ensure reserved/kernel/boot regions cannot enter the free-frame allocator.
- Treat memory-management invariants as part of the security model, not just allocator mechanics.
- Plan real-hardware testing once exceptions and basic frame allocation are reliable.

#### Must influence PDX-006 / PDX-007
- Write down the intended process model before the scheduler/process implementation hardens.
- Define syscall philosophy and ABI goals early enough to avoid accidental permanent interfaces.
- Treat user/kernel isolation and privilege boundaries as design constraints from the start.
- Avoid deferring security decisions until after userspace is already entrenched.

#### Long-term constraints
- GRUB + Multiboot2 are temporary boot mechanisms, not the permanent Paradox internal ABI.
- Do not design `.pdx`, Paradox Hub, or high-level app security as finalized contracts before a real userspace executable/process model exists.
- Break the post-PDX-008 roadmap into bounded milestones rather than treating storage, USB, PCI, networking, audio, graphics, compositor, shell, and apps as one generic phase.
- Paradox Mode remains a product-layer goal and must not distort kernel architecture prematurely.
- Maintain ruthless distinction between compiled, QEMU-tested, real-hardware-tested, and production-ready.
- Large AI-generated kernel changes require adversarial review; code is assumed unproven until tested.

#### Real-hardware checkpoint
Do not wait until the desktop exists. After PDX-003 and a basic verified PDX-004 frame allocator are stable, schedule an explicit hardware-validation milestone on a sacrificial supported machine before deeper hardware assumptions spread.

#### Current critic verdict
**SHAKY BUT FIXABLE**

Reason retained for context: the existing boot milestone is real, but the distance between the current kernel and the long-term desktop vision is enormous. The project remains credible only if the "one real layer before the next five" rule continues to govern implementation.

### Handoffs

```text
Milestone: PDX-002 — Bootable QEMU image + debug path
Branch: agent/hark/pdx-002-boot (from dev/paradox-kernel-v0.0.1 @ 03169e1)
Head commit: see `git log -1 agent/hark/pdx-002-boot` (code commit 3ea4d65; this handoff is the commit after it)
Implemented:
  - Multiboot2 header + 32->64-bit trampoline (kernel/src/arch/x86_64/boot.s):
    checks MB2 magic and CPUID long-mode bit, identity-maps 0..1 GiB with 2 MiB
    pages, enables PAE + EFER.LME + paging, loads a 64-bit GDT, calls _start().
    On failure prints "PDX ERR: M" (no Multiboot2) or "PDX ERR: L" (no long mode) to VGA.
  - Bootloader: GRUB 2 (i386-pc, BIOS) via grub-mkrescue, used only as a
    temporary Multiboot2 loader (boot/grub/grub.cfg). Replaceable.
  - COM1 16550 serial debug output (kernel/src/serial.rs); panic messages go to serial.
  - Existing VGA text output preserved unchanged on screen.
  - Multiboot2 magic + boot-info physical address saved in paradox_mb2_magic /
    paradox_mb2_info, exposed via arch::x86_64::multiboot2_handoff() (for PDX-004 memory map).
  - halt_forever() now uses cli; hlt instead of spinning.
  - Fixed baseline compile error: vga::Color moved in loop (E0382) -> derive(Clone, Copy).
  - Kernel now linked non-PIE (-C relocation-model=static), entry _paradox_boot32, at 1 MiB.
Build command:
  export GRUB_PC_DIR=/usr/lib/grub/i386-pc   # or extracted copy on non-x86 hosts (README)
  tools/build-image.sh            # and: tools/build-image.sh release
Run/test command:
  tools/test-boot.sh              # headless QEMU, COM1 -> file, VGA buffer via monitor pmemsave
  tools/run-qemu.sh [--headless]  # interactive
Observed result (Hark sandbox, Debian 13 arm64 host, 2026-12-04):
  rustc 1.100.1 stable; QEMU 10.0.13 (TCG, -machine pc); GRUB 2.12-9+deb13u4; xorriso 1.5.6
  cargo build: 0 warnings; cargo clippy: clean; cargo fmt --check: clean
  grub-file --is-x86-multiboot2: pass; ELF entry 0x100018, MB2 header at file offset 0x1000
  tools/test-boot.sh: PASS for both debug and release kernels.
  COM1:
    [paradox] _start() reached: Paradox Kernel v0.0.1 (x86_64 long mode)
    [paradox] multiboot2 magic=0x36d76289 info=0x00103598
    [paradox] VGA text output written
    [paradox] halting
  VGA text buffer (0xb8000) rows: "CONAKE PARADOX OS" / "Paradox Kernel v0.0.1" /
    "Kernel entered successfully." / "Next: boot protocol, interrupts, memory."
Known limitations:
  - BIOS boot only (no UEFI); tested in QEMU only, not on real hardware.
  - Identity map covers only the first 1 GiB; no higher-half kernel.
  - No IDT yet: any CPU exception triple-faults (QEMU exits due to -no-reboot).
  - GRUB is a temporary external loader.
  - Bare `cargo build` works; `cargo test` is not wired up (no_std, no harness).
Files changed:
  .cargo/config.toml, Cargo.lock (new), kernel/linker.ld, kernel/src/main.rs,
  kernel/src/vga.rs, kernel/src/serial.rs (new), kernel/src/arch/ (new),
  boot/grub/grub.cfg (new), tools/*.sh (new), README.md, AGENTS.md
Recommended next step:
  Manager review of this branch, then mark PDX-003 READY for Codex based on
  agent/hark/pdx-002-boot. PDX-003 should load its own IDT/GDT+TSS in Rust; the
  boot GDT (null + code at 0x08) is minimal and may be replaced. Use COM1 for
  exception/key-event output and tools/test-boot.sh as the test pattern.
```

```text
Milestone: PDX-003 — Exceptions, interrupts, timer, and keyboard input
Branch: agent/codex/pdx-003-interrupts-keyboard
Head commit: a3be2b003a927de3c4622ec719172a0a3b544242 (verified implementation)
  The following commit records this handoff. Use git rev-parse HEAD on the branch
  for the tip including the handoff.
Implemented:
  - Kernel GDT/TSS, IDT, recoverable INT3, and fatal COM1 diagnostics. Fatal
    diagnostics include the vector, RIP, the error code when supplied by the CPU,
    and CR2 for page faults. Fatal paths halt with interrupts disabled.
  - Timer on IRQ0, keyboard on IRQ1, Set 1 decoding of letters and main-row digits,
    and normal idle with interrupts enabled and HLT.
  - Headless QMP tests for IRQ delivery, press/release input, idle, and a fatal
    #GP. The PDX-002 smoke test still checks Multiboot2, COM1, and the VGA banner
    and entry line. It now expects idle and stops QEMU directly after the VGA dump.
Architecture decisions:
  - The Multiboot2 transition GDT is replaced after Rust entry. The kernel TSS
    reserves an RSP0 stack and a separate IST1 stack for double faults.
  - Stable assembly stubs normalize the CPU frame, save caller-saved registers,
    and align the stack for the SysV Rust handler. Returning handlers use IRETQ.
    The x86_64-unknown-none target uses no red zone or FP/SIMD in default codegen.
  - The 8259 driver owns remapping, masks, EOIs, and spurious IRQ handling.
    The PIT runs at about 100 Hz and reports once on tick 10. The i8042 setup,
    raw scancode read, and Set 1 decode are independent of Multiboot2.
Build commands:
  cargo fmt --check
  cargo build
  cargo build --release
  cargo clippy
  cargo clippy --all-features -- -D warnings
Test commands:
  for profile in debug release; do
      tools/build-image.sh "$profile"
      tools/test-boot.sh
      tools/test-interrupts.py
      tools/build-image.sh "$profile" --fatal
      tools/test-interrupts.py --fatal
  done
Observed results (2026-12-05):
  - Rust 1.100.1 stable on x86_64 Ubuntu. QEMU 8.2.2 (TCG, pc), SeaBIOS 1.16.3,
    GRUB 2.12-1ubuntu7.3, xorriso 1.5.6.
  - Formatting, builds, and Clippy passed without warnings. All three QEMU tests
    passed in debug and release. QMP observed HLT=1 with IF=1 in normal idle
    and HLT=1 with IF=0 after #GP. No unexpected guest reset or shutdown occurred.
  - Supplementary debug QEMU/GDB checks paused at INT3 after IDT load. Setting
    RSP to 0x40002000 verified #DF delivery on IST1. Executing DIV with divisor
    zero, UD2, and a load from 0x40002000 verified #DE, #UD, and #PF. All four
    reported their fatal diagnostics and halted with IF=0.
Observed serial output (debug normal run):
  [paradox] _start() reached: Paradox Kernel v0.0.1 (x86_64 long mode)
  [paradox] multiboot2 magic=0x36d76289 info=0x001edbd0
  [paradox] VGA text output written
  [paradox] IDT loaded
  [paradox] breakpoint handler entered
  [paradox] breakpoint test: PASS
  [paradox] interrupts initialized
  [paradox] idle: interrupts enabled
  [paradox] timer alive
  [paradox] key: A
  [paradox] key: B
Observed serial output (debug fatal run):
  [paradox] fatal exception: general protection fault vector=13 error=0xfff8 rip=0x103cbc
  [paradox] fatal exception: halted
  Release emitted the same fault and halt lines with RIP 0x1017d2.
Known limitations:
  - Early bootstrap still uses the first 1 GiB identity map and static
    bootstrap stacks. IDT setup and device paths are for one CPU.
  - Keyboard events cover unmodified letters and digits. Modifier state,
    layouts, USB input, and APIC support are future work.
Assumptions that may differ on real hardware:
  - Boot validation covers BIOS QEMU pc only. The reference machine exposes
    legacy PIC/PIT, i8042, VGA text memory, and a COM1-compatible UART.
  - SeaBIOS leaves the keyboard scanning in Set 2. The kernel enables i8042
    translation to Set 1. Other firmware may require device discovery, keyboard
    reset/negotiation, or different interrupt routing.
Files changed:
  kernel/Cargo.toml, kernel/src/main.rs, kernel/src/keyboard.rs,
  kernel/src/arch/x86_64/{mod.rs,gdt.rs,interrupts.rs,interrupts.s,pic.rs,pit.rs,ps2.rs},
  tools/{build-image.sh,test-boot.sh,test-interrupts.py}, README.md, AGENTS.md
Recommended next step:
  Review dev/paradox-kernel-current and its QEMU evidence. Once the manager
  approves the branch and marks PDX-004 READY, Hark can branch from the
  reviewed integration commit.
```

```text
Milestone: PDX-004 — Physical + virtual memory management
Branch: agent/hark/pdx-004-memory (from dev/paradox-kernel-current @ eca4108)
Head commit: code 00185cd + 317a3b0; this handoff is the commit after them.
  Use `git rev-parse origin/agent/hark/pdx-004-memory` for the tip.
Implemented:
  - boot/multiboot2.rs: validated Multiboot2 parser; only boot/ sees MB2 data.
  - memory/map.rs: Paradox MemoryMap (sorted, disjoint, merged RegionKinds).
  - memory/frame.rs: 4 KiB bitmap frame allocator; allocate/free/allocate_below.
  - memory/vm.rs + arch/x86_64/paging.rs: map_page/unmap_page/translate,
    PageFlags, MapMode, INVLPG, EFER.NXE + CR0.WP.
  - sync.rs: IrqLock. memory/selftest.rs: deterministic boot self-test.
  - tools/test-memory.py, build-image.sh --memory-fault, feature test-unmapped-access.
  - Linker/boot.s export kernel image, boot page table and boot stack bounds.
  - VGA row 8: "Memory: N MiB usable."
Memory-map design:
  Boot adapter -> raw RegionList; kernel adds overlays (legacy 0..1 MiB, kernel
  image, boot page tables, boot stack, boot info). Boundary sweep gives each byte
  the highest-priority kind; Usable is lowest so it never wins an overlap; holes
  are never usable. Malformed MB2 data -> BootInfoError -> COM1 panic.
  UEFI can fill the same RegionList. Details: docs/memory.md.
Allocator design:
  1 bit per 4 KiB frame below 4 GiB (128 KiB .bss). Only frames wholly inside
  Usable regions are set. Lowest-first; free() revalidates against the map
  (NotAllocatable) and bitmap (DoubleFree); lowest freed frame reused next.
  Page-table frames allocated below the 1 GiB physical window. No buddy allocator.
Page-table design:
  Arch-neutral PageFlags (WRITABLE, EXECUTABLE, USER, NO_CACHE, GLOBAL; default
  read-only/NX/supervisor) encoded only in paging.rs. 4-level walk; intermediates
  PRESENT|RW (+US only for user leaves, never NX). translate reports effective
  flags across levels and 4K/2M/1G size. No silent overwrite (MapMode::Replace
  required), huge pages never split, INVLPG on every leaf change.
Identity-map migration:
  Phase 0 (now): 0..1 GiB 2 MiB identity map untouched and used as the physical
  window; vm API refuses addresses < 1 GiB (ProtectedRange). Phase 1: large-page
  API, fresh P4 with higher-half direct map + per-section kernel mappings,
  CR3 switch, window offset moved, identity map dropped. Phase 2: reclaim boot
  info / boot page tables / boot stack. Full plan: docs/memory.md.
Security invariants:
  Reserved/kernel/boot/legacy/ACPI/bad frames never enter or re-enter the pool;
  double free rejected; W^X enforced; user vs supervisor distinct; CR0.WP on;
  NX on (non-exec mappings fail if NX is missing); no implicit overwrite or
  huge-page split; invalid requests fail with specific errors.
Build commands:
  cargo fmt --all -- --check
  cargo build && cargo build --release
  cargo clippy && cargo clippy --all-features -- -D warnings
Test commands:
  for profile in debug release; do
      tools/build-image.sh "$profile"
      tools/test-boot.sh
      tools/test-interrupts.py
      tools/test-memory.py                 # -m 128M, 2048M, 5120M
      tools/build-image.sh "$profile" --fatal
      tools/test-interrupts.py --fatal
      tools/build-image.sh "$profile" --memory-fault
      tools/test-memory.py --unmapped-fault
  done
Observed results (Hark sandbox, Debian 13 arm64 host, 2026-12-04):
  Rust 1.100.1 stable; QEMU 10.0.13 (TCG, -machine pc); GRUB 2.12-9+deb13u4.
  fmt: clean. build debug/release: 0 warnings. clippy and
  clippy --all-features -D warnings: clean.
  Debug and release, all PASS: PDX-002 boot test; PDX-003 interrupts and
  keyboard test; PDX-003 fatal exception test; PDX-004 memory management test
  (128 MiB, 2048 MiB, 5120 MiB); PDX-004 unmapped-access fault test.
  128 MiB debug COM1 excerpt:
    memory: multiboot2 info 0x11b298-0x11b8c0, 7 firmware entries
    memory: discovered=12713920 KiB firmware-usable=130559 KiB usable=129528 KiB
            reserved=12583361 KiB withheld=1031 KiB
    memory: allocatable frames=32382 (129528 KiB) untracked-above-4GiB=0 KiB
    memory: paging cr3=0x12b000 nx=true wp=true
    memory test: reserved audit: 666 protected/non-usable frames checked, 0 allocatable
    memory test: allocated 64 distinct usable frames 0x162000..0x1a1000
    memory test: free + reuse: PASS (lowest freed frame 0x162000 handed out again)
    memory test: drain: 32382 frames allocated, none protected, exhaustion returns None, all restored
    memory test: map 0xffffc00000000000 -> 0x162000 (4 KiB, RW, NX, supervisor): data visible both ways
    memory test: overwrite refused; explicit replace -> 0x163000 visible immediately (TLB invalidated)
    memory test: unmap returned 0x163000; translate reports NotMapped; second unmap rejected
    memory test: test consumed 32382 frames at peak, 3 retained as page tables
    memory test: PASS
    idle: interrupts enabled / timer alive / key: A
  2048 MiB: 523902 frames drained. 5120 MiB: 786046 frames tracked,
  2097152 KiB above 4 GiB reported untracked.
  Unmapped-access fault: debug "page fault vector=14 error=0x0 rip=0x115fb9
  cr2=0xffffc00000000000", release rip=0x105daf; both halted with IF=0.
  Note: GRUB placed the MB2 info in padding inside the kernel's page range
  (0x11b298); it is reserved either way (BootInfo outranks KernelImage).
Known limitations:
  Intermediate page tables are never reclaimed; MB2 info, boot page tables and
  boot stack are never released; no large-page or multi-frame contiguous
  allocation API yet; RAM above 4 GiB untracked; allocate_below is a linear
  scan; the self-test (incl. a full-pool drain) runs on every boot and should
  move behind a feature once a test harness exists; single CPU only.
Hardware assumptions:
  BIOS + GRUB Multiboot2 only; MB2 info and page-table frames below 1 GiB;
  kernel at 1 MiB identity-mapped; CPU has NX; 0..1 MiB withheld wholesale;
  52-bit physical mask (MAXPHYADDR not read); no TLB shootdown; PAT not set.
  Not tested on real hardware. QEMU-only facts listed in docs/memory.md.
Files changed:
  .gitignore, kernel/Cargo.toml, kernel/linker.ld, kernel/src/main.rs,
  kernel/src/sync.rs (new), kernel/src/boot/ (new), kernel/src/memory/ (new),
  kernel/src/arch/x86_64/{boot.s,mod.rs,paging.rs (new)},
  tools/build-image.sh, tools/test-memory.py (new), docs/memory.md (new),
  README.md, AGENTS.md
Recommended next step:
  Manager review of agent/hark/pdx-004-memory. If approved, merge into
  dev/paradox-kernel-current and release PDX-005 (Codex): build the heap on
  allocate_frame + vm::map_page in a dedicated higher-half range (not < 1 GiB),
  WRITABLE only (NX). Then schedule the real-hardware validation milestone.
```

```text
Milestone: PDX-005 — Kernel heap
Branch: agent/codex/pdx-005-kernel-heap
Base: dev/paradox-kernel-current @ 258596562f5adeb2aece1f7a7f1f356ac5274cb7
Head commit: e9be53865195248393fccc19fdf285c3ea301f9f (verified implementation)
  The following commit records this handoff. Use git rev-parse HEAD on the branch
  for the tip including the handoff.
Implemented:
  - Stable no_std GlobalAlloc for Box, Vec, String, and other alloc clients.
  - Fixed 1 MiB heap at 0xffff_d000_0000_0000..0xffff_d000_0010_0000.
  - 256 distinct 4 KiB frames from PDX-004 mapped RW, NX, and supervisor-only.
    Boot zeroes the heap before enabling allocator clients. Failed setup
    unmaps installed leaves and returns the data frames to PDX-004.
Allocator design:
  - A static 8 KiB bitmap tracks 16-byte granules. Aligned first fit reserves
    a contiguous run and deallocation clears the bits for the original layout.
    Adjacent free granules are immediately available for larger requests.
  - The existing IrqLock serializes metadata access. A failed request returns
    null. Fallible callers can recover and infallible Rust allocations panic.
  - Design and constraints are in docs/heap.md.
Build commands:
  cargo fmt --check
  cargo build
  cargo build --release
  cargo clippy
  cargo clippy --all-features -- -D warnings
  cargo clippy --release --all-features -- -D warnings
Test commands:
  for profile in debug release; do
      tools/build-image.sh "$profile"
      tools/test-boot.sh
      tools/test-interrupts.py
      tools/test-memory.py
      tools/test-heap.py
      tools/build-image.sh "$profile" --fatal
      tools/test-interrupts.py --fatal
      tools/build-image.sh "$profile" --memory-fault
      tools/test-memory.py --unmapped-fault
      tools/build-image.sh "$profile" --heap-oom
      tools/test-heap.py --oom
  done
Observed results (2026-12-05):
  - Rust 1.100.1 stable and QEMU 8.2.2 (TCG, BIOS pc) on x86_64 Ubuntu.
    Formatting, debug/release builds, and Clippy passed without warnings.
  - The PDX-002 boot, PDX-003 interrupts/keyboard and fatal #GP, PDX-004
    memory and unmapped-page #PF, and PDX-005 heap and OOM halt tests passed
    in both profiles. PDX-004 normal memory tests covered 128 MiB, 2 GiB,
    and 5 GiB. The heap runner verified CR0.WP and EFER.NXE after setup.
  - At boot each heap leaf had the required flags and a distinct backing
    frame. Tests covered Box, Vec growth, String, aligned allocation,
    zeroed reuse, reuse of adjacent frees, 256 seeded stress operations
    with data and overlap checks, a full 1 MiB request, and OOM recovery.
  - The OOM ISO requested 1048577 bytes and reached HLT with IF=0, with
    no QEMU reset or CPU exception.
Observed serial output:
  [paradox] heap: ready 0xffffd00000000000-0xffffd00000100000 (256 pages, RW, NX, supervisor)
  [paradox] heap test: mappings: PASS
  [paradox] heap test: alloc types: PASS
  [paradox] heap test: reuse: PASS
  [paradox] heap test: stress: PASS
  [paradox] heap test: large + OOM recovery: PASS
  [paradox] heap test: PASS
  Deliberate OOM then printed a KERNEL PANIC and:
  memory allocation of 1048577 bytes failed
Known limitations and hardware assumptions:
  The fixed heap retains its data frames and can fragment. PDX-004 retains
  intermediate page tables even when setup rolls back. The boot-time heap
  tests run on the single bootstrap CPU. Verification covers BIOS QEMU only.
  NX applies at heap virtual addresses. Frames below 1 GiB still have the
  existing RWX supervisor identity alias until the address space migration.
Files changed:
  kernel/Cargo.toml, kernel/src/main.rs, kernel/src/heap/{mod.rs,selftest.rs},
  tools/{build-image.sh,test-heap.py,test-interrupts.py}, docs/heap.md,
  README.md, AGENTS.md
Recommended next step:
  Manager review of the heap branch and its QEMU evidence.
```

```text
Milestone: PDX-006 — Scheduler + kernel threads
Branch: agent/hark/pdx-006-scheduler (from dev/paradox-kernel-current @ 8545b98)
Head commit: code 97c3606; this handoff is the commit after it.
  Use `git rev-parse origin/agent/hark/pdx-006-scheduler` for the tip.
Integration base check: before branching, dev/paradox-kernel-current @ 8545b98
  (PDX-005 approved tip, already fast-forwarded on the remote) passed the full
  PDX-002..005 regression in debug and release in the Hark sandbox.
Implemented:
  - arch/x86_64/context.rs: context switch (RFLAGS + RBX, RBP, R12-R15),
    new-thread trampoline and initial stack frame.
  - sched/mod.rs: thread table (max 32), states Ready/Running/Sleeping/Exited,
    round-robin, 2-tick quantum, preemption from the PIT IRQ after EOI,
    spawn/yield_now/sleep_ticks/join/exit/reap, bootstrap context = idle thread.
  - sched/stack.rs: kernel stacks at 0xffff_e000_0000_0000, 32 KiB slots:
    16 KiB RW/NX/supervisor stack + 16 KiB unmapped guard; freed on reap.
  - sched/selftest.rs + tools/test-scheduler.py; feature test-stack-overflow,
    build-image.sh --stack-overflow.
  - docs/scheduler.md: design, locking rules, intended process model for PDX-007.
Design notes:
  - Preempted threads resume inside the timer IRQ path and IRETQ; the IRQ stub
    already saves caller-saved registers on the thread's own stack.
  - One IrqLock for scheduler state; switches happen with IF=0 and the lock
    released. Thread lines use sched::print_line so output is never split.
  - No FP/SIMD state saved (soft-float target). TSS RSP0 untouched (ring 0 only).
Build commands:
  cargo fmt --all -- --check
  cargo build && cargo build --release
  cargo clippy -- -D warnings && cargo clippy --all-features -- -D warnings
  cargo clippy --release -- -D warnings && cargo clippy --release --all-features -- -D warnings
Test commands:
  for profile in debug release; do
      tools/build-image.sh "$profile"
      tools/test-boot.sh
      tools/test-interrupts.py
      tools/test-memory.py
      tools/test-heap.py
      tools/test-scheduler.py              # 3 boots
      tools/build-image.sh "$profile" --fatal
      tools/test-interrupts.py --fatal
      tools/build-image.sh "$profile" --memory-fault
      tools/test-memory.py --unmapped-fault
      tools/build-image.sh "$profile" --heap-oom
      tools/test-heap.py --oom
      tools/build-image.sh "$profile" --stack-overflow
      tools/test-scheduler.py --stack-overflow
  done
Observed results (Hark sandbox, Debian 13 arm64 host, 2026-12-04):
  Rust 1.100.1 stable; QEMU 10.0.13 (TCG, -machine pc); GRUB 2.12-9+deb13u4.
  fmt clean; debug and release builds 0 warnings; all four clippy runs clean.
  Debug and release, all PASS: PDX-002 boot; PDX-003 interrupts/keyboard and
  fatal #GP; PDX-004 memory (128 MiB, 2 GiB, 5 GiB) and unmapped #PF; PDX-005
  heap and heap OOM; PDX-006 scheduler (3 boots each) and stack-overflow guard.
  Scheduler test also passed 5 consecutive debug boots during development.
  COM1 (debug):
    [paradox] scheduler initialized (round-robin, quantum=2 ticks, 16 KiB stacks + 16 KiB guard)
    [paradox] idle: interrupts enabled
    [paradox] scheduler test: running as thread 1 (sched-test), yield_now: PASS
    [paradox] scheduler test: stack layout: 16 KiB RW/NX/supervisor + 16 KiB unmapped guard: PASS
    [thread A] tick 1
    [thread B] tick 1
    [thread C] tick 1
    [thread A] tick 2
    [thread B] tick 2
    [thread C] tick 2
    [thread A] tick 3
    [thread B] tick 3
    [thread C] tick 3
    [paradox] scheduler test: cooperative interleave: 3 threads x 3 ticks done
    [paradox] scheduler test: preemption: D switched in 6 times, preempted 5; E switched in 6 times, preempted 5: PASS
    [paradox] scheduler test: lifecycle: 5 threads exited and reaped, stack frames returned (32087 free): PASS
    [paradox] scheduler test: PASS
  Stack overflow: "fatal exception: double fault vector=8 error=0x0 rip=0x11b707"
  (debug), then "fatal exception: halted", HLT with IF=0.
Known limitations:
  Single CPU; PIT-only preemption at ~100 Hz; no priorities, wait queues or
  mutexes (join polls each tick); fixed 32 threads / 64 stacks / 16 KiB stacks;
  print_line keeps IF=0 while a line is written at 38400 baud; threads cannot
  be killed externally; stack-region page tables retained after reap.
Hardware assumptions:
  BIOS QEMU pc only; legacy 8259 + PIT timer; one CPU; no FPU state.
  Not tested on real hardware.
Files changed:
  kernel/Cargo.toml, kernel/src/main.rs,
  kernel/src/arch/x86_64/{context.rs (new),interrupts.rs,mod.rs},
  kernel/src/sched/{mod.rs,selftest.rs,stack.rs} (new),
  tools/build-image.sh, tools/test-scheduler.py (new), docs/scheduler.md (new),
  README.md, AGENTS.md
Recommended next step:
  Manager review of agent/hark/pdx-006-scheduler. If approved, integrate into
  dev/paradox-kernel-current. PDX-007 (processes + syscalls) should first do
  the PDX-004 address-space migration phase 1 (remove the RWX identity alias
  for user address spaces), set TSS RSP0 per thread, and fix the syscall ABI
  in a design note before code (see docs/scheduler.md).
```

```text
Milestone: PDX-008 — Paradox Userspace Foundation + Shell
Branch: agent/hark/pdx-008-userspace-foundation
  (from dev/paradox-kernel-current @ f67f4e6 = approved PDX-007 tip)
Head commit: board commit 16511e0, code 84a3ae8; this handoff is the commit after it.
  Use `git rev-parse origin/agent/hark/pdx-008-userspace-foundation` for the tip.
Integration done first: fast-forwarded dev/paradox-kernel-current 3290149 -> f67f4e6
  (PDX-007 approved tip, PDX-002..007 history preserved), full PDX-002..007
  regression passed in debug and release, pushed. main untouched.
Implemented (design: docs/userspace.md, ABI: docs/syscalls.md):
  - abi/ (paradox-abi): ABI v2 numbers, errno, structs, limits, user layout.
  - kernel/build.rs: builds user/ (same profile), ELF -> PXI1, embeds registry.
  - process/: registry loader with W^X segments, args page, 8-page stack +
    guard; process table; PID 1 reserved for init; spawn, exit, crash and
    kill outcomes; zombies, WAIT (blocking/nonblocking), orphan re-parenting
    to init; address space freed when the last thread is reaped; BRK heap
    (grow-only, 512 pages); handle tables (console in/out/err, pipe ends);
    bounded blocking pipes; privileges POWER and TTY_CONTROL; limits.
  - sched/: Blocked state, WaitQueue (no lost wake-ups), sleep queue,
    per-thread CPU ticks, kill marking, reschedule_if_idle; join blocks.
  - console.rs + keyboard.rs: VGA terminal (ANSI subset) + COM2 mirror;
    cooked/raw TTY; Ctrl+C kills the foreground program; US key decoder.
  - syscall.rs: v1 unchanged; calls 5..22 added; every pointer validated
    (canonical, private range, USER[+WRITABLE] on every page) before copying.
  - power.rs: init-driven shutdown (QEMU PM1a 0x604/0xB004) and 8042 reset.
  - user/: libparadox (entry, syscall wrappers, print!, args, brk allocator,
    panic -> exit 101) and programs init, shell, hello, sysinfo, meminfo,
    uptime, calc, bench, procdemo, wc, utest.
  - Shell 0.1: raw-mode line editor (cursor, backspace, delete, home/end,
    32-entry history, Ctrl+C, Ctrl+L), quotes/escapes/$?, `a | b`, builtins
    help echo clear version uname about pid tid uptime mem ps threads sleep
    history programs kill run exit shutdown reboot crash-test (+ panic-test
    in debug builds); other words run registry programs in the foreground.
Not redesigned: ring-3 entry, CR3/RSP0 switching, INT 0x80 convention.
  Small extensions only: UserAddressSpace::map_zeroed/owned_frames, user
  copies through validated physical aliases also allow read-only user pages
  for registry programs (PDX-007 demo processes keep their old rule).
Build commands:
  cargo fmt --all -- --check
  cargo build && cargo build --release           (needs a host `cc` for build.rs)
  cargo clippy [--release] [--all-features] -- -D warnings   (4 runs)
  user/: cargo fmt -- --check; cargo clippy [--release] --bins (see README)
Test commands (both profiles): README "Verify PDX-002 through PDX-008", i.e.
  the PDX-002..007 list plus tools/test-shell.py and tools/test-shell.py --reboot.
Observed results (Hark sandbox, Debian 13 arm64 host, 2026-12-04):
  Rust 1.100.1 stable; QEMU 10.0.13 (TCG, -machine pc, 128 MiB); GRUB 2.12-9+deb13u4.
  fmt clean (kernel and user); debug and release builds 0 warnings; all
  kernel and user clippy runs clean.
  Debug and release, all PASS: PDX-002 boot; PDX-003 interrupts + fatal #GP;
  PDX-004 memory (128 MiB, 2 GiB, 5 GiB) + unmapped #PF; PDX-005 heap + OOM;
  PDX-006 scheduler (3 boots) + stack overflow; PDX-007 processes + user
  faults; PDX-008 shell session + shutdown; PDX-008 shell + reboot.
  Session evidence (debug): init spawned as pid=1 parent=0, shell parent=1;
  CPU idles HLT/IF=1 while the shell blocks in READ; utest attack 13/13 PASS
  (kernel read/write, exec stack/heap, write code, port I/O and CLI -> #GP,
  bad syscall, kernel/unmapped/NULL/wrapping pointers -> EFAULT, unprivileged
  POWER -> EPERM, heap limit -> ENOMEM, process bomb -> EAGAIN);
  crash-test -> "Process 49 crashed: page fault at 0x0 (rip=..., error=0x5)";
  utest spawnloop 20 -> free frames 31909 -> 31909, kernel heap 4928 -> 4928;
  Ctrl+C ends a spinning program; only init and shell remain afterwards;
  shutdown -> QEMU SHUTDOWN guest-shutdown; reboot -> guest-reset.
Known limitations:
  QEMU only (no ACPI table parsing; legacy PIC/PIT; one CPU). One thread per
  process; no FPU/SSE state; grow-only heap; anonymous two-program pipes
  only; kill but no signals; console output holds an IrqLock per 128-byte
  chunk; null deref reports error=0x5 because the PDX-002 identity window is
  still mapped supervisor-only in every address space (pending migration);
  kernel P4 entries are copied when a process is created.
Hardware assumptions: BIOS QEMU pc, VGA text at 0xB8000, PS/2 keyboard via
  i8042, COM1/COM2 16550, PIIX4 PM1a at 0x604. Not tested on real hardware.
Files changed: see `git show --stat 84a3ae8` (abi/, user/, kernel/build.rs,
  kernel/src/{console.rs,keyboard.rs,main.rs,syscall.rs,memory/mod.rs,heap/mod.rs},
  kernel/src/process/{mod,handle,image,pipe}.rs, kernel/src/sched/{mod,wait}.rs,
  kernel/src/arch/x86_64/{interrupts,mod,paging,port,power}.rs,
  tools/test-shell.py, docs/*, README.md, AGENTS.md).
Recommended next step:
  Manager review of agent/hark/pdx-008-userspace-foundation; if approved,
  integrate into dev/paradox-kernel-current. Then PDX-009 (storage). Worth
  scheduling soon: the identity-window removal and a real-hardware checkpoint.
```

```text
Milestone: PDX-008H — Address-space hardening (CLOUD/QEMU portion only)
Branch: agent/hark/pdx-008h-address-space-hardening
  (from dev/paradox-kernel-current @ 1e47ed1 = approved PDX-008 tip)
Integration done first: fast-forwarded dev/paradox-kernel-current f67f4e6 ->
  1e47ed1 (PDX-008 approved tip, PDX-002..008 history preserved), full
  PDX-002..008 regression passed in debug and release, pushed. main untouched.
Implemented (design: docs/memory.md "Kernel address space (PDX-008H)"):
  - memory/kspace.rs: builds a kernel P4 and switches CR3 once, after the
    memory/heap self-tests, interrupts off:
      P4[0]   kernel image at its 1 MiB link address, 4 KiB pages:
              .boot R+NX, .text R+X, .rodata R+NX, .data/.bss R+W+NX;
              bootstrap page tables not mapped
      P4[256] direct map 0xffff800000000000 + P of RAM-type regions only,
              R+W+NX, 2 MiB pages (4 KiB at edges); kernel text/rodata
              aliased R+NX (no writable alias of code)
      P4[384] VGA text page at 0xffffc00040000000, R+W+NX, uncached
      P4[384/416/448] scratch, heap, kernel-stack subtrees shared unchanged
  - memory::phys_to_virt now uses a runtime window (identity before the
    switch, direct map after); page tables, frame zeroing, process copies and
    user address spaces moved with it. vga.rs/console.rs use the VGA window.
  - Reclaim: 3 bootstrap page-table frames (12 KiB) at the switch; the idle
    thread moves to a guarded kernel stack and the 64 KiB bootstrap stack is
    unmapped and returned (16 frames). The Multiboot2 info lies inside the
    image span under QEMU+GRUB, so it stays (image memory; unused after
    memory::init). MemoryMap/FrameAllocator gained `reclaim`.
  - arch: linker symbol __paradox_rodata_start; KernelLayout section starts;
    switch_stack_and_call; paging helpers for building an unpublished root.
  - Tests: tools/test-address-space.py (+ --identity-fault image that reads
    0x30000000 and must #PF); utest attack +2 cases (direct-map read,
    retired identity read).
Not redesigned: ring-3 entry, CR3/RSP0 switching, syscall ABI. The kernel is
  not relinked to the higher half (needs a new trampoline; documented).
Identity mappings remaining: none in the old sense. The only low mapping is
  the kernel image itself (0x100000..__paradox_kernel_end minus the bootstrap
  page tables and stack), supervisor-only, present because the kernel is
  linked and runs at 1 MiB. Page 0, 0..1 MiB, 0xB8000 and the rest of
  0..1 GiB are unmapped for kernel and userspace.
Test-expectation changes (justified by the migration):
  tools/test-processes.py: user read of 0xB8000 now faults error=0x4 (not
  present) instead of 0x5; idle must resume on the PDX-008H kernel root.
  Userspace null dereference now reports error=0x4.
Build/test commands: README "Verify PDX-002 through PDX-008H" (adds
  tools/test-address-space.py and the --identity-fault image).
Observed results (Hark sandbox, Debian 13 arm64 host, QEMU 10.0.13 TCG, 2026-12-04):
  fmt clean; debug and release builds 0 warnings; kernel clippy (4 runs) and
  user clippy clean.
  Debug and release, all PASS: PDX-002 boot; PDX-003 interrupts + fatal #GP;
  PDX-004 memory (128 MiB, 2 GiB, 5 GiB) + unmapped #PF; PDX-005 heap + OOM;
  PDX-006 scheduler (3 boots) + stack overflow; PDX-007 processes + user
  faults; PDX-008 shell + shutdown; PDX-008 shell + reboot; PDX-008H
  address space (128 MiB, 2 GiB, 5 GiB); PDX-008H identity fault
  (#PF error=0x0 cr2=0x30000000, halted).
  Release shell session: utest attack 15/15 PASS (direct-map read and
  retired identity read crash with #PF error=0x5 / 0x4); crash isolation and
  crash reports; Ctrl+C ends a spinning program; spawnloop 20 frames
  31984 -> 31984, kernel heap 4928 -> 4928; no zombies; shutdown ->
  guest-shutdown; reboot -> guest-reset. Allocatable frames 32336 -> 32355
  after reclaim (+19).
  Real hardware: NOT tested.
Must be tested on real hardware (next step, sacrificial BIOS/CSM x86_64 box):
  GRUB Multiboot2 handoff and memory map; NX/WP present; CR3 switch with the
  2 MiB direct map over real firmware maps (holes, ACPI, >4 GiB RAM); VGA
  text through the uncached window; PIC/PIT/PS/2 (USB legacy emulation);
  COM1 availability (or VGA-only diagnostics); idle stack switch and boot
  stack reclaim; init, shell, Ctrl+C, crash isolation; shutdown (QEMU ports
  only, expected to fail on hardware -> needs ACPI) and 8042 reboot.
Recommended next step: manager review of
  agent/hark/pdx-008h-address-space-hardening; then the real-hardware smoke.
  The manager approved the QEMU portion at 38f8729 and authorized parallel
  PDX-009 development. Integration still requires the hardware checkpoint.
```

```text
Milestone: PDX-009 — Storage + block-device foundation
Branch: agent/codex/pdx-009-storage
Base: agent/hark/pdx-008h-address-space-hardening @ 38f8729f1aa86979ffa668df81d3be04f6cf8e03
Implementation commit: a85dcdaf1c04fe26a2695d11feaac48c5945ea19
  The following commit records this handoff. Use git rev-parse HEAD
  on the storage branch to get the tip including the handoff.
Implemented:
  - Kernel BlockDevice trait and four-slot registry. Checked synchronous
    read/write/flush calls, public geometry, model, and capability metadata.
  - Legacy ATA PIO primary master for QEMU PC, probed with IDENTIFY. Bounded
    status polling, a nonblocking controller claim, and timeout latching.
  - Additive ABI v2 STORAGE_INFO (23) and shell diskinfo. The syscall
    validates the entire user output buffer and returns metadata only.
  - A generated test disk and a feature-gated boot self-test. Writes require
    the expected 2048 x 512-byte geometry, model, flush support, and exact
    sector-zero pattern. The host compares the whole image after shutdown.
Build and test commands:
  See README.md, "Verify PDX-002 through PDX-009", for the full kernel and
  userspace formatting/build/strict Clippy and QEMU debug/release matrix.
  Storage only:
    for profile in debug release; do
        tools/build-image.sh "$profile" --storage-test
        tools/test-storage.py
    done
Observed results (2026-12-05):
  - Stable Rust 1.100.1, QEMU 8.2.2 TCG with BIOS on x86_64 Ubuntu.
    Kernel and userspace formatting, debug/release builds, and strict
    Clippy all passed. All 32 QEMU suite checks passed across both profiles.
  - PDX-008H address-space tests passed at 128 MiB, 2 GiB, and 5 GiB in
    each profile. The kernel identity-fault tests still halted as expected.
  - Storage tests passed with the fixture, without a disk, and with an
    altered fixture signature in each profile. Reads, write/readback,
    overwrite, flush, and bounds tests passed. Only LBAs 64 and 80–82
    changed on the matched fixture. The mismatched disk stayed identical.
  - Timer ticks advanced, the shell responded, and frame, kernel heap,
    and process counts stayed stable. Repeated metadata queries and invalid
    index/output checks passed, including a cross-page write canary.
  - An additional ordinary release ISO boot detected the fixture and
    left every disk byte unchanged.
Observed serial output:
  [paradox] storage: ata-pio primary-master device=0 model="PARADOX PDX009 TEST" blocks=2048 block_size=512 read_only=false flush=true
  [paradox] storage test: read patterns and last LBA: PASS
  [paradox] storage test: invalid requests and boundaries: PASS
  [paradox] storage test: overwrite, flush and neighbors: PASS
  [paradox] storage test: repeated I/O, timer progress, no leaks: PASS
  [paradox] storage test: PASS
  Disk 0 (PARADOX PDX009 TEST), 2048 blocks x 512 bytes, read-write, flush supported
Known limitations and hardware assumptions:
  One primary-master legacy PIO target, 512-byte sectors, LBA28 (128 GiB),
  and at most 128 blocks per request. A hardware failure can leave a partial
  transfer. Timed-out controllers require a reboot. The QEMU suite covers
  real I/O, absence, invalid requests and fixture mismatch. Controller
  stalls and concurrent channel contention were reviewed in source.
  PIO uses no new mappings and keeps the PDX-008H VM design. Real-hardware
  verification belongs to the separate PDX-008H checkpoint.
Files changed:
  kernel/src/arch/x86_64/{ata,mod}.rs, kernel/src/storage/{mod,selftest}.rs,
  kernel/Cargo.toml, kernel/src/{main,syscall}.rs, abi/src/lib.rs,
  user/src/{sys.rs,bin/shell.rs,bin/utest.rs}, tools/{build-image.sh,test-storage.py},
  docs/{storage,syscalls,userspace}.md, README.md, AGENTS.md.
Recommended next step:
  Review the PDX-009 branch. The project manager must clear the PDX-008H
  real-hardware checkpoint before integrating storage.
```

```text
Milestone: PDX-008HH — Fully higher-half kernel (QEMU portion)
Branch: agent/hark/pdx-008hh-higher-half-kernel
  (from agent/hark/pdx-008h-address-space-hardening @ dce8e2b)
Implemented (design: docs/memory.md "Higher-half kernel (PDX-008HH)"):
- linker.ld: KERNEL_VMA = 0xffffffff80000000; only .boot (MB2 header,
  32-bit trampoline, boot GDT) linked at physical 1 MiB; .text/.rodata/
  .data/.bss at KERNEL_VMA + phys with AT() load addresses (GRUB loads by
  p_paddr; entry 0x100018 stays low). -C code-model=kernel.
- boot.s: uses linker *_phys symbols with paging off; maps phys 0..1 GiB
  twice from one P2 (identity P4[0]->P3low[0], high P4[511]->P3high[510]);
  4 boot page-table frames; movabs to higher-half stack and _start.
- KernelLayout now physical (kernel_phys()); kspace maps image frame P at
  KERNEL_VMA+P in P4[511], skips bootstrap slot 511 when sharing, leaves the
  kernel lower half empty; reclaims 16 KiB of boot tables.
- User address spaces copy only P4[256..511] (slot 0 no longer copied).
- vm::map_page/unmap_page also refuse >= KERNEL_VMA.
- Fixed a rare scheduler self-test race: idle now reclaims the boot stack
  with interrupts off (seen once: frame count changed under the lifecycle
  check).
- Tests updated: address-space test (lower half empty, image slot 511,
  16 KiB / 4 frames), memory test (kernel at KERNEL_VMA pre-harden),
  user-fault S reads 0xffffffff80100000 (#PF 0x5), utest attack 16 cases
  (adds old-image read of 0x100000; kernel-read now the high image),
  bad-pointer adds the high image.
Verified: fmt, clippy (debug/release, all features), full suite debug +
  release SUITE fail=0 in QEMU (incl. 128 MiB/2 GiB/5 GiB, bare-metal power
  path, identity-fault).
Real hardware: NOT tested. Hardware ISOs prepared for the PDX-008H laptop.
Not done / out of scope: MAXPHYADDR, >4 GiB allocation, PAT (PDX-008M);
  1 GiB still the only early identity window; no storage work.
Recommended next step: owner boots the PDX-008HH hardware ISO on the same
  i5-2520M laptop with docs/hardware-checkpoint.md; then manager review.
```

```text
Milestone: PDX-008M — Memory + CPU platform modernization (QEMU portion,
  amended per the manager's independent-review amendment A1-A16)
Branch: agent/hark/pdx-008m-memory-modernization
  (from agent/hark/pdx-008hh-higher-half-kernel @ b01c852)
Design and requirement map: docs/memory.md "Memory + CPU platform
  modernization" (sections A1-A14, verification, limitations).
New files: arch/x86_64/{cpu,tlb}.rs, memory/{memtype,mmio,modern,torture}.rs,
  tools/test-memory-modern.py.
Amendment status: A1-A16 implemented (A9 accessors u8/u32/u64; A11 checked
  at runtime in release too; A15 tests in modern.rs/torture.rs; A16 nothing
  out-of-scope added). No HARD requirement left unmet in QEMU.
Verified (QEMU only): fmt, clippy debug/release/all-features, user
  fmt/clippy, full suite debug + release SUITE fail=0 incl.
  test-memory-modern (128 MiB, 5 GiB at 40/36/39-bit MAXPHYADDR, 8 GiB
  +pdpe1gb); release 16 GiB +pdpe1gb (0 x 1 GiB pages, highest frame
  0x440000000).
PDX-009 compatibility: temporary local merge (not pushed) clippy clean,
  test-storage.py PASS debug + release; conflicts only kernel/src/main.rs
  (storage::init() before checkpoint 7), README.md, docs/syscalls.md.
Real hardware: NOT tested.
Not done / out of scope: >512 GiB direct map, MTRRs, SMP, APIC, ACPI parser,
  IOMMU, PCI/AHCI/NVMe/VirtIO, filesystem, networking, graphics, LA57.
Recommended next step: manager review; PDX-008HH hardware re-test on the
  i5-2520M; then a PDX-008M hardware ISO for a bounded memory smoke test.
```

```text
Milestone: PDX-009 — Storage continuation on PDX-008M
Branch: agent/codex/pdx-009-storage-008m
Base: 780eb44ed2e81887f753bed92ca79fccf85fe06f
Transplants: a85dcdaf -> b554602, 159cd552 -> 7e1afdd, fa0ea330 -> ba80e73.
Integration: ABI v3 and MEMINFO stay intact. STORAGE_INFO occupies slot 23.
  ATA starts before checkpoint 7 and only probes under QEMU TCG. The
  PDX-008M memory and hardware-checkpoint code remain as reviewed.
Verification (2026-12-06): ran the README PDX-002 through PDX-009 matrix.
  Kernel and userspace formatting, debug and release builds, and strict
  Clippy passed. All 20 QEMU checks passed per profile with QEMU 8.2.2 TCG,
  including the 16 GiB guest with 1 GiB capability and zero 1 GiB leaves.
  Storage passed on the matching disk, with no disk, with a mismatched
  signature, and with a matching disk and the hypervisor bit hidden.
  Only LBAs 64 and 80–82 changed on the matching TCG test fixture.
  Both the mismatched disk and the hardware-default simulation kept every
  byte. A normal release ISO also detected the matching disk without writes.
Hardware gate: MTRR preflight and the laptop checkpoint remain pending.
  Use the storage-free PDX-008M candidate for that run. Integrate PDX-009
  only after the manager clears the physical checkpoint.
```

### Coordination rules

1. Work from the latest verified predecessor milestone.
2. One milestone, one branch, one primary owner.
3. Do not merge into `main` without explicit owner/manager approval.
4. Before starting a blocked task, verify the predecessor branch/commit is available and tested.
5. If an implementation decision changes an interface another queued task depends on, update this section before continuing.
6. Record exact build/test commands and observed results in the handoff.
7. If a task cannot meet its acceptance gate, stop and report the blocker instead of widening scope.
8. Cloudflare/conake.com deployment work is currently **out of scope** for kernel milestones.

### Handoff format

When an agent finishes a milestone, add a short handoff entry here or in the milestone PR/commit notes containing:

```text
Milestone:
Branch:
Head commit:
Implemented:
Build command:
Run/test command:
Observed result:
Known limitations:
Files changed:
Recommended next step:
```

The project manager will review the actual branch before marking the next task READY.

## Current repository layout

```text
.
├── .cargo/
│   └── config.toml
├── abi/                     # paradox-abi: syscall numbers/structs shared with userspace (PDX-008)
│   └── src/lib.rs
├── boot/
│   └── grub/grub.cfg        # temporary Multiboot2 loader config (GRUB)
├── kernel/
│   ├── Cargo.toml
│   ├── build.rs             # builds user/, packs PXI1 images, embeds the registry (PDX-008)
│   ├── linker.ld
│   └── src/
│       ├── arch/
│       │   ├── mod.rs
│       │   └── x86_64/
│       │       ├── ata.rs    # polled ATA PIO primary master (PDX-009)
│       │       ├── boot.s   # Multiboot2 header + 32->64-bit trampoline
│       │       ├── gdt.rs
│       │       ├── context.rs # thread context switch + trampoline (PDX-006)
│       │       ├── interrupts.rs
│       │       ├── interrupts.s
│       │       ├── mod.rs
│       │       ├── paging.rs  # x86_64 page-table mechanics (PDX-004)
│       │       ├── pic.rs
│       │       ├── pit.rs
│       │       ├── port.rs
│       │       ├── power.rs   # QEMU ACPI power-off, 8042 reset (PDX-008)
│       │       └── ps2.rs
│       ├── boot/
│       │   ├── mod.rs
│       │   └── multiboot2.rs  # boot-protocol adapter -> Paradox RegionList
│       ├── heap/
│       │   ├── mod.rs         # fixed mapped heap and GlobalAlloc
│       │   └── selftest.rs    # boot heap checks and deliberate OOM
│       ├── console.rs         # VGA terminal + COM2 mirror, TTY line discipline (PDX-008)
│       ├── keyboard.rs        # scancode decoders (PDX-003 log + PDX-008 console keys)
│       ├── main.rs
│       ├── memory/
│       │   ├── frame.rs       # 4 KiB bitmap frame allocator
│       │   ├── map.rs         # Paradox memory map (RegionKind)
│       │   ├── mod.rs         # init, physical window, public API
│       │   ├── selftest.rs    # deterministic boot memory checks
│       │   └── vm.rs          # arch-neutral map/unmap/translate
│       ├── process/
│       │   ├── mod.rs         # processes, table, spawn/exit/wait/kill, BRK (PDX-007/008)
│       │   ├── demo.rs        # PDX-007 fixed-layout ring-3 demo
│       │   ├── handle.rs      # per-process handle tables (PDX-008)
│       │   ├── image.rs       # embedded program registry, PXI1 parser (PDX-008)
│       │   └── pipe.rs        # bounded blocking pipes (PDX-008)
│       ├── sched/
│       │   ├── mod.rs         # round-robin scheduler, thread API (PDX-006)
│       │   ├── selftest.rs    # boot scheduler checks, stack-overflow test
│       │   ├── stack.rs       # guarded kernel stacks
│       │   └── wait.rs        # wait queues (PDX-008)
│       ├── storage/
│       │   ├── mod.rs         # block interface and device registry
│       │   └── selftest.rs    # disposable-disk fixture checks
│       ├── vfs/
│       │   ├── mod.rs         # PDX-010 mount, path, file and directory API
│       │   └── disk.rs        # PDX-010 sector format and metadata validation
│       ├── syscall.rs         # INT 0x80 ABI v1 (PDX-007) + v2/v3 additions
│       ├── serial.rs
│       ├── sync.rs            # interrupt-safe spin lock
│       └── vga.rs
├── docs/
│   ├── heap.md                # PDX-005 heap design, bounds, and tests
│   ├── memory.md              # PDX-004 design, migration plan, assumptions
│   ├── processes.md           # PDX-007 process model, ring 3, CR3/RSP0
│   ├── scheduler.md           # PDX-006 threads, scheduling, wait queues
│   ├── storage.md             # PDX-009 design, errors, and test fixture
│   ├── filesystem.md          # PDX-010 on-disk format, VFS and disposable fixture
│   ├── syscalls.md            # syscall ABI v3
│   └── userspace.md           # PDX-008 init, libparadox, console, shell, limits
├── tools/
│   ├── build-image.sh
│   ├── run-qemu.sh
│   ├── test-boot.sh
│   ├── test-heap.py
│   ├── test-interrupts.py
│   ├── test-memory.py
│   ├── test-processes.py
│   ├── test-scheduler.py
│   ├── test-shell.py          # PDX-008 interactive QEMU session (QMP keyboard, COM2)
│   ├── test-storage.py        # PDX-009 disposable ATA disk and shell checks
│   └── test-filesystem.py     # PDX-010 disposable filesystem persistence/safety checks
├── user/                      # userspace workspace: libparadox + registry programs (PDX-008)
│   ├── Cargo.toml
│   ├── link.ld
│   └── src/{lib.rs,sys.rs,io.rs,process.rs,time.rs,alloc_impl.rs,bin/*.rs}
├── .gitignore
├── AGENTS.md
├── Cargo.lock
├── Cargo.toml
├── README.md
└── rust-toolchain.toml
```

Expected future top-level areas may include:

```text
boot/
kernel/
drivers/
userspace/
services/
shell/
apps/
packages/
tools/
docs/
```

Do not create large empty directory trees merely to make the project look complete.

## Architecture direction

The intended high-level architecture is:

```text
Firmware / UEFI
      ↓
Paradox boot layer
      ↓
Paradox Kernel
 ├── CPU / interrupts
 ├── physical memory
 ├── virtual memory
 ├── kernel heap
 ├── scheduler
 ├── processes / threads
 ├── syscalls
 ├── IPC
 ├── device manager
 ├── drivers
 ├── filesystems
 └── networking
      ↓
Paradox system services
      ↓
Paradox graphical compositor
      ↓
Paradox Shell
      ↓
Paradox applications
```

Prefer a small, understandable architecture over premature complexity.

## Development order

Unless the project owner explicitly changes priorities, work roughly in this order:

1. Make the kernel reliably boot in QEMU.
2. Establish serial/debug output.
3. Handle CPU exceptions safely.
4. Implement interrupt handling and timer support.
5. Implement physical memory management.
6. Implement virtual memory/page-table management.
7. Add a kernel heap.
8. Add keyboard/input support.
9. Add a basic scheduler.
10. Add processes/threads and a syscall boundary.
11. Establish userspace.
12. Add storage and filesystem support.
13. Add framebuffer graphics.
14. Build a compositor/window system.
15. Build Paradox Shell.
16. Build application/package infrastructure.
17. Build Paradox Hub.
18. Expand hardware drivers and real-machine support.

Do not jump directly to a fake desktop UI and describe it as an operating system milestone when the underlying kernel milestone is incomplete.

## Near-term milestone

The PDX-005 reference boot flow is:

```text
QEMU starts
   ↓
boot layer loads the Paradox kernel
   ↓
kernel entry point executes
   ↓
debug output is visible
   ↓
IDT loads and breakpoint returns
   ↓
memory management and the heap initialize and pass their self-tests
   ↓
timer and keyboard IRQs wake the CPU from HLT
```

A milestone counts as complete only when there is a reproducible build/run command and the result has been tested.

## Build

The current source targets bare-metal x86_64 Rust.

Kernel build, bootable image, and QEMU test (details in README.md):

```bash
cargo build
tools/build-image.sh
tools/test-boot.sh
tools/test-interrupts.py
tools/test-memory.py
tools/test-heap.py
tools/test-scheduler.py
tools/test-processes.py
tools/build-image.sh debug --user-fault
python3 tools/test-processes.py --user-fault
```

If the build process changes, update both `README.md` and this file when appropriate.

Do not invent a successful QEMU, ISO, UEFI, or hardware test result. Record tests exactly as performed.

## Code rules

- Prefer safe Rust where practical.
- Keep `unsafe` blocks small and explain why they are required.
- Avoid hidden global state when a clearer abstraction is available.
- Keep architecture-specific code separated from architecture-neutral code as the project grows.
- Do not add dependencies casually, especially inside the kernel.
- The kernel must remain compatible with a freestanding environment.
- Do not use `std` in kernel code.
- Treat compiler warnings as problems to investigate rather than wallpaper.
- Keep commits focused.
- Prefer readable code over clever code.
- Do not add generated binaries, disk images, ISO images, or build artifacts to Git unless explicitly requested.

## Dependency policy

Third-party crates are allowed only when they make sense for a freestanding OS and do not quietly turn Paradox into a wrapper around another OS.

Before adding a major dependency, consider:

- Does it support `no_std`?
- Is it actively maintained?
- Does it hide important kernel behavior we are supposed to own?
- Can it be replaced later?
- Is the dependency worth the attack surface and maintenance cost?

Low-level functionality that defines Paradox itself should gradually be owned by this project.

## Boot policy

A third-party bootloader may be used during early development if it accelerates bringing up the kernel.

If one is used:

- Keep the bootloader isolated from the kernel.
- Document which boot protocol/data structures are relied upon.
- Do not describe the bootloader as the Paradox kernel.
- Keep open the option of replacing it with a Paradox-controlled boot path later.

## Graphics direction

Paradox OS should eventually own its graphical stack.

Long-term, do not depend on X11, Wayland, GNOME, KDE, or a Linux desktop environment as the Paradox desktop.

The intended stack is approximately:

```text
framebuffer / GPU driver
        ↓
Paradox graphics primitives
        ↓
Paradox compositor
        ↓
Paradox Shell
        ↓
apps
```

Early framebuffer experiments are acceptable before GPU acceleration exists.

## Application platform direction

The long-term application system is expected to include:

- Paradox-native applications.
- A package format, tentatively `.pdx`.
- A package manager.
- Signed packages.
- App manifests.
- Permissions/capabilities.
- Sandboxing.
- Updates and rollback support.
- Paradox Hub as the graphical app store.

A conceptual package may look like:

```text
example.pdx
├── manifest
├── executable
├── resources/
└── signature
```

The exact format is **not frozen yet**. Do not lock the project into an incompatible package format without explicit approval.

## Compatibility policy

Do not promise native support for:

- Windows `.exe`
- Linux `.deb`
- RPM packages
- AppImage
- Android APKs

Those formats depend on APIs and runtimes Paradox does not currently implement.

Compatibility layers may be explored later, but native Paradox applications come first.

## Security direction

Design security into the architecture rather than bolting it on after applications exist.

Future work should consider:

- user/kernel isolation
- least privilege
- capability or permission-based access
- executable/package signatures
- memory protection
- process isolation
- secure IPC
- update verification
- sandboxing
- measured/secure boot possibilities

Do not weaken memory safety or privilege boundaries merely to make a demo easier.

## Branch and Git workflow

Default branch: `main`

`dev/paradox-kernel-current` carries PDX-002 through PDX-008 at
`1e47ed139c2fe9f9bc5fd478470429246101fcce`. PDX-009 continues from the
reviewed PDX-008M hardware-safety tip. The manager must clear the PDX-008M
real-hardware checkpoint before PDX-009 integration. Keep the milestone
branches as historical references.

Treat `main` as the stable integration branch.

For substantial work:

1. Inspect the current branch and repository state.
2. Work on a development/feature branch.
3. Build and test.
4. Document what was actually verified.
5. Commit with a focused message.
6. Merge to `main` only when requested or when the project's established workflow explicitly permits it.

Never rewrite repository history, force-push, delete branches, publish releases, or change repository visibility unless explicitly instructed.

## Privacy and publication

This is a private project.

**Do not make the repository public.**

Do not:

- change repository visibility
- publish source elsewhere
- create public mirrors
- upload private source to unrelated services
- create public releases

unless the project owner explicitly requests it.

## Documentation honesty

Documentation must distinguish among:

- planned
- implemented
- compiled
- tested in emulator
- tested on real hardware
- production-ready

These are not interchangeable.

For example, writing a keyboard driver is not the same as verifying keyboard interrupts in QEMU. Compiling a kernel ELF is not the same as booting an OS image.

## What AI agents should do before coding

Before making a non-trivial change:

1. Read `README.md`.
2. Read this `AGENTS.md`.
3. Inspect the relevant source files.
4. Inspect the current branch and recent changes.
5. Identify the smallest useful milestone.
6. Make the change.
7. Build/test what can actually be tested.
8. Report exact results and remaining limitations.

Do not fabricate missing context.

## What AI agents should avoid

Avoid:

- replacing the project with a Linux distro
- giant speculative rewrites
- fake implementations that only draw UI mockups
- claiming untested hardware support
- adding hundreds of dependencies
- committing build artifacts
- changing product identity
- exposing private source
- silently changing architecture decisions
- implementing ten subsystems at once
- deleting working bootstrap code without a verified replacement

## Product vision

Paradox OS is intended to become a distinctive desktop operating system rather than a themed clone of an existing one.

Potential long-term areas include:

- Paradox Shell
- workspaces/modes
- native system services
- Paradox Terminal
- Paradox Files
- Paradox Settings
- Paradox Hub
- native app SDK
- package signing and sandboxing
- optional system-level AI features

These are roadmap ideas, not claims about current functionality.

## Golden rule for future agents

**Make one real layer work before pretending the next five layers exist.**

The project should grow from a booting kernel into an operating system through verified milestones, not screenshots and optimistic README checkboxes.

---

Milestone: PDX-008H — real-hardware checkpoint preparation (Hark, 2026-12-05)

Scope: prepare the physical smoke test only. No hardware has been booted
yet; nothing here is a hardware result. PDX-009 stays unmerged and gated.

Implemented:
- `kernel/src/diag.rs`: nine numbered boot checkpoints (`[ OK ] N/9`) on
  the VGA screen and COM1 (`[paradox] checkpoint N/9: ...`): entry,
  CPU tables/PIC/PIT/PS2, memory, heap, address space, scheduler, ring 3,
  init, shell. Fatal exceptions and panics now paint a red fatal screen on
  VGA rows 22-24 (vector, error, RIP, CR2 or panic message, last
  checkpoint), so a machine without serial is still diagnosable.
- `arch/x86_64/platform.rs`: CPUID hypervisor detection (QEMU TCG/KVM vs
  bare metal vs other) and CPU brand string, shown on screen and console.
- `power::shutdown` writes the QEMU PM1a ports only under QEMU/KVM. On other
  platforms shutdown halts with "System halted. It is safe to turn the
  power off." (no ACPI yet).
- PS/2 init failure no longer panics: boot continues to the shell without
  keyboard and reports `NO PS/2 KEYBOARD`, so the run records how far it got.
- `docs/hardware-checkpoint.md`: images, USB writing on Linux Mint, firmware
  settings (Secure Boot off, CSM/Legacy on, USB legacy support), expected
  screens, 19 shell checks, failure table, hardware assumptions, results form.

Tests:
- `tools/test-shell.py` checks checkpoints 1-9 in order and the platform
  line; new `--bare-metal` mode (QEMU `-cpu qemu64,hypervisor=off`): shutdown
  must halt with the message and QEMU must see no power-off.
- `tools/test-address-space.py --identity-fault` reads the VGA buffer and
  checks the red fatal screen and checkpoint 5.
- Full suite debug + release: fail=0 (fmt, build 0 warnings, clippy, user
  fmt/clippy, PDX-002..008, shell shutdown/reboot/bare-metal, PDX-008H
  address space 128M/2G/5G, all fault tests).
- Release ISO also booted to checkpoint 9 in QEMU from an emulated USB
  stick (usb-storage) and as a raw hard disk (hybrid MBR image).

Next: project owner runs `docs/hardware-checkpoint.md` on one sacrificial
BIOS/CSM-capable x86_64 machine and sends the results form + photos;
manager reviews. Only after a pass: merge PDX-008H, then PDX-009; Codex
gets PDX-010.

