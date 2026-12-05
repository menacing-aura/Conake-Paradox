#!/usr/bin/env python3
"""PDX-008M memory + CPU platform test in headless QEMU (COM1 + QMP).

Boots the normal image at several RAM sizes and CPU models and checks the
PDX-008M boot self-test output: CPUID capabilities, PAT, zones, RAM above
4 GiB (a frame above 0xffffffff zeroed through the direct map, mapped,
read/written, unmapped, freed and reused), contiguous allocation, page-table
reclamation, the MMIO API, the kernel-space W^X / cache-alias / direct-map
audit, direct-map holes, the synthetic firmware-map torture suite, the full
allocator drain (exhaustion) with frames above 4 GiB, and that the shell
still starts.

Guests of 4 GiB and more use a memory backend with reserve=off so the host
does not have to commit the whole guest (only touched pages use host RAM).

Default configurations: 128 MiB and 5 GiB (qemu64, 40-bit MAXPHYADDR),
5 GiB with a 36-bit MAXPHYADDR (like the i5-2520M), 8 GiB with 1 GiB pages.
Extra: --memory MiB[:cpu] (repeatable), e.g. 16384:qemu64,+pdpe1gb.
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

MARKERS = [
    r"cpu: MAXPHYADDR=\d+ bits \(cpuid 0x80000008\), linear=48 bits, nx=true 1g-pages=(true|false) pat=true pge=true la57=false \(4-level paging kept\)",
    r"memory: allocatable frames=\d+ \(\d+ KiB\) unmanaged-usable=0 KiB",
    r"memory: allocator: per-segment bitmaps, \d+ segments, metadata \d+ KiB \(\d+ words\) at 0x[0-9a-f]+ \(reserved as frame-bitmap\), managed limit 0x[0-9a-f]+, highest managed frame end 0x[0-9a-f]+",
    r"memory: zones: DMA \d+ KiB, DMA32 \d+ KiB, Normal \d+ KiB",
    r"memory: paging cr3=0x[0-9a-f]+ nx=true wp=true pat=true \(0x0007010600070406\)",
    r"memory test: reserved audit: \d+ protected/non-usable frames checked, 0 allocatable",
    r"memory test: drain: \d+ frames allocated, none protected, exhaustion returns None, all restored",
    r"memory test: drain: all frames unique \(ascending per zone\), highest frame end 0x[0-9a-f]+, zone counts and metadata consistent",
    r"memory test: test consumed \d+ frames at peak, 1 retained as page tables \(P3 kept, emptied P2/P1 reclaimed\)",
    r"memory test: PASS",
    r"address space: kernel root 0x[0-9a-f]+; direct map 0xffff800000000000 for RAM below \d+ MiB \(\d+ x 1 GiB, \d+ x 2 MiB, \d+ x 4 KiB\)[^\n]*",
    r"address space test: PASS",
    r"memory modern: cpu decoder: .*: PASS",
    r"memory modern: PAT: IA32_PAT=0x0007010600070406 .*direct map \+ kernel WB, VGA UC: PASS",
    r"memory modern: above 4 GiB: .*: (PASS|SKIPPED)",
    r"memory modern: zones: .*: PASS",
    r"memory modern: contiguous: .*: PASS",
    r"memory modern: page tables: 64 map/unmap rounds in fresh GiBs, 128 emptied P2/P1 tables reclaimed, free frames back to baseline .*: PASS",
    r"memory modern: MMIO: IOAPIC page UC at 0xffffc08000000010 \(supervisor, NX, offset kept\), 3-page WC mapping, unmapped on drop; .*: PASS",
    r"memory modern: audit: \d+ kernel leaves: no W\+X, no USER, \d+ non-WB leaves none aliasing RAM; direct map \d+ x 1 GiB \+ \d+ x 2 MiB \+ \d+ x 4 KiB, every page wholly RAM, WB: PASS",
    r"memory modern: holes: \d+ gaps/reserved ranges below the direct-map limit 0x[0-9a-f]+, \d+ probes, none mapped: PASS",
    r"memory torture: overlap: .*: PASS",
    r"memory torture: mid-page: .*: PASS",
    r"memory torture: tiny: .*: PASS",
    r"memory torture: firmware-kinds: .*: PASS",
    r"memory torture: shuffled-duplicates: .*: PASS",
    r"memory torture: around-4g: .*: PASS",
    r"memory torture: near-maxphyaddr: .*: PASS",
    r"memory torture: arithmetic: .*: PASS",
    r"memory torture: zones: .*: PASS",
    r"memory torture: contiguous: 272 MiB run 0xff000000\.\.0x110000000 across 4 GiB .*: PASS",
    r"memory torture: direct-map-hole: .*: PASS",
    r"memory torture: huge-region: .*: PASS",
    r"memory torture: PASS \(\d+ synthetic maps, \d+ frames drained\)",
    r"memory modern: highest frame allocated since boot ends at 0x[0-9a-f]+; allocator metadata consistent",
    r"memory modern: PASS",
    r"checkpoint 9/9: Paradox Shell: pid \d+",
]


# 36-bit MAXPHYADDR matches the reference i5-2520M; 1 GiB pages on the
# 8 GiB guest exercise the giant-page direct map.
DEFAULTS = ["128", "5120", "5120:qemu64,phys-bits=36", "8192:qemu64,+pdpe1gb"]


def expect(monitor, serial, position, pattern):
    return pdx003.wait_for_serial(monitor, serial, r"^\[paradox\] " + pattern + r"\n", position)


def number(pattern, text, base=10):
    match = re.search(pattern, text, re.MULTILINE)
    if not match:
        raise RuntimeError(f"missing {pattern!r}")
    return int(match[1], base)


def check(monitor, serial, ram_mib, cpu):
    position = pdx003.wait_for_serial(monitor, serial, pdx003.START)
    for marker in MARKERS:
        position = expect(monitor, serial, position, marker)
    log = pdx003.serial_log(serial)
    if re.search(r"^\[paradox\] (fatal exception|KERNEL PANIC)", log, re.MULTILINE):
        raise RuntimeError("fatal error during boot")
    normal_kib = number(r"memory: zones: DMA \d+ KiB, DMA32 \d+ KiB, Normal (\d+) KiB", log)
    drained_end = number(r"drain: all frames unique \(ascending per zone\), highest frame end (0x[0-9a-f]+)", log, 16)
    highest = number(r"highest frame allocated since boot ends at (0x[0-9a-f]+)", log, 16)
    giant = number(r"memory modern: audit: .*direct map (\d+) x 1 GiB", log)
    summary = {
        "normal_mib": normal_kib // 1024,
        "highest_allocated": hex(highest),
        "giant_pages": giant,
        "maxphyaddr": number(r"cpu: MAXPHYADDR=(\d+) bits", log),
    }
    limit = number(r"managed limit (0x[0-9a-f]+)", log, 16)
    if limit != min(1 << summary["maxphyaddr"], 512 << 30):
        raise RuntimeError(f"managed limit {limit:#x} != min(2^MAXPHYADDR, 512 GiB)")
    summary["managed_limit"] = hex(limit)
    wanted = re.search(r"phys-bits=(\d+)", cpu)
    if wanted and summary["maxphyaddr"] != int(wanted[1]):
        raise RuntimeError(f"MAXPHYADDR {summary['maxphyaddr']} != requested {wanted[1]}")
    if ram_mib > 4096:
        if normal_kib == 0:
            raise RuntimeError(f"-m {ram_mib}M: no Normal zone")
        frame = number(r"memory modern: above 4 GiB: frame (0x[0-9a-f]+) zeroed via direct map", log, 16)
        if frame <= 0xFFFFFFFF:
            raise RuntimeError(f"above-4G test used {frame:#x}")
        if drained_end <= 0x1_0000_0000 or highest <= 0x1_0000_0000:
            raise RuntimeError("drain never reached RAM above 4 GiB")
        summary["above_4g_frame"] = hex(frame)
    elif normal_kib != 0:
        raise RuntimeError(f"-m {ram_mib}M reports a Normal zone")
    if "pdpe1gb" in cpu and ram_mib >= 5120 and giant == 0:
        raise RuntimeError("1 GiB pages supported but none used")
    if "pdpe1gb" not in cpu and giant != 0:
        raise RuntimeError("1 GiB pages used without CPU support")
    pdx003.wait_for_halt(monitor, interrupts_enabled=True)
    return summary


def run(iso, ram_mib, cpu):
    with tempfile.TemporaryDirectory(prefix="paradox-mm-") as directory:
        serial = Path(directory) / "serial.log"
        address = Path(directory) / "qmp.sock"
        machine = ["-machine", "pc"]
        if ram_mib >= 4096:
            machine = [
                "-machine", "pc,memory-backend=ram0",
                "-object", f"memory-backend-ram,id=ram0,size={ram_mib}M,reserve=off",
            ]
        qemu = subprocess.Popen([
            "qemu-system-x86_64", *machine, "-cpu", cpu, "-m", f"{ram_mib}M", "-smp", "1",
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
                    summary = check(monitor, serial, ram_mib, cpu)
                    pdx003.check_running(monitor)
                    monitor.write(b'{"execute":"quit"}\n')
                    monitor.flush()
                    qemu.wait(timeout=10)
                    return summary
        finally:
            if qemu.poll() is None:
                qemu.kill()
                qemu.wait()
            log = pdx003.serial_log(serial)
            for line in log.splitlines():
                if "PANIC" in line or "failed" in line or "fatal" in line:
                    print(line)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--memory", action="append", help="MiB[:cpu] (repeatable)")
    args = parser.parse_args()
    configs = []
    for item in args.memory or DEFAULTS:
        size, _, cpu = item.partition(":")
        configs.append((int(size), cpu or "qemu64"))
    iso = (HERE.parent / "target" / "paradox.iso").resolve()
    try:
        if not iso.is_file():
            raise RuntimeError(f"image missing: {iso}")
        for ram, cpu in configs:
            summary = run(iso, ram, cpu)
            print(f"--- -m {ram}M -cpu {cpu}: {summary}")
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    print("PASS: PDX-008M memory test (" + ", ".join(f"{m} MiB/{c}" for m, c in configs) + ")")
    return 0


if __name__ == "__main__":
    sys.exit(main())
