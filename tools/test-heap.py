#!/usr/bin/env python3
"""Verify the PDX-005 kernel heap and its out-of-memory halt in QEMU."""

import argparse
import importlib.util
from pathlib import Path
import re
import subprocess
import sys

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("pdx003", HERE / "test-interrupts.py")
pdx003 = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pdx003)

HEAP_MARKERS = (
    "memory test: PASS",
    "heap: ready 0xffffd00000000000-0xffffd00000100000 (256 pages, RW, NX, supervisor)",
    "heap test: mappings: PASS",
    "heap test: alloc types: PASS",
    "heap test: reuse: PASS",
    "heap test: stress: PASS",
    "heap test: large + OOM recovery: PASS",
    "heap test: PASS",
)


def expect_marker(monitor, serial, position, marker):
    pattern = r"^\[paradox\] " + re.escape(marker) + r"\n"
    return pdx003.wait_for_serial(monitor, serial, pattern, position)


def check_heap(monitor, serial, oom):
    position = pdx003.wait_for_serial(monitor, serial, pdx003.START)
    for marker in HEAP_MARKERS:
        position = expect_marker(monitor, serial, position, marker)

    if oom:
        position = expect_marker(monitor, serial, position, "heap test: forcing infallible OOM")
        pdx003.wait_for_serial(
            monitor,
            serial,
            r"^\[paradox\] KERNEL PANIC: [^\n]*\n?"
            r"memory allocation of 1048577 bytes failed\n",
            position,
        )
        pdx003.wait_for_halt(monitor, interrupts_enabled=False)
    else:
        position = expect_marker(monitor, serial, position, "idle: interrupts enabled")
        expect_marker(monitor, serial, position, "timer alive")
        pdx003.wait_for_halt(monitor, interrupts_enabled=True)

    registers = pdx003.command(
        monitor, "human-monitor-command", **{"command-line": "info registers"}
    )
    for register, bit in (("CR0", 16), ("EFER", 11)):
        value = re.search(rf"\b{register}=([0-9a-fA-F]+)\b", registers)
        if not value or not (int(value[1], 16) & (1 << bit)):
            raise RuntimeError(f"{register} bit {bit} is clear after heap initialization")

    output = pdx003.serial_log(serial)
    if re.search(r"^\[paradox\] fatal exception:", output, re.MULTILINE):
        raise RuntimeError("heap test encountered a fatal CPU exception")
    if not oom and "[paradox] KERNEL PANIC:" in output:
        raise RuntimeError("heap test encountered a kernel panic")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--iso", type=Path, help="override the image from tools/build-image.sh")
    parser.add_argument("--oom", action="store_true", help="test the deliberate OOM image")
    args = parser.parse_args()
    image = "paradox-heap-oom.iso" if args.oom else "paradox.iso"
    iso = (args.iso or HERE.parent / "target" / image).resolve()
    try:
        if not iso.is_file():
            raise RuntimeError(f"image missing: {iso} (run tools/build-image.sh first)")
        pdx003.run_qemu(iso, args.oom, check_guest=check_heap)
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    mode = "heap OOM halt" if args.oom else "heap"
    print(f"PASS: PDX-005 {mode} test")
    return 0


if __name__ == "__main__":
    sys.exit(main())
