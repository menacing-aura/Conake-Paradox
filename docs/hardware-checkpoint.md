# PDX-008H real-hardware checkpoint

Status: test build and checklist prepared (Hark, 2026-12-05). **Not yet run
on real hardware.** Nothing in this document is a hardware result until the
results form at the end is filled in from an actual boot.

Goal (AGENTS.md, PDX-008H): on one sacrificial x86_64 machine, reach
kernel entry → interrupts → memory → scheduler → init → shell, **or** record
the first verified hardware blocker with diagnostics. This is a smoke test,
not a driver milestone: do not fix hardware problems during the run, record
them.

## What is in the test build

The images are the normal PDX-008H kernel (same code as QEMU), plus
hardware-checkpoint aids added for this run:

- **On-screen checkpoints.** Every boot stage prints a green
  `[ OK ] N/9 ...` line on the VGA screen (COM1 gets the same lines), so no
  serial cable is needed. A hang means: the last green line is the last
  stage that worked.

  | # | Stage | Proves |
  |---|---|---|
  | 1 | kernel entry (long mode, Rust) | GRUB loaded the kernel, 32→64-bit trampoline, VGA text |
  | 2 | CPU tables, PIC, PIT, PS/2 | GDT/TSS/IDT, breakpoint trap, legacy PIC/PIT, i8042 (says `NO PS/2 KEYBOARD` if absent) |
  | 3 | memory map + frame allocator | firmware memory map parsed, allocator self-test (shows usable MiB) |
  | 4 | kernel heap | heap mapping + self-test |
  | 5 | kernel address space (direct map) | CR3 switch onto the PDX-008H root, identity map retired |
  | 6 | scheduler (timer preemption) | PIT IRQs, context switches, guarded stacks |
  | 7 | ring-3 processes + syscalls | user mode, private address spaces, faults isolated |
  | 8 | paradox-init (PID 1) | (printed on the console screen) |
  | 9 | Paradox Shell | (printed on the console screen) |

  After checkpoint 7 the console clears the screen and prints the boot
  summary, `Platform: ...`, `CPU: ...` and `Boot checkpoints 1-7 passed`,
  then init and the shell.
- **Fatal screen.** A CPU exception or kernel panic paints the bottom three
  rows red: what happened (vector, error code, RIP, CR2 or the panic
  message) and `Last checkpoint N/9 (...)`. Photograph it.
- **Platform line.** Row 2 of the first screen shows `bare metal (no
  hypervisor bit)` and the CPU brand string.
- **Safe power-off.** The QEMU power-off ports (0x604/0xB004) are written
  only when CPUID says QEMU/KVM. On real hardware `shutdown` stops all
  processes and prints `System halted. It is safe to turn the power off.`
  (there is no ACPI power-off yet). Hold the power button afterwards.
- **No PS/2 → still boots.** A machine without a working i8042 continues to
  the shell (no input) instead of panicking, so the run still records how far
  it got.

The build does **not** read or write any disk (there is no storage driver
in PDX-008H; PDX-009 is not included), does not touch ACPI, and changes no
firmware settings. Everything lives in RAM; pulling the USB stick and
rebooting returns the machine to normal.

## You need

- One x86_64 PC or laptop you are willing to experiment on (64-bit Intel or
  AMD). Its firmware must offer **Legacy / CSM / BIOS boot**: Paradox boots
  through BIOS GRUB only (no UEFI loader yet). Many machines from about
  2020 on are UEFI-only; check the firmware setup first.
- A USB stick (any size ≥ 64 MB). **It will be erased.**
- Ideally a PS/2 or USB keyboard plugged straight in (no hub), and the
  firmware option "USB legacy support" enabled.
- A phone to photograph the screen.
- Optional: a real COM1 port with a null-modem cable to another computer
  (38400 baud, 8N1), e.g. `screen /dev/ttyUSB0 38400`, for the full log.

## Images

Use the **release** image first. Use the debug image only if release fails
(same checkpoints, slower, adds `panic-test`).

| File | Profile | SHA-256 |
|---|---|---|
| `paradox-hw-release.iso` | release | see `SHA256SUMS` next to the images |
| `paradox-hw-debug.iso` | debug | see `SHA256SUMS` |

Rebuild from the PDX-008H branch with:

```bash
tools/build-image.sh release && cp target/paradox.iso paradox-hw-release.iso
tools/build-image.sh debug   && cp target/paradox.iso paradox-hw-debug.iso
sha256sum paradox-hw-*.iso
```

The ISOs are hybrid (MBR + El Torito) images made by `grub-mkrescue`, so
the same file boots from CD or USB in BIOS/CSM mode.

## Step 1: write the USB stick (Linux Mint)

1. Check the download: `sha256sum paradox-hw-release.iso` must match
   `SHA256SUMS`.
2. Easiest: right-click the ISO → **Make bootable USB stick** (Mint's USB
   Image Writer), pick the stick, **Write**.
3. Or by terminal. Find the stick (check SIZE and that it is not your
   system disk):
   ```bash
   lsblk -o NAME,SIZE,MODEL,TRAN
   sudo dd if=paradox-hw-release.iso of=/dev/sdX bs=4M conv=fsync status=progress
   ```
   `/dev/sdX` is the whole stick (e.g. `/dev/sdb`), not a partition.
   A wrong device here erases that disk.

## Step 2: firmware settings on the test machine

1. Enter setup (usually F2, Del, F10 or Esc at power-on).
2. Disable **Secure Boot**.
3. Enable **CSM / Legacy boot** (sometimes "Launch CSM", "Legacy Support",
   "Boot mode: Legacy" or "UEFI + Legacy").
4. Enable **USB legacy support** (needed for USB keyboards).
5. Save. Write down what you changed so you can undo it.

## Step 3: boot

1. Insert the stick, power on, open the one-time boot menu (often F12, F11,
   F10, F8 or Esc) and pick the stick's **legacy/non-UEFI** entry (it may be
   listed without "UEFI:" in front).
2. GRUB starts with no menu delay and loads the kernel immediately.
3. Watch the screen. Photograph it:
   - the first screen with the checkpoint list (before it clears),
   - the console boot summary,
   - any red fatal screen or any screen that stays frozen > 30 s.

What you should see first:

```text
CONAKE PARADOX OS
bare metal (no hypervisor bit) | <your CPU>
Paradox Kernel v0.0.1

Kernel entered successfully.

Boot checkpoints (full log on COM1):

Memory: N MiB usable.

[ OK ] 1/9 kernel entry (long mode, Rust)
[ OK ] 2/9 CPU tables, PIC, PIT, PS/2: keyboard ready
...
[ OK ] 7/9 ring-3 processes + syscalls
```

then the console screen ending in:

```text
Platform: bare metal (no hypervisor bit)
CPU: <your CPU>
Boot checkpoints 1-7 passed

Starting paradox-init...
[ OK ] 8/9 paradox-init (PID 1)
...
[ OK ] 9/9 Paradox Shell: pid N
Paradox Shell 0.1
paradox>
```

## Step 4: shell checks (if the prompt appears)

Type each command and note pass/fail. Expected output in brackets.

| # | Command | Expect |
|---|---|---|
| 1 | `help` | command list |
| 2 | `version` / `uname -a` | v0.0.1, ABI v2 (ABI v3 and "PDX-008M" on PDX-008M images), x86_64 |
| 3 | `sysinfo` | ABI v2 (v3 on PDX-008M: also a Physical RAM line), process count |
| 4 | `mem` | usable/free KiB roughly matches the machine's RAM below 4 GiB (PDX-008M: all RAM, plus `RAM discovered/managed`, MAXPHYADDR 36 expected on the i5-2520M, and free per zone; write all three lines down) |
| 5 | `uptime`, wait 60 s by a clock, `uptime` | difference ≈ 60 s (timer accuracy) |
| 6 | `ps` / `threads` | init (PID 1), shell, idle |
| 7 | `hello world` | "Hello from Paradox userspace! ... ring 3", arg 1: world |
| 8 | `calc 2*(3+4)-10/5` | `= 12` |
| 9 | `hello one two \| wc` | `3 lines, ...` |
| 10 | `procdemo` | pipe carried bytes, status sum 6 |
| 11 | `utest isolation` | `PASS` |
| 12 | `utest attack` | 17 lines on PDX-008M, 16 on PDX-008HH, 15 on PDX-008H images, `utest attack: PASS` |
| 13 | `crash-test`, then `echo $?` | `Process N crashed: page fault at 0x0 ...`, then `142`; shell survives |
| 14 | `utest spawnloop 20` | `free frames X -> X, kernel heap Y -> Y bytes: PASS` |
| 15 | `utest spin`, then Ctrl+C | program ends, prompt returns |
| 16 | Keyboard | Shift and Caps Lock letters, `!@#`, Backspace, ←/→, ↑ (history), Ctrl+L clears |
| 17 | `bench` | `bench: 2000 syscalls ...` (write down the number) |
| 18 | `reboot` | machine restarts (8042 reset). Boot the stick again. |
| 19 | `shutdown` | "System halted. It is safe to turn the power off." Then hold the power button. |

## If it stops

| What you see | Likely stage | Record |
|---|---|---|
| Firmware says no bootable device / skips the stick | firmware, CSM off or stick written wrong | firmware model, boot mode, how the stick was written |
| GRUB error text | GRUB / Multiboot2 | exact text |
| `PDX BOOT ERR: M` (white on red, top left) | trampoline: not loaded by Multiboot2 | photo |
| `PDX BOOT ERR: L` | CPU has no long mode (not x86_64) | CPU model |
| Black screen, nothing after GRUB, or instant reboot loop | before checkpoint 1 (trampoline / early triple fault) | photo, how long until reboot |
| Last line `[ OK ] N/9` and frozen | stage N+1 hangs | photo, wait 2 min first |
| Red rows at the bottom | fatal exception / panic in the shown stage | photo (vector, err, rip, cr2, last checkpoint) |
| `NO PS/2 KEYBOARD` or no typing at the prompt | i8042 / USB legacy emulation | keyboard type and port, USB legacy setting |
| `reboot` does nothing | 8042 reset unsupported | note it; power-cycle by hand |

Do not try fixes during the run beyond the firmware settings above. One
clean record of the first blocker is the deliverable.

## Hardware assumptions under test

BIOS/CSM boot through GRUB2 Multiboot2; VGA text mode at 0xB8000; legacy
8259 PIC and 8254 PIT; i8042 PS/2 keyboard (or USB legacy emulation);
COM1 at 0x3F8 (optional); NX and CR0.WP available; firmware memory map with
usable RAM below 4 GiB for the frame allocator on PDX-008H/HH (PDX-008M
allocates RAM above 4 GiB too and programs IA32_PAT with CR0.CD/WBINVD;
PDX-008M maps the IOAPIC range for metadata-only verification on hardware,
with active register access restricted to QEMU TCG);
single CPU (APs stay parked by firmware); no
ACPI, APIC, HPET, PCI, USB or storage drivers.

## PDX-008M memory smoke (only after PDX-008M passes manager review)

A separate PDX-008M hardware ISO will be prepared after review. On the
i5-2520M (8 GiB, so RAM above 4 GiB exists), the first run is strictly
observational and RAM-only for the PDX-008M memory/CPU checks. Existing
early-boot VGA/serial output and PIC/PIT/PS/2 initialization remain unchanged;
firmware and GRUB must read the USB boot medium to load the kernel.

- The kernel performs no disk I/O; no storage driver is included.
- No MTRR writes. PAT initialization follows the documented PAT sequence;
  MTRRs remain as configured by firmware.
- No DMA is started; the synthetic DMA-contract test touches only
  kernel-owned RAM buffers and does not program a device.
- No PCI probing or peripheral-device register reads are added by the
  PDX-008M checks.
- No active MMIO register access: the IOAPIC range is mapped and its
  translation, permissions and memory-type reservation are inspected, then
  unmapped without reading IOWIN, writing IOREGSEL, or substituting another
  register. Active IOAPIC volatile access is limited to positively identified
  QEMU TCG.
- No intentional ring-0 fault in the normal boot. Kernel text/rodata
  read-only aliases are verified by page-table/PTE audits; a kernel #PF would
  be fatal and is not part of this hardware run.

Extra things to record:

- COM1 or a photo of boot telemetry: MAXPHYADDR (expect 36 bits), linear
  width, NX/PAT/PGE/1 GiB-page capabilities (1 GiB pages detected but unused),
  CR0.WP/CD/NW, EFER.NXE, raw IA32_PAT, direct-map 2 MiB/4 KiB/1 GiB leaf
  counts (1 GiB count must be zero), managed limit, highest managed frame,
  Normal-zone size, and AP trampoline physical page.
- Firmware MTRR ranges are not inspected by the kernel or proven by QEMU.
  Before physical validation, compare effective MTRR ranges with planned
  2 MiB direct-map spans and record uncertainty or any real conflict.
- `memory: zones: ... Normal N KiB` (Normal must be non-zero with 8 GiB).
- That checkpoint 5 (address space) passes: the PDX-008M self-test (PAT,
  >4 GiB frame, zones, contiguous, mapping-only MMIO audit, page-table audit,
  and firmware-map torture) runs right before it; a failure shows the red
  panic rows.
- COM1/photo of the `MMIO mapping-only validation` and mapping metadata
  lines, showing UC, supervisor, NX, no direct-map alias, reservation checks
  and release. There is intentionally no IOAPIC version read on hardware.
- `mem` lines 2-3 (discovered/managed/highest/MAXPHYADDR, free per zone).
- `utest attack` (17 lines), `utest spawnloop 20`, `reboot`, `shutdown`.

## Results form (copy, fill in, send back)

```text
PDX-008H real-hardware result
Date/time:
Tester:
Image: paradox-hw-release.iso / paradox-hw-debug.iso   SHA-256 matched: yes/no
Machine (make, model, year):
CPU (from the platform line or spec sheet):
RAM:
Firmware (vendor/version), boot mode used (Legacy/CSM):
Secure Boot off: yes/no    USB legacy support on: yes/no
Keyboard (PS/2 / USB / laptop built-in):
Display (built-in / VGA / HDMI / DP):
Serial log captured: yes/no

Highest checkpoint reached (0-9):
  1 entry [ ]  2 interrupts [ ]  3 memory [ ] (MiB usable: )
  4 heap [ ]   5 address space [ ]  6 scheduler [ ]  7 ring 3 [ ]
  8 init [ ]   9 shell [ ]
Platform line text:
Fatal screen text (if any, all three red rows):
Hang (last checkpoint, waited how long):

Shell checks 1-19 (pass/fail + notes):
uptime over 60 s measured:
bench number:
reboot worked: yes/no      shutdown message shown: yes/no

Photos attached: (list)
Anything else odd:
```
