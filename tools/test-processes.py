#!/usr/bin/env python3
"""Verify the PDX-007 userspace boundary in headless QEMU."""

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

CREATED = re.compile(
    r"^\[paradox\] process created: name=(\w+) pid=(\d+) tid=(\d+) "
    r"cr3=(0x[0-9a-f]+) data_phys=(0x[0-9a-f]+)$",
    re.MULTILINE,
)
KERNEL_ROOT = re.compile(
    r"^\[paradox\] memory: paging cr3=(0x[0-9a-f]+) nx=true wp=true pat=true \(0x0007010600070406\)$",
    re.MULTILINE,
)
EXITS = re.compile(r"^\[paradox\] process exit: pid=(\d+) tid=(\d+) status=(\d+)$", re.MULTILINE)
FAULTS = re.compile(
    r"^\[paradox\] process fault: pid=(\d+) tid=(\d+) vector=(\d+)"
    r"(?: error=(0x[0-9a-f]+))? rip=0x[0-9a-f]+(?: cr2=(0x[0-9a-f]+))?$",
    re.MULTILINE,
)

# For #PF, the error bits distinguish a missing translation, protection,
# writing a read-only page, and fetching instructions from an NX page.
EXPECTED_FAULTS = {
    # PDX-008HH: the kernel image lives at 0xffffffff80100000 (supervisor).
    "S": ("14", "0x5", "0xffffffff80100000"),
    # PDX-008H: VGA's identity address is no longer mapped at all.
    "L": ("14", "0x4", "0xb8000"),
    "X": ("14", "0x15", "0x8000001000"),
    "W": ("14", "0x7", "0x8000000000"),
    "U": ("6", None, None),
    "F": ("13", "0x0", None),
}


def expect(monitor, serial, position, pattern):
    return pdx003.wait_for_serial(monitor, serial, r"^" + pattern + r"\n", position)


def check_user_log(output, kernel_root, user_fault):
    creations = list(CREATED.finditer(output))
    records = {entry[1]: entry for entry in creations}
    expected_names = "AB" + ("".join(EXPECTED_FAULTS) + "C" if user_fault else "")
    if len(creations) != len(expected_names) or set(records) != set(expected_names):
        raise RuntimeError(f"processes created {list(records)} != {list(expected_names)}")
    for index, field in ((2, "PID"), (3, "TID")):
        ids = [int(entry[index]) for entry in creations]
        if 0 in ids or len(set(ids)) != len(ids):
            raise RuntimeError(f"expected unique nonzero {field}s, observed {ids}")

    # A and B coexist. Fault variants can reuse frames after the prior
    # process has exited, so check distinct backing only for A and B.
    for index, field in ((4, "CR3"), (5, "data frames")):
        values = [int(records[name][index], 16) for name in "AB"]
        if any(value == 0 or value & 0xfff for value in values) or values[0] == values[1]:
            raise RuntimeError(f"expected distinct aligned {field} for A and B")
        if index == 4 and kernel_root in values:
            raise RuntimeError("a user process used the kernel CR3")

    if output.count("[paradox] process test: user/kernel mappings: PASS\n") != 1:
        raise RuntimeError("missing user/kernel mapping checks")

    normal_names = "ABC" if user_fault else "AB"
    expected_exits = {(records[name][2], records[name][3], "0") for name in normal_names}
    exits = EXITS.findall(output)
    if len(exits) != len(expected_exits) or set(exits) != expected_exits:
        raise RuntimeError(f"unexpected process exits: {exits}")
    for name in normal_names:
        entry = records[name]
        pid, tid = entry[2], entry[3]
        markers = (
            f"[user pid={pid}] {name} entered CPL3",
            f"[paradox] syscall: yield pid={pid} tid={tid} cpl=3",
            f"[user pid={pid}] {name} resumed with stack and IDs",
            f"[user pid={pid}] {name} invalid arguments rejected",
            f"[paradox] process exit: pid={pid} tid={tid} status=0",
        )
        position = entry.end()
        for marker in markers:
            found = output.find("\n" + marker + "\n", position)
            if found < 0 or output.count("\n" + marker + "\n") != 1:
                raise RuntimeError(f"missing, duplicated, or out-of-order userspace marker: {marker}")
            position = found + len(marker) + 1

    faults = list(FAULTS.finditer(output))
    if not user_fault:
        if faults:
            raise RuntimeError("unexpected user fault in normal process test")
        return
    expected = [
        (records[name][2], records[name][3], *fault)
        for name, fault in EXPECTED_FAULTS.items()
    ]
    if [entry.groups() for entry in faults] != expected:
        raise RuntimeError(f"unexpected userspace fault sequence: {[entry.group() for entry in faults]}")
    if faults[-1].end() >= records["C"].start():
        raise RuntimeError("recovery process C did not start after all intentional faults")


def check_processes(monitor, serial, user_fault):
    position = pdx003.wait_for_serial(monitor, serial, pdx003.START)
    position = expect(monitor, serial, position, r"\[paradox\] scheduler test: PASS")
    position = expect(monitor, serial, position, r"\[paradox\] process test: PASS")

    output = pdx003.serial_log(serial)
    root = KERNEL_ROOT.search(output)
    if not root:
        raise RuntimeError("missing bootstrap CR3 or paging protection checks")
    kernel_root = int(root[1], 16)
    # PDX-008H: the kernel switches from the bootstrap root to its own root
    # before any process exists; idle must resume on that one.
    hardened = re.search(r"^\[paradox\] address space: kernel root (0x[0-9a-f]+);", output, re.MULTILINE)
    if hardened:
        kernel_root = int(hardened[1], 16)
    check_user_log(output, kernel_root, user_fault)

    pdx003.wait_for_halt(monitor, interrupts_enabled=True)
    registers = pdx003.command(
        monitor, "human-monitor-command", **{"command-line": "info registers"}
    )
    restored_root = re.search(r"\bCR3=([0-9a-fA-F]+)\b", registers)
    if not restored_root or int(restored_root[1], 16) != kernel_root:
        raise RuntimeError("idle did not resume on the kernel CR3")

    pdx003.send_key(monitor, "a", down=True)
    expect(monitor, serial, position, r"\[paradox\] key: A")
    pdx003.send_key(monitor, "a", down=False)

    output = pdx003.serial_log(serial)
    if re.search(r"^\[paradox\] (fatal exception|KERNEL PANIC)", output, re.MULTILINE):
        raise RuntimeError("process test encountered a fatal kernel error")
    if output.count("[paradox] timer alive\n") != 1:
        raise RuntimeError("expected exactly one timer activity marker")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--iso", type=Path, help="override the image from tools/build-image.sh")
    parser.add_argument("--user-fault", action="store_true", help="test the deliberate userspace fault image")
    args = parser.parse_args()
    image = "paradox-user-fault.iso" if args.user_fault else "paradox.iso"
    iso = (args.iso or HERE.parent / "target" / image).resolve()
    try:
        if not iso.is_file():
            raise RuntimeError(f"image missing: {iso} (run tools/build-image.sh first)")
        pdx003.run_qemu(iso, args.user_fault, check_guest=check_processes)
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    mode = "user fault isolation" if args.user_fault else "processes and syscalls"
    print(f"PASS: PDX-007 {mode} test")
    return 0


if __name__ == "__main__":
    sys.exit(main())
