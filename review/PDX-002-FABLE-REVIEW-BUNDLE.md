# Conake Paradox OS — PDX-002 Fable Review Bundle

Private review bundle for milestone **PDX-002**.

Repository: `menacing-aura/Conake-Paradow-main-to-ai-agents--don-t-make-repo-public-`
Branch: `agent/hark/pdx-002-boot`
Head commit reported by Hark: `5fe4279e46de6fe90d22f2b6f288849fddade91a`

Purpose: independent read-only review of the PDX-002 boot milestone.

## Reported result

- Multiboot2 + GRUB BIOS boot path
- 32-bit bootstrap to x86_64 long mode
- Rust `_start()`
- COM1 serial output
- VGA output
- QEMU build/run/test scripts
- debug and release boot tests reported PASS
- QEMU only; no UEFI or real-hardware claim

## Reviewer instructions

Do not modify code. Audit boot correctness, page-table setup, CR0/CR3/CR4/EFER ordering, GDT/far jump, stack alignment, linker assumptions, Multiboot2 handoff, COM1, unsafe Rust/assembly, GRUB config, and the automated boot test. Identify blockers for PDX-003 interrupts/IDT/TSS and PDX-004 memory management.

Return:
A. VERDICT
B. CRITICAL ISSUES
C. MEDIUM ISSUES
D. MINOR ISSUES
E. PDX-003 BLOCKERS
F. PDX-004 BLOCKERS
G. TEST GAPS
H. FINAL RECOMMENDATION

---


## FILE: kernel/src/arch/x86_64/boot.s

```asm
# Conake Paradox OS - x86_64 Multiboot2 entry trampoline (PDX-002)
#
# GRUB (or any Multiboot2 loader) enters here in 32-bit protected mode with
# paging off, EAX = Multiboot2 magic and EBX = physical address of the
# Multiboot2 boot information structure.
#
# This stub: verifies the Multiboot2 magic, verifies CPU long-mode support,
# identity-maps the first 1 GiB with 2 MiB pages, enables PAE + long mode +
# paging, loads a minimal 64-bit GDT and jumps to the Rust kernel `_start()`.
# The bootloader is only used to load this ELF; everything after this entry
# point is owned by Paradox.

.set MB2_MAGIC,        0xE85250D6
.set MB2_ARCH_I386,    0
.set MB2_BOOT_MAGIC,   0x36D76289

# ---------------------------------------------------------------------------
# Multiboot2 header (must be 8-byte aligned and within the first 32 KiB).
# ---------------------------------------------------------------------------
.section .multiboot2, "a"
.balign 8
mb2_header_start:
    .long MB2_MAGIC
    .long MB2_ARCH_I386
    .long mb2_header_end - mb2_header_start
    .long 0x100000000 - (MB2_MAGIC + MB2_ARCH_I386 + (mb2_header_end - mb2_header_start))
    # end tag
    .short 0
    .short 0
    .long 8
mb2_header_end:

# ---------------------------------------------------------------------------
# 32-bit entry
# ---------------------------------------------------------------------------
.section .text.boot32, "ax"
.code32
.global _paradox_boot32
_paradox_boot32:
    cli
    cld
    movl $boot_stack_top, %esp

    # Save boot handoff values for later kernel milestones (PDX-004 memory map).
    movl %eax, paradox_mb2_magic
    movl %ebx, paradox_mb2_info

    cmpl $MB2_BOOT_MAGIC, %eax
    jne .Lerr_no_mb2

    # CPUID extended function 0x80000001 must exist and report LM (bit 29).
    movl $0x80000000, %eax
    cpuid
    cmpl $0x80000001, %eax
    jb .Lerr_no_lm
    movl $0x80000001, %eax
    cpuid
    testl $(1 << 29), %edx
    jz .Lerr_no_lm

    # P4[0] -> P3, P3[0] -> P2 (present | writable)
    movl $boot_p3, %eax
    orl $0x3, %eax
    movl %eax, boot_p4
    movl $boot_p2, %eax
    orl $0x3, %eax
    movl %eax, boot_p3

    # P2[i] = i * 2 MiB | present | writable | huge  (identity map 0..1 GiB)
    xorl %ecx, %ecx
1:
    movl %ecx, %eax
    shll $21, %eax
    orl $0x83, %eax
    movl %eax, boot_p2(,%ecx,8)
    movl $0, boot_p2+4(,%ecx,8)
    incl %ecx
    cmpl $512, %ecx
    jne 1b

    movl $boot_p4, %eax
    movl %eax, %cr3

    movl %cr4, %eax
    orl $(1 << 5), %eax            # CR4.PAE
    movl %eax, %cr4

    movl $0xC0000080, %ecx         # IA32_EFER
    rdmsr
    orl $(1 << 8), %eax            # EFER.LME
    wrmsr

    movl %cr0, %eax
    orl $((1 << 31) | 1), %eax     # CR0.PG | CR0.PE
    movl %eax, %cr0

    lgdt gdt64_ptr
    ljmp $0x08, $long_mode_entry

# Error path: print "PDX BOOT ERR: <c>" to VGA and halt forever.
.Lerr_no_mb2:
    movb $'M', %al
    jmp .Lerr
.Lerr_no_lm:
    movb $'L', %al
.Lerr:
    movl $0x4F444F50, 0xB8000      # "PD"  white on red
    movl $0x4F204F58, 0xB8004      # "X "
    movl $0x4F524F45, 0xB8008      # "ER"
    movl $0x4F3A4F52, 0xB800C      # "R:"
    movl $0x4F204F20, 0xB8010      # "  "
    movb %al, 0xB8012
    movb $0x4F, 0xB8013
2:
    hlt
    jmp 2b

# ---------------------------------------------------------------------------
# 64-bit entry
# ---------------------------------------------------------------------------
.code64
long_mode_entry:
    xorw %ax, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %fs
    movw %ax, %gs
    movw %ax, %ss
    movabsq $boot_stack_top, %rsp
    xorq %rbp, %rbp
    call _start
3:
    cli
    hlt
    jmp 3b

# ---------------------------------------------------------------------------
# Minimal 64-bit GDT: null + kernel code segment.
# ---------------------------------------------------------------------------
.section .rodata.boot, "a"
.balign 8
gdt64:
    .quad 0
    .quad (1 << 43) | (1 << 44) | (1 << 47) | (1 << 53)
gdt64_ptr:
    .short gdt64_ptr - gdt64 - 1
    .long gdt64

.section .data.boot, "aw"
.balign 4
.global paradox_mb2_magic
paradox_mb2_magic:
    .long 0
.global paradox_mb2_info
paradox_mb2_info:
    .long 0

.section .bss.boot, "aw", @nobits
.balign 4096
boot_p4:
    .skip 4096
boot_p3:
    .skip 4096
boot_p2:
    .skip 4096
boot_stack_bottom:
    .skip 65536
boot_stack_top:

```

## FILE: kernel/src/arch/x86_64/mod.rs

```rust
//! x86_64-specific code: the Multiboot2 boot trampoline and port I/O.

pub mod port;

// The 32-bit -> 64-bit entry trampoline. See boot.s for details.
core::arch::global_asm!(include_str!("boot.s"), options(att_syntax));

extern "C" {
    static paradox_mb2_magic: u32;
    static paradox_mb2_info: u32;
}

/// Multiboot2 magic value and boot-information physical address as handed
/// over by the bootloader (saved by the trampoline before entering Rust).
pub fn multiboot2_handoff() -> (u32, u32) {
    // SAFETY: both statics are written once by the boot trampoline before
    // `_start()` runs and are never written again.
    unsafe {
        (
            core::ptr::read_volatile(&raw const paradox_mb2_magic),
            core::ptr::read_volatile(&raw const paradox_mb2_info),
        )
    }
}

/// Disable interrupts and halt the CPU forever.
pub fn halt_forever() -> ! {
    loop {
        // SAFETY: `cli; hlt` only stops this CPU; no memory is touched.
        unsafe { core::arch::asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

```

## FILE: kernel/src/arch/x86_64/port.rs

```rust
//! Minimal x86 I/O port access.

/// Write one byte to an I/O port.
///
/// # Safety
/// Writing to an arbitrary port can reconfigure hardware; callers must only
/// target ports they own.
pub unsafe fn outb(port: u16, value: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
}

/// Read one byte from an I/O port.
///
/// # Safety
/// Reading some ports has side effects; callers must only target ports they own.
pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    core::arch::asm!("in al, dx", out("al") value, in("dx") port, options(nomem, nostack, preserves_flags));
    value
}

```

## FILE: kernel/src/main.rs

```rust
#![no_std]
#![no_main]

mod arch;
mod serial;
mod vga;

use core::fmt::Write;
use core::panic::PanicInfo;

/// Rust kernel entry point. Called by the Multiboot2 trampoline in
/// `arch/x86_64/boot.s` once the CPU is in 64-bit long mode.
#[no_mangle]
pub extern "C" fn _start() -> ! {
    serial::init();
    serial::write_str("[paradox] _start() reached: Paradox Kernel v0.0.1 (x86_64 long mode)\n");

    let (magic, info) = arch::x86_64::multiboot2_handoff();
    let _ = writeln!(
        serial::Serial,
        "[paradox] multiboot2 magic={:#010x} info={:#010x}",
        magic,
        info
    );

    vga::clear_screen();
    vga::write_line(0, "CONAKE PARADOX OS", vga::Color::Cyan);
    vga::write_line(2, "Paradox Kernel v0.0.1", vga::Color::LightGray);
    vga::write_line(4, "Kernel entered successfully.", vga::Color::LightGreen);
    vga::write_line(
        6,
        "Next: boot protocol, interrupts, memory.",
        vga::Color::DarkGray,
    );
    serial::write_str("[paradox] VGA text output written\n");

    serial::write_str("[paradox] halting\n");
    arch::x86_64::halt_forever()
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    vga::write_line(24, "KERNEL PANIC", vga::Color::LightRed);
    let _ = writeln!(serial::Serial, "[paradox] KERNEL PANIC: {}", info);
    arch::x86_64::halt_forever()
}

```

## FILE: kernel/src/serial.rs

```rust
//! COM1 (16550 UART) serial debug output.

use crate::arch::x86_64::port::{inb, outb};
use core::fmt;

const COM1: u16 = 0x3F8;

/// Initialise COM1 at 38400 baud, 8N1, FIFO enabled.
pub fn init() {
    // SAFETY: COM1 (0x3F8-0x3FF) is owned exclusively by this driver.
    unsafe {
        outb(COM1 + 1, 0x00); // disable UART interrupts
        outb(COM1 + 3, 0x80); // enable DLAB
        outb(COM1, 0x03); // divisor low  (38400 baud)
        outb(COM1 + 1, 0x00); // divisor high
        outb(COM1 + 3, 0x03); // 8 bits, no parity, one stop bit
        outb(COM1 + 2, 0xC7); // enable + clear FIFO, 14-byte threshold
        outb(COM1 + 4, 0x03); // DTR + RTS
    }
}

fn write_byte(byte: u8) {
    // SAFETY: see `init`.
    unsafe {
        // Wait for the transmit holding register to be empty (LSR bit 5).
        while inb(COM1 + 5) & 0x20 == 0 {
            core::hint::spin_loop();
        }
        outb(COM1, byte);
    }
}

pub fn write_str(text: &str) {
    for byte in text.bytes() {
        if byte == b'\n' {
            write_byte(b'\r');
        }
        write_byte(byte);
    }
}

/// `core::fmt` adapter so formatted messages can go to COM1.
pub struct Serial;

impl fmt::Write for Serial {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        write_str(text);
        Ok(())
    }
}

```

## FILE: kernel/src/vga.rs

```rust
use core::ptr::write_volatile;

const WIDTH: usize = 80;
const HEIGHT: usize = 25;
const VGA_BUFFER: *mut u16 = 0xb8000 as *mut u16;

#[allow(dead_code)]
#[derive(Clone, Copy)]
#[repr(u8)]
pub enum Color {
    Black = 0,
    Blue = 1,
    Green = 2,
    Cyan = 3,
    Red = 4,
    Magenta = 5,
    Brown = 6,
    LightGray = 7,
    DarkGray = 8,
    LightBlue = 9,
    LightGreen = 10,
    LightCyan = 11,
    LightRed = 12,
    Pink = 13,
    Yellow = 14,
    White = 15,
}

pub fn clear_screen() {
    for row in 0..HEIGHT {
        for column in 0..WIDTH {
            write_cell(row, column, b' ', Color::Black, Color::Black);
        }
    }
}

pub fn write_line(row: usize, text: &str, foreground: Color) {
    if row >= HEIGHT {
        return;
    }

    for (column, byte) in text.bytes().take(WIDTH).enumerate() {
        write_cell(row, column, byte, foreground, Color::Black);
    }
}

fn write_cell(row: usize, column: usize, byte: u8, foreground: Color, background: Color) {
    if row >= HEIGHT || column >= WIDTH {
        return;
    }

    let color = ((background as u8) << 4) | (foreground as u8);
    let value = ((color as u16) << 8) | byte as u16;
    let offset = row * WIDTH + column;

    unsafe {
        write_volatile(VGA_BUFFER.add(offset), value);
    }
}

```

## FILE: kernel/linker.ld

```ld
ENTRY(_paradox_boot32)

SECTIONS
{
    . = 1M;

    /* Multiboot2 header first so it lands within the first 32 KiB of the file. */
    .boot : ALIGN(8)
    {
        KEEP(*(.multiboot2))
        *(.text.boot32)
    }

    .text : ALIGN(4K)
    {
        *(.text .text.*)
    }

    .rodata : ALIGN(4K)
    {
        *(.rodata .rodata.*)
    }

    .data : ALIGN(4K)
    {
        *(.data .data.*)
    }

    .bss : ALIGN(4K)
    {
        *(COMMON)
        *(.bss .bss.*)
    }

    /DISCARD/ :
    {
        *(.eh_frame)
        *(.comment)
    }
}

```

## FILE: .cargo/config.toml

```toml
[build]
target = "x86_64-unknown-none"

[target.x86_64-unknown-none]
rustflags = [
  # Non-PIE executable linked at 1 MiB so a Multiboot2 loader can place it.
  "-C", "relocation-model=static",
  "-C", "link-arg=-Tkernel/linker.ld",
]

```

## FILE: boot/grub/grub.cfg

```text
set timeout=0
set default=0

menuentry "Conake Paradox OS v0.0.1" {
    multiboot2 /boot/paradox-kernel
    boot
}

```

## FILE: tools/build-image.sh

```bash
#!/usr/bin/env bash
# Build the Paradox kernel and wrap it in a BIOS-bootable ISO (GRUB as the
# temporary Multiboot2 loader). Output: target/paradox.iso
#
# Usage: tools/build-image.sh [debug|release]   (default: debug)
#
# Needs: cargo (toolchain from rust-toolchain.toml), grub-mkrescue,
# grub-file, xorriso, and GRUB's i386-pc modules. On x86 hosts the modules
# come from the grub-pc-bin package (/usr/lib/grub/i386-pc). On non-x86 hosts
# point GRUB_PC_DIR at an extracted copy (see README.md).
set -euo pipefail

cd "$(dirname "$0")/.."
PROFILE="${1:-debug}"
GRUB_PC_DIR="${GRUB_PC_DIR:-/usr/lib/grub/i386-pc}"

if [[ ! -f "$GRUB_PC_DIR/modinfo.sh" ]]; then
    echo "error: GRUB i386-pc modules not found in $GRUB_PC_DIR (set GRUB_PC_DIR)" >&2
    exit 1
fi

if [[ "$PROFILE" == "release" ]]; then
    cargo build --release
else
    cargo build
fi

KERNEL="target/x86_64-unknown-none/$PROFILE/paradox-kernel"
grub-file --is-x86-multiboot2 "$KERNEL" || { echo "error: $KERNEL is not a valid Multiboot2 image" >&2; exit 1; }

ISO_ROOT="target/iso-root"
rm -rf "$ISO_ROOT"
mkdir -p "$ISO_ROOT/boot/grub"
cp "$KERNEL" "$ISO_ROOT/boot/paradox-kernel"
cp boot/grub/grub.cfg "$ISO_ROOT/boot/grub/grub.cfg"

grub-mkrescue -d "$GRUB_PC_DIR" -o target/paradox.iso "$ISO_ROOT" 2>target/grub-mkrescue.log \
    || { cat target/grub-mkrescue.log >&2; exit 1; }

echo "built target/paradox.iso ($PROFILE kernel)"

```

## FILE: tools/run-qemu.sh

```bash
#!/usr/bin/env bash
# Boot target/paradox.iso in QEMU with COM1 on this terminal.
#   tools/run-qemu.sh            # VGA window + serial on stdio
#   tools/run-qemu.sh --headless # no display, serial on stdio (Ctrl-A X quits)
set -euo pipefail
cd "$(dirname "$0")/.."

DISPLAY_ARGS=()
if [[ "${1:-}" == "--headless" ]]; then
    DISPLAY_ARGS=(-display none)
fi

exec qemu-system-x86_64 \
    -machine pc -m 128M \
    -cdrom target/paradox.iso -boot d \
    -serial stdio -no-reboot \
    "${DISPLAY_ARGS[@]}"

```

## FILE: tools/test-boot.sh

```bash
#!/usr/bin/env bash
# Automated PDX-002 boot test. Boots target/paradox.iso headless in QEMU,
# captures COM1, dumps the VGA text buffer through the QEMU monitor, and
# checks both for proof of kernel entry. Exit 0 = pass.
set -euo pipefail
cd "$(dirname "$0")/.."

OUT=target/boot-test
rm -rf "$OUT" && mkdir -p "$OUT"
SERIAL="$OUT/serial.log"
MON="$OUT/monitor.sock"
BOOT_WAIT="${BOOT_WAIT:-8}"

qemu-system-x86_64 \
    -machine pc -m 128M \
    -cdrom target/paradox.iso -boot d \
    -display none -no-reboot \
    -serial "file:$SERIAL" \
    -monitor "unix:$MON,server,nowait" &
QEMU_PID=$!
trap 'kill $QEMU_PID 2>/dev/null || true' EXIT

sleep "$BOOT_WAIT"

# Save the 80x25 VGA text buffer (0xb8000, 4000 bytes) via the QEMU monitor,
# then decode the character bytes into plain text.
python3 - "$MON" "$OUT/vga.bin" "$OUT/vga.txt" <<'PY'
import os, socket, sys, time
mon, binpath, txtpath = sys.argv[1:4]
sock = socket.socket(socket.AF_UNIX); sock.connect(mon); sock.settimeout(3)
def send(c):
    sock.sendall((c + "\n").encode())
    buf = b""
    while not buf.rstrip().endswith(b"(qemu)"):
        try:
            chunk = sock.recv(4096)
        except socket.timeout:
            break
        if not chunk:
            break
        buf += chunk
try:
    sock.recv(4096)  # monitor greeting
except socket.timeout:
    pass
send('pmemsave 0xb8000 4000 "' + os.path.abspath(binpath) + '"')
for _ in range(50):
    if os.path.exists(binpath) and os.path.getsize(binpath) == 4000:
        break
    time.sleep(0.1)
data = open(binpath, "rb").read()
rows = []
for r in range(25):
    line = data[r*160:(r+1)*160:2]
    rows.append("".join(chr(b) if 32 <= b < 127 else " " for b in line).rstrip())
open(txtpath, "w").write("\n".join(rows) + "\n")
send("quit")
PY

wait $QEMU_PID 2>/dev/null || true
trap - EXIT

echo "----- COM1 serial ($SERIAL) -----"; tr -d '\r' < "$SERIAL"
echo "----- VGA text buffer ($OUT/vga.txt) -----"; sed '/^$/d' "$OUT/vga.txt"
echo "-----"

fail=0
grep -q "\[paradox\] _start() reached" "$SERIAL" || { echo "FAIL: serial missing _start() marker"; fail=1; }
grep -q "multiboot2 magic=0x36d76289" "$SERIAL"   || { echo "FAIL: serial missing multiboot2 magic"; fail=1; }
grep -q "\[paradox\] halting" "$SERIAL"           || { echo "FAIL: serial missing halt marker"; fail=1; }
grep -q "CONAKE PARADOX OS" "$OUT/vga.txt"        || { echo "FAIL: VGA missing banner"; fail=1; }
grep -q "Kernel entered successfully." "$OUT/vga.txt" || { echo "FAIL: VGA missing entry line"; fail=1; }

if [[ $fail -eq 0 ]]; then echo "PASS: PDX-002 boot test"; else exit 1; fi

```

## FILE: README.md

```markdown
# Conake Paradox OS

Conake Paradox OS is a private, experimental operating system built from scratch.

It is **not a Linux distribution**. The project starts with an independent x86_64 kernel and will grow into its own userspace, graphics stack, package format, app platform, and Paradox Shell.

## Current milestone: v0.0.1 bootstrap

- [x] Freestanding Rust kernel source
- [x] VGA text output primitive
- [x] Panic handler
- [x] x86_64 bare-metal build target
- [x] Multiboot2 boot path + BIOS ISO image (GRUB loader), tested in QEMU
- [x] COM1 serial debug output, tested in QEMU
- [ ] Keyboard interrupts
- [ ] Physical + virtual memory managers
- [ ] Kernel heap
- [ ] Userspace + syscalls
- [ ] Graphical compositor
- [ ] Paradox Hub app store

## Build and boot (PDX-002)

Boot chain: QEMU (SeaBIOS) -> GRUB 2 (temporary Multiboot2 loader, isolated in `boot/`)
-> `_paradox_boot32` trampoline (`kernel/src/arch/x86_64/boot.s`, enters long mode)
-> Rust `_start()`.

Host tools (Debian/Ubuntu):

```bash
sudo apt-get install qemu-system-x86 grub-common grub-pc-bin xorriso mtools
curl -sSf https://sh.rustup.rs | sh   # toolchain is pinned by rust-toolchain.toml (stable)
```

`grub-pc-bin` only exists for x86 hosts. On an arm64 host, extract GRUB's
i386-pc modules from the amd64 package and point `GRUB_PC_DIR` at them:

```bash
curl -LO http://deb.debian.org/debian/pool/main/g/grub2/grub-pc-bin_2.12-9+deb13u4_amd64.deb
dpkg-deb -x grub-pc-bin_2.12-9+deb13u4_amd64.deb /tmp/grubpc
export GRUB_PC_DIR=/tmp/grubpc/usr/lib/grub/i386-pc
```

Build, boot, test:

```bash
cargo build                      # kernel ELF only
tools/build-image.sh             # -> target/paradox.iso (add "release" for a release kernel)
tools/run-qemu.sh                # VGA window + COM1 on this terminal
tools/run-qemu.sh --headless     # COM1 only (Ctrl-A X to quit QEMU)
tools/test-boot.sh               # automated: checks COM1 log + VGA text buffer, exit 0 = PASS
```

Expected COM1 output:

```text
[paradox] _start() reached: Paradox Kernel v0.0.1 (x86_64 long mode)
[paradox] multiboot2 magic=0x36d76289 info=0x...
[paradox] VGA text output written
[paradox] halting
```

Tested in QEMU only (BIOS boot). Not tested on real hardware; no UEFI boot yet.

> Private development repository. Do not publish the repository or release source without explicit project-owner approval.

```

## FILE: AGENTS.md

```markdown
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

Current bootstrap milestone: **v0.0.1**

The repository currently contains:

- A Cargo workspace.
- A freestanding Rust kernel crate under `kernel/`.
- `#![no_std]` and `#![no_main]`.
- Kernel entry point: `_start()`.
- Kernel panic handler.
- Basic VGA text output.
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
**Status:** DONE (tested in QEMU), AWAITING MANAGER REVIEW — see handoff below  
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
**Owner:** Codex  
**Status:** BLOCKED ON PDX-002 REVIEW (base on `agent/hark/pdx-002-boot` once approved)  
**Planned branch:** `agent/codex/pdx-003-interrupts-keyboard`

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
**Owner:** Hark  
**Status:** BLOCKED ON PDX-003  
**Planned branch:** `agent/hark/pdx-004-memory`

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
**Owner:** Codex  
**Status:** BLOCKED ON PDX-004  
**Planned branch:** `agent/codex/pdx-005-kernel-heap`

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
├── boot/
│   └── grub/grub.cfg        # temporary Multiboot2 loader config (GRUB)
├── kernel/
│   ├── Cargo.toml
│   ├── linker.ld
│   └── src/
│       ├── arch/
│       │   ├── mod.rs
│       │   └── x86_64/
│       │       ├── boot.s   # Multiboot2 header + 32->64-bit trampoline
│       │       ├── mod.rs
│       │       └── port.rs
│       ├── main.rs
│       ├── serial.rs
│       └── vga.rs
├── tools/
│   ├── build-image.sh
│   ├── run-qemu.sh
│   └── test-boot.sh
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

The next concrete milestone after the current bootstrap is:

```text
QEMU starts
   ↓
boot layer loads the Paradox kernel
   ↓
kernel entry point executes
   ↓
debug output is visible
   ↓
screen confirms successful kernel entry
   ↓
system halts safely
```

A milestone counts as complete only when there is a reproducible build/run command and the result has been tested.

## Build

The current source targets bare-metal x86_64 Rust.

Kernel build, bootable image, and QEMU test (details in README.md):

```bash
cargo build
tools/build-image.sh
tools/test-boot.sh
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

Current early-development branch:

`dev/paradox-kernel-v0.0.1`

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

```
