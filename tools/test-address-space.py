#!/usr/bin/env python3
"""PDX-008H address-space hardening test in headless QEMU.

Normal image, at 128 MiB, 2 GiB and 5 GiB: the kernel switches to its own
root (kernel image at its link address + higher-half direct map + VGA
window), retires the 0..1 GiB bootstrap identity map, passes its boot
self-test (no low mapping except the supervisor-only kernel image, W^X image
sections, read-only direct-map alias of kernel text, RW+NX direct map,
coherent data), reclaims the bootstrap page tables and stack, and still
reaches init and the shell with the CPU idling in HLT with IF=1.

--identity-fault: an image whose kernel reads 0x30000000, an address the
retired identity map covered, must take #PF with CR2=0x30000000 and halt.
"""

import argparse
import importlib.util
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile
import time

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("pdx003", HERE / "test-interrupts.py")
pdx003 = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pdx003)


def expect(monitor, serial, position, text):
    return pdx003.wait_for_serial(monitor, serial, r"^\[paradox\] " + text, position)


def check_normal(monitor, serial, ram_mib):
    position = expect(monitor, serial, 0, r"heap test: PASS\n")
    position = expect(monitor, serial, position, r"address space: kernel root [^\n]*\n")
    match = re.search(
        r"^\[paradox\] address space: kernel root 0x[0-9a-f]+; direct map 0xffff800000000000 "
        r"for RAM below (\d+) MiB \(\d+ x 1 GiB, (\d+) x 2 MiB, (\d+) x 4 KiB\); image phys (0x[0-9a-f]+)-(0x[0-9a-f]+) "
        r"at 0xffffffff80100000 \((\d+) pages\); lower half empty; VGA window 0xffffc00040000000$",
        pdx003.serial_log(serial),
        re.MULTILINE,
    )
    if not match:
        raise RuntimeError("missing address-space summary line")
    direct_mib = int(match[1])
    if direct_mib < ram_mib * 0.9 or direct_mib > ram_mib + 4096:
        raise RuntimeError(f"direct map reaches {direct_mib} MiB for -m {ram_mib}M")
    for marker in (
        r"address space: bootstrap identity map retired; reclaimed boot page tables 16 KiB, boot info \d+ KiB\n",
        r"address space test: lower half empty \(no identity or low image mapping\); image slot 511: \d+ supervisor pages at 0xffffffff80100000: PASS\n",
        r"address space test: image W\^X: text R\+X, rodata R\+NX, data R\+W\+NX, boot tables unmapped: PASS\n",
        r"address space test: direct map 0xffff800000000000\.\.\+0x[0-9a-f]+: RW\+NX supervisor, kernel text alias R\+NX, data coherent: PASS\n",
        r"address space test: VGA window, reclaimed 4 boot page-table frames and \d+ boot-info frames: PASS\n",
        r"address space test: PASS\n",
        r"idle: interrupts enabled\n",
        r"address space: idle moved to a guarded kernel stack; reclaimed boot stack 64 KiB\n",
        r"process test: PASS\n",
        r"spawn: shell pid=\d+ parent=1 ",
    ):
        position = expect(monitor, serial, position, marker)
    pdx003.wait_for_halt(monitor, interrupts_enabled=True)
    log = pdx003.serial_log(serial)
    if re.search(r"^\[paradox\] (fatal exception|KERNEL PANIC)", log, re.MULTILINE):
        raise RuntimeError("fatal kernel error")
    print(f"direct map below {direct_mib} MiB: {match[2]} x 2 MiB + {match[3]} x 4 KiB; image phys {match[4]}-{match[5]} at 0xffffffff80100000")


def vga_text(monitor, directory):
    """Read the 80x25 VGA text buffer from guest physical memory."""
    dump = Path(directory) / "vga.bin"
    pdx003.command(monitor, "pmemsave", val=0xB8000, size=4000, filename=str(dump))
    data = dump.read_bytes()
    rows = []
    for row in range(25):
        cells = data[row * 160:(row + 1) * 160:2]
        rows.append("".join(chr(b) if 32 <= b < 127 else " " for b in cells).rstrip())
    return rows


def check_fault(monitor, serial):
    position = expect(monitor, serial, 0, r"address space test: PASS\n")
    position = expect(monitor, serial, position, r"address space test: reading retired identity address 0x30000000\n")
    position = expect(
        monitor, serial, position,
        r"fatal exception: page fault vector=14 error=0x0 rip=0x[0-9a-f]+ cr2=0x30000000\n",
    )
    expect(monitor, serial, position, r"fatal exception: halted\n")
    pdx003.wait_for_halt(monitor, interrupts_enabled=False)
    # PDX-008H: the fatal screen must be readable without a serial port.
    rows = vga_text(monitor, Path(serial).parent)
    if not (rows[22].startswith("FATAL CPU EXCEPTION - Paradox halted")
            and "page fault vec=14" in rows[23] and "cr2=0x30000000" in rows[23]
            and rows[24].startswith("Last checkpoint 5/9 (kernel address space")):
        raise RuntimeError("VGA fatal screen missing:\n" + "\n".join(rows[20:]))
    if not any(row.startswith("[ OK ] 5/9 kernel address space") for row in rows):
        raise RuntimeError("VGA checkpoint 5 missing")
    print("VGA: " + " | ".join(rows[22:]))


def run(iso, ram_mib, fault):
    with tempfile.TemporaryDirectory(prefix="paradox-as-") as directory:
        serial = Path(directory) / "serial.log"
        address = Path(directory) / "qmp.sock"
        qemu = subprocess.Popen([
            "qemu-system-x86_64", "-machine", "pc", "-m", f"{ram_mib}M", "-smp", "1",
            "-cdrom", str(iso), "-boot", "d", "-display", "none",
            "-no-reboot", "-no-shutdown", "-S", "-serial", f"file:{serial}",
            "-qmp", f"unix:{address},server=on,wait=off",
        ])
        try:
            with socket.socket(socket.AF_UNIX) as connection:
                connection.settimeout(10)
                pdx003.connect(connection, address, qemu)
                with connection.makefile("rwb") as monitor:
                    if "QMP" not in pdx003.read_qmp(monitor):
                        raise RuntimeError("invalid QMP greeting")
                    pdx003.command(monitor, "qmp_capabilities")
                    pdx003.command(monitor, "cont")
                    if fault:
                        check_fault(monitor, serial)
                    else:
                        check_normal(monitor, serial, ram_mib)
                    pdx003.check_running(monitor)
                    monitor.write(b'{"execute":"quit"}\n')
                    monitor.flush()
                    qemu.wait(timeout=5)
        finally:
            if qemu.poll() is None:
                qemu.kill()
                qemu.wait()
            log = pdx003.serial_log(serial)
            print("\n".join(line for line in log.splitlines() if "address space" in line or "fatal" in line))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--identity-fault", action="store_true")
    parser.add_argument("--memory", type=int, action="append", help="RAM size in MiB (repeatable)")
    args = parser.parse_args()
    image = "paradox-identity-fault.iso" if args.identity_fault else "paradox.iso"
    iso = (HERE.parent / "target" / image).resolve()
    sizes = args.memory or ([128] if args.identity_fault else [128, 2048, 5120])
    try:
        if not iso.is_file():
            raise RuntimeError(f"image missing: {iso}")
        for ram in sizes:
            print(f"--- -m {ram}M ---")
            run(iso, ram, args.identity_fault)
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    mode = "identity-fault" if args.identity_fault else "address-space"
    print(f"PASS: PDX-008H {mode} test ({', '.join(f'{m} MiB' for m in sizes)})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
