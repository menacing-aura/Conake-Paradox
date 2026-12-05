#!/usr/bin/env python3
"""PDX-004 memory-management test in headless QEMU (COM1 + QMP).

Normal mode checks the boot memory map, frame allocator, and 4 KiB map/unmap
self-test output, then proves the kernel is still alive (timer IRQ, keyboard
IRQ, HLT idle with IF=1). --unmapped-fault expects an image built with
`tools/build-image.sh <profile> --memory-fault` and checks that reading the
unmapped scratch page raises #PF with CR2 = the scratch address.
"""

import argparse
import importlib.util
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True  # do not leave __pycache__ in tools/
HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("pdx003", HERE / "test-interrupts.py")
pdx003 = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pdx003)

SCRATCH = "0xffffc00000000000"
NORMAL_MARKERS = [
    r"memory: multiboot2 info 0x[0-9a-f]+-0x[0-9a-f]+, \d+ firmware entries",
    r"memory: map",
    r"memory: discovered=\d+ KiB firmware-usable=\d+ KiB usable=\d+ KiB reserved=\d+ KiB withheld=\d+ KiB",
    r"memory: allocatable frames=\d+ \(\d+ KiB\) unmanaged-usable=0 KiB",
    r"memory: paging cr3=0x[0-9a-f]+ nx=true wp=true pat=true \(0x0007010600070406\)",
    r"memory test: map normalized: \d+ regions \(\d+ usable\), sorted and disjoint",
    r"memory test: reserved audit: \d+ protected/non-usable frames checked, 0 allocatable",
    r"memory test: allocated 64 distinct usable frames 0x[0-9a-f]+\.\.0x[0-9a-f]+",
    r"memory test: free \+ reuse: PASS .*",
    r"memory test: invalid frees rejected: .*double free",
    r"memory test: drain: \d+ frames allocated, none protected, exhaustion returns None, all restored",
    r"memory test: translate: kernel and stack at KERNEL_VMA, VGA and boot page tables identity-mapped \(2 MiB\)",
    r"memory test: guards: .* all rejected",
    rf"memory test: map {SCRATCH} -> 0x[0-9a-f]+ \(4 KiB, RW, NX, supervisor\): data visible both ways",
    r"memory test: overwrite refused; explicit replace -> 0x[0-9a-f]+ visible immediately \(TLB invalidated\)",
    r"memory test: unmap returned 0x[0-9a-f]+; translate reports NotMapped; second unmap rejected",
    r"memory test: flags: .* encoded distinctly",
    r"memory test: test consumed \d+ frames at peak, 1 retained as page tables \(P3 kept, emptied P2/P1 reclaimed\)",
    r"memory test: PASS",
    r"idle: interrupts enabled",
    r"timer alive",
]


def expect(monitor, serial, position, pattern):
    return pdx003.wait_for_serial(monitor, serial, r"^\[paradox\] " + pattern + r"\n", position)


def check_normal(monitor, serial, ram_mib):
    position = pdx003.wait_for_serial(monitor, serial, pdx003.START)
    for marker in NORMAL_MARKERS:
        position = expect(monitor, serial, position, marker)
    pdx003.wait_for_halt(monitor, interrupts_enabled=True)
    pdx003.send_key(monitor, "a", down=True)
    expect(monitor, serial, position, "key: A")
    pdx003.send_key(monitor, "a", down=False)

    output = pdx003.serial_log(serial)
    if re.search(r"^\[paradox\] (fatal exception|KERNEL PANIC)", output, re.MULTILINE):
        raise RuntimeError("memory test run hit a fatal error")
    usable = int(re.search(r"usable=(\d+) KiB reserved", output)[1])
    frames = int(re.search(r"allocatable frames=(\d+)", output)[1])
    drained = int(re.search(r"drain: (\d+) frames", output)[1])
    if frames != drained:
        raise RuntimeError(f"drained {drained} frames but {frames} are allocatable")
    # Usable RAM must be most of the guest RAM, but strictly less than it.
    tracked_mib = ram_mib  # PDX-008M: RAM above 4 GiB is managed too
    if not (tracked_mib * 1024 * 0.80 < usable < ram_mib * 1024):
        raise RuntimeError(f"implausible usable={usable} KiB for -m {ram_mib}M")
    if frames * 4 > usable:
        raise RuntimeError("more allocatable frames than usable memory")


def check_fault(monitor, serial):
    position = pdx003.wait_for_serial(monitor, serial, pdx003.START)
    position = expect(monitor, serial, position, "memory test: PASS")
    position = expect(monitor, serial, position, "memory test: reading unmapped scratch page")
    position = expect(
        monitor, serial, position,
        rf"fatal exception: page fault vector=14 error=0x0 rip=0x[0-9a-f]+ cr2={SCRATCH}",
    )
    expect(monitor, serial, position, "fatal exception: halted")
    pdx003.wait_for_halt(monitor, interrupts_enabled=False)


def run(iso, ram_mib, fault):
    with tempfile.TemporaryDirectory(prefix="paradox-mem-") as directory:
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
                connection.settimeout(3)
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
                    status = qemu.wait(timeout=3)
                    if status != 0:
                        raise RuntimeError(f"QEMU exited with status {status}")
        finally:
            if qemu.poll() is None:
                qemu.terminate()
                try:
                    qemu.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    qemu.kill()
                    qemu.wait()
            log = pdx003.serial_log(serial)
            print("\n".join(line for line in log.splitlines() if "memory" in line or "fatal" in line))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--iso", type=Path)
    parser.add_argument("--unmapped-fault", action="store_true")
    parser.add_argument(
        "--memory", type=int, action="append",
        help="guest RAM in MiB; repeatable (default: 128, 2048, 5120)",
    )
    args = parser.parse_args()
    image = "paradox-memory-fault.iso" if args.unmapped_fault else "paradox.iso"
    iso = (args.iso or HERE.parent / "target" / image).resolve()
    sizes = args.memory or ([128] if args.unmapped_fault else [128, 2048, 5120])
    try:
        if not iso.is_file():
            raise RuntimeError(f"image missing: {iso} (run tools/build-image.sh first)")
        for ram in sizes:
            print(f"--- -m {ram}M ---")
            run(iso, ram, args.unmapped_fault)
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    mode = "unmapped-access fault" if args.unmapped_fault else "memory management"
    print(f"PASS: PDX-004 {mode} test ({', '.join(f'{m} MiB' for m in sizes)})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
