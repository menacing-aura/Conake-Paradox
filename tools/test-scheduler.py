#!/usr/bin/env python3
"""PDX-006 scheduler and kernel-thread test in headless QEMU (COM1 + QMP).

Normal mode checks the boot-time scheduler self-test: yield, guarded stack
layout, the exact cooperative interleaving of threads A/B/C, timer
preemption of two never-yielding threads, and thread exit/reaping with stack
frames returned. It then proves the kernel is still alive (HLT idle with
IF=1, keyboard IRQ). --stack-overflow expects an image built with
`tools/build-image.sh <profile> --stack-overflow` and checks that a thread
overflowing into its guard page ends in a reported #DF with IF=0.
"""

import argparse
import importlib.util
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("pdx003", HERE / "test-interrupts.py")
pdx003 = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pdx003)

MARKERS = [
    r"\[paradox\] heap test: PASS",
    r"\[paradox\] scheduler initialized \(round-robin, quantum=2 ticks, 16 KiB stacks \+ 16 KiB guard\)",
    r"\[paradox\] idle: interrupts enabled",
    r"\[paradox\] scheduler test: running as thread 1 \(sched-test\), yield_now: PASS",
    r"\[paradox\] scheduler test: stack layout: 16 KiB RW/NX/supervisor \+ 16 KiB unmapped guard: PASS",
    r"\[thread A\] tick 1",
    r"\[paradox\] scheduler test: cooperative interleave: 3 threads x 3 ticks done",
    r"\[paradox\] scheduler test: preemption: D switched in \d+ times, preempted \d+; "
    r"E switched in \d+ times, preempted \d+: PASS",
    r"\[paradox\] scheduler test: lifecycle: 5 threads exited and reaped, "
    r"stack frames returned \(\d+ free\): PASS",
    r"\[paradox\] scheduler test: \d+ context switches so far, \d+ live threads",
    r"\[paradox\] scheduler test: PASS",
]
EXPECTED_TICKS = [f"{name}{round}" for round in (1, 2, 3) for name in "ABC"]


def expect(monitor, serial, position, pattern):
    return pdx003.wait_for_serial(monitor, serial, r"^" + pattern + r"\n", position)


def check_normal(monitor, serial):
    position = pdx003.wait_for_serial(monitor, serial, pdx003.START)
    for marker in MARKERS:
        position = expect(monitor, serial, position, marker)
    pdx003.wait_for_halt(monitor, interrupts_enabled=True)
    pdx003.send_key(monitor, "a", down=True)
    expect(monitor, serial, position, r"\[paradox\] key: A")
    pdx003.send_key(monitor, "a", down=False)

    output = pdx003.serial_log(serial)
    ticks = [a + b for a, b in re.findall(r"^\[thread ([A-Z])\] tick (\d+)$", output, re.MULTILINE)]
    if ticks != EXPECTED_TICKS:
        raise RuntimeError(f"thread interleaving {ticks} != {EXPECTED_TICKS}")
    d_pre, e_pre = map(int, re.search(r"preempted (\d+); E .* preempted (\d+)", output).groups())
    if d_pre < 2 or e_pre < 2:
        raise RuntimeError(f"insufficient preemption D={d_pre} E={e_pre}")
    if re.search(r"(fatal exception|KERNEL PANIC)", output):
        raise RuntimeError("scheduler run hit a fatal error")
    if output.count("[paradox] timer alive\n") != 1:
        raise RuntimeError("expected exactly one timer activity marker")


def check_overflow(monitor, serial):
    position = pdx003.wait_for_serial(monitor, serial, pdx003.START)
    position = expect(monitor, serial, position, r"\[paradox\] scheduler test: PASS")
    position = expect(monitor, serial, position, r"\[paradox\] scheduler test: overflowing a thread stack")
    position = expect(
        monitor, serial, position,
        r"\[paradox\] fatal exception: double fault vector=8 error=0x0 rip=0x[0-9a-f]+",
    )
    expect(monitor, serial, position, r"\[paradox\] fatal exception: halted")
    pdx003.wait_for_halt(monitor, interrupts_enabled=False)


def run(iso, overflow):
    with tempfile.TemporaryDirectory(prefix="paradox-sched-") as directory:
        serial = Path(directory) / "serial.log"
        address = Path(directory) / "qmp.sock"
        qemu = subprocess.Popen([
            "qemu-system-x86_64", "-machine", "pc", "-m", "128M", "-smp", "1",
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
                    if overflow:
                        check_overflow(monitor, serial)
                    else:
                        check_normal(monitor, serial)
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
            print("\n".join(
                line for line in log.splitlines()
                if "scheduler" in line or "[thread" in line or "fatal" in line
            ))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--iso", type=Path)
    parser.add_argument("--stack-overflow", action="store_true")
    parser.add_argument("--repeat", type=int, default=3, help="boots in normal mode (default 3)")
    args = parser.parse_args()
    image = "paradox-stack-overflow.iso" if args.stack_overflow else "paradox.iso"
    iso = (args.iso or HERE.parent / "target" / image).resolve()
    runs = 1 if args.stack_overflow else max(1, args.repeat)
    try:
        if not iso.is_file():
            raise RuntimeError(f"image missing: {iso} (run tools/build-image.sh first)")
        for attempt in range(1, runs + 1):
            print(f"--- boot {attempt}/{runs} ---")
            run(iso, args.stack_overflow)
    except (OSError, RuntimeError, ValueError, AttributeError, subprocess.TimeoutExpired) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    mode = "stack-overflow guard" if args.stack_overflow else f"scheduler ({runs} boots)"
    print(f"PASS: PDX-006 {mode} test")
    return 0


if __name__ == "__main__":
    sys.exit(main())
