#!/usr/bin/env python3
"""Exercise the PDX-003 interrupt paths in headless QEMU using COM1 and QMP."""

import argparse
import os
import json
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile
import time


BOOT_TIMEOUT = float(os.environ.get("PARADOX_BOOT_TIMEOUT", "60"))  # per marker; large debug guests drain millions of frames
START = r"^\[paradox\] _start\(\) reached[^\n]*\n"


def read_qmp(monitor):
    line = monitor.readline()
    if not line:
        raise RuntimeError("QEMU closed its monitor unexpectedly")
    return json.loads(line)


def command(monitor, name, **arguments):
    request = {"execute": name, "arguments": arguments}
    monitor.write(json.dumps(request).encode() + b"\n")
    monitor.flush()
    while True:
        reply = read_qmp(monitor)
        if reply.get("event") in {"RESET", "SHUTDOWN", "STOP", "GUEST_PANICKED"}:
            raise RuntimeError(f"unexpected QEMU event: {reply}")
        if "error" in reply:
            raise RuntimeError(f"QMP {name}: {reply['error']}")
        if "return" in reply:
            return reply["return"]


def check_running(monitor):
    status = command(monitor, "query-status")
    if not status["running"]:
        raise RuntimeError(f"QEMU stopped unexpectedly: {status}")


def connect(connection, address, qemu):
    deadline = time.monotonic() + BOOT_TIMEOUT
    while time.monotonic() < deadline:
        try:
            connection.connect(str(address))
            return
        except (FileNotFoundError, ConnectionRefusedError):
            if qemu.poll() is not None:
                raise RuntimeError(f"QEMU exited before opening QMP ({qemu.returncode})")
            time.sleep(0.05)
    raise RuntimeError("QEMU did not open its monitor")


def serial_log(serial):
    return serial.read_text(errors="replace") if serial.exists() else ""


def wait_for_serial(monitor, serial, pattern, start=0):
    deadline = time.monotonic() + BOOT_TIMEOUT
    while time.monotonic() < deadline:
        check_running(monitor)
        match = re.search(pattern, serial_log(serial)[start:], re.MULTILINE)
        if match:
            return start + match.end()
        time.sleep(0.05)
    raise RuntimeError(f"missing serial output matching {pattern!r}")


def wait_for_halt(monitor, interrupts_enabled):
    deadline = time.monotonic() + 3
    while time.monotonic() < deadline:
        check_running(monitor)
        registers = command(
            monitor, "human-monitor-command", **{"command-line": "info registers"}
        )
        flags = re.search(r"\bRFL=([0-9a-fA-F]+)\b", registers)
        if flags and re.search(r"\bHLT=1\b", registers):
            if bool(int(flags[1], 16) & 0x200) == interrupts_enabled:
                return
        time.sleep(0.05)
    raise RuntimeError(f"CPU did not halt with IF={int(interrupts_enabled)}")


def send_key(monitor, key, down):
    event = {"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": key}}}
    command(monitor, "input-send-event", events=[event])


def test_interrupts(monitor, serial, fatal):
    position = wait_for_serial(monitor, serial, START)
    position = wait_for_serial(monitor, serial, r"^\[paradox\] IDT loaded\n", position)

    if fatal:
        position = wait_for_serial(
            monitor, serial,
            r"^\[paradox\] fatal exception: general protection fault vector=13 "
            r"error=0xfff8 rip=0x[0-9a-fA-F]+\n",
            position,
        )
        wait_for_serial(monitor, serial, r"^\[paradox\] fatal exception: halted\n", position)
        wait_for_halt(monitor, interrupts_enabled=False)
        return

    for marker in (
        "breakpoint handler entered",
        "breakpoint test: PASS",
        "interrupts initialized",
        "idle: interrupts enabled",
        "timer alive",
    ):
        position = wait_for_serial(monitor, serial, r"^\[paradox\] " + marker + "\n", position)
    wait_for_halt(monitor, interrupts_enabled=True)

    for key in "ab":
        send_key(monitor, key, down=True)
        position = wait_for_serial(monitor, serial, rf"^\[paradox\] key: {key.upper()}\n", position)
        send_key(monitor, key, down=False)

    # Give the final release IRQ time to run before checking the complete log.
    time.sleep(0.2)
    check_running(monitor)
    output = serial_log(serial)
    keys = re.findall(r"^\[paradox\] key: (.+)$", output, re.MULTILINE)
    if keys != ["A", "B"]:
        raise RuntimeError(f"expected exactly one press for A and B in order, observed {keys}")
    if output.count("[paradox] timer alive\n") != 1:
        raise RuntimeError("expected exactly one timer activity marker")
    if re.search(r"^\[paradox\] (fatal exception|KERNEL PANIC)", output, re.MULTILINE):
        raise RuntimeError("normal interrupt test encountered a fatal kernel error")


def run_qemu(iso, fatal, *, check_guest=test_interrupts):
    with tempfile.TemporaryDirectory(prefix="paradox-qemu-") as directory:
        serial = Path(directory) / "serial.log"
        address = Path(directory) / "qmp.sock"
        # Connect before the first guest instruction to observe any reset.
        qemu = subprocess.Popen([
            "qemu-system-x86_64", "-machine", "pc", "-m", "128M", "-smp", "1",
            "-cdrom", str(iso), "-boot", "d", "-display", "none",
            "-no-reboot", "-no-shutdown", "-S", "-serial", f"file:{serial}",
            "-qmp", f"unix:{address},server=on,wait=off",
        ])
        try:
            with socket.socket(socket.AF_UNIX) as connection:
                connection.settimeout(3)
                connect(connection, address, qemu)
                with connection.makefile("rwb") as monitor:
                    if "QMP" not in read_qmp(monitor):
                        raise RuntimeError("invalid QMP greeting")
                    command(monitor, "qmp_capabilities")
                    command(monitor, "cont")
                    check_guest(monitor, serial, fatal)
                    check_running(monitor)
                    if len(re.findall(START, serial_log(serial), re.MULTILINE)) != 1:
                        raise RuntimeError("kernel entry must be observed exactly once")
                    # Quit only after the guest has passed all checks. QMP
                    # sends an intentional shutdown event at this point.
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
            print(serial_log(serial), end="", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--iso", type=Path, help="override the image from tools/build-image.sh")
    parser.add_argument(
        "--fatal", action="store_true", help="test an ISO built with test-fatal-exception"
    )
    args = parser.parse_args()
    image = "paradox-fatal.iso" if args.fatal else "paradox.iso"
    iso = args.iso or Path(__file__).resolve().parents[1] / "target" / image
    try:
        if not iso.is_file():
            raise RuntimeError(f"image missing: {iso} (run tools/build-image.sh first)")
        run_qemu(iso.resolve(), args.fatal)
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    mode = "fatal exception" if args.fatal else "interrupts and keyboard"
    print(f"PASS: PDX-003 {mode} test")
    return 0


if __name__ == "__main__":
    sys.exit(main())
