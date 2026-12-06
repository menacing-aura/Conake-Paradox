#!/usr/bin/env python3
"""Verify storage and the hardware-default probe gate with disposable QEMU disks."""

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
spec = importlib.util.spec_from_file_location("pdx008", HERE / "test-shell.py")
shell = importlib.util.module_from_spec(spec)
spec.loader.exec_module(shell)
qmp = shell.pdx003

BLOCK_SIZE = 512
BLOCK_COUNT = 2048
MODEL = "PARADOX PDX009 TEST"
SERIAL = "PDX009-DISPOSABLE"
WRITTEN = {64: 0xA5, 80: 0x3C, 81: 0x3C, 82: 0x3C}
UPTIME = r"up [\d.ms ]+\((\d+) ticks\)"
MEMINFO = (
    r"Frames +(?P<frames>\d+) free of \d+ tracked\n"
    r"Kernel heap +(?P<heap>\d+) of \d+ bytes in use"
)


def sector(lba, seed=0):
    header = bytes(byte ^ seed for byte in lba.to_bytes(8, "little"))
    payload = bytes(
        (lba * 17 + index * 29 + (index >> 8) * 5 + seed) & 255
        for index in range(8, BLOCK_SIZE)
    )
    return header + payload


def create_disk(path, *, matching_signature):
    image = bytearray(b"".join(sector(lba) for lba in range(BLOCK_COUNT)))
    identity = SERIAL.encode("ascii")
    image[:len(identity)] = identity
    if not matching_signature:
        image[0] ^= 1
    path.write_bytes(image)
    return image


def verify_disk(path, original, *, expect_writes):
    expected = original.copy()
    if expect_writes:
        for lba, seed in WRITTEN.items():
            start = lba * BLOCK_SIZE
            expected[start:start + BLOCK_SIZE] = sector(lba, seed)
    observed = path.read_bytes()
    if len(observed) != len(expected):
        raise RuntimeError(f"test disk changed size to {len(observed)} bytes")
    if observed != expected:
        differing = [
            lba
            for lba in range(BLOCK_COUNT)
            if observed[lba * BLOCK_SIZE:(lba + 1) * BLOCK_SIZE]
            != expected[lba * BLOCK_SIZE:(lba + 1) * BLOCK_SIZE]
        ]
        raise RuntimeError(f"test disk has incorrect bytes at LBAs {differing[:16]}")
    if expect_writes:
        print("ok: four sectors persisted and every other sector stayed unchanged")
    else:
        print("ok: the entire disk stayed unchanged")


def verify_shell(guest, monitor, with_disk, matching_signature, bare_metal):
    shell.check_session(guest, monitor, "bare-metal" if bare_metal else "storage")
    discovery = (
        f'[paradox] storage: ata-pio primary-master device=0 model="{MODEL}" '
        f"blocks={BLOCK_COUNT} block_size={BLOCK_SIZE} read_only=false flush=true"
    )
    if bare_metal:
        markers = ("[paradox] storage: ATA probe skipped outside QEMU TCG",)
    elif not with_disk:
        markers = (
            "[paradox] storage: no ATA primary-master disk",
            "[paradox] storage test: skipped (no block device)",
        )
    elif not matching_signature:
        markers = (discovery, "[paradox] storage test: skipped (fixture signature or pattern mismatch)")
    else:
        markers = (
            discovery,
            "[paradox] storage test: read patterns and last LBA: PASS",
            "[paradox] storage test: invalid requests and boundaries: PASS",
            "[paradox] storage test: overwrite, flush and neighbors: PASS",
            "[paradox] storage test: repeated I/O, timer progress, no leaks: PASS",
            "[paradox] storage test: PASS",
        )
    lines = guest.kernel_log().splitlines()
    if bare_metal:
        storage_lines = [line for line in lines if line.startswith("[paradox] storage")]
        if storage_lines != list(markers):
            raise RuntimeError(f"hardware-default path unexpectedly ran storage: {storage_lines}")
    next_line = 0
    for marker in markers:
        try:
            next_line = lines.index(marker, next_line) + 1
        except ValueError:
            raise RuntimeError(f"storage initialization never reported {marker!r}") from None
        print(marker)

    start_ticks = int(guest.run("uptime", UPTIME)[1])
    before = guest.run("meminfo", MEMINFO).groupdict()
    diskinfo = (
        rf"\nDisk 0 \({MODEL}\), {BLOCK_COUNT} blocks x {BLOCK_SIZE} bytes, "
        r"read-write, flush supported\n"
        if with_disk and not bare_metal
        else r"\nNo block devices detected\.\n"
    )
    for _ in range(3):
        guest.run("diskinfo", diskinfo)
    guest.run("utest diskinfo", r"\nutest diskinfo: metadata boundary: PASS\n")
    after = guest.run("meminfo", MEMINFO).groupdict()
    if before != after:
        raise RuntimeError(f"storage metadata commands leaked resources: {before} -> {after}")
    print("ok: storage metadata commands left frame and kernel heap counts unchanged")

    start = len(guest.console())
    guest.run("ps", r"PID +PPID")
    rows = [
        line.split()[-1]
        for line in guest.console()[start:].splitlines()
        if re.match(r"\s+\d+\s+\d+\s+", line)
    ]
    if rows != ["init", "shell"]:
        raise RuntimeError(f"expected only init and shell, observed {rows}")
    end_ticks = int(guest.run("uptime", UPTIME)[1])
    if end_ticks <= start_ticks:
        raise RuntimeError("timer stopped after storage initialization")
    guest.run("echo storage-ready", r"\nstorage-ready\n")
    qmp.check_running(monitor)
    guest.alive()


def boot(iso, with_disk, *, matching_signature=True, bare_metal=False):
    with tempfile.TemporaryDirectory(prefix="paradox-storage-") as directory:
        work = Path(directory)
        com1 = work / "com1.log"
        com2 = work / "com2.log"
        address = work / "qmp.sock"
        disk = work / "disk.img"
        disk_args = []
        if with_disk:
            original = create_disk(disk, matching_signature=matching_signature)
            disk_args = [
                "-drive", f"file={disk},format=raw,if=none,id=pdx009",
                "-device", f"ide-hd,bus=ide.0,unit=0,drive=pdx009,model={MODEL},serial={SERIAL}",
            ]
        guest_process = subprocess.Popen([
            "qemu-system-x86_64", "-machine", "pc", "-m", "128M", "-smp", "1",
            *(["-cpu", "qemu64,hypervisor=off"] if bare_metal else []),
            "-cdrom", str(iso), "-boot", "d", "-display", "none",
            "-no-reboot", "-no-shutdown", "-S",
            "-serial", f"file:{com1}", "-serial", f"file:{com2}",
            "-qmp", f"unix:{address},server=on,wait=off",
            *disk_args,
        ])
        try:
            with socket.socket(socket.AF_UNIX) as connection:
                connection.settimeout(shell.TIMEOUT)
                qmp.connect(connection, address, guest_process)
                with connection.makefile("rwb") as monitor:
                    if "QMP" not in qmp.read_qmp(monitor):
                        raise RuntimeError("invalid QMP greeting")
                    qmp.command(monitor, "qmp_capabilities")
                    qmp.command(monitor, "cont")
                    guest = shell.Guest(monitor, com1, com2)
                    verify_shell(guest, monitor, with_disk, matching_signature, bare_metal)
                    if bare_metal:
                        shell.check_bare_metal_shutdown(guest, monitor)
                    else:
                        shell.check_power(guest, monitor, guest_process, reboot=False)
                    monitor.write(b'{"execute":"quit"}\n')
                    monitor.flush()
                    status = guest_process.wait(timeout=5)
                    if status != 0:
                        raise RuntimeError(f"QEMU exited with status {status}")
            if with_disk:
                verify_disk(disk, original, expect_writes=matching_signature and not bare_metal)
        except Exception:
            print("COM1 tail:\n" + qmp.serial_log(com1)[-2400:], file=sys.stderr)
            print("COM2 tail:\n" + qmp.serial_log(com2)[-1200:], file=sys.stderr)
            raise
        finally:
            if guest_process.poll() is None:
                guest_process.kill()
                guest_process.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--iso", type=Path)
    args = parser.parse_args()
    iso = (args.iso or HERE.parent / "target" / "paradox-storage-test.iso").resolve()
    try:
        if not iso.is_file():
            raise RuntimeError(f"image missing: {iso} (run tools/build-image.sh debug --storage-test)")
        for with_disk in (True, False):
            print("Booting with disposable ATA disk" if with_disk else "Booting without a disk")
            boot(iso, with_disk)
        print("Booting with an altered fixture signature")
        boot(iso, True, matching_signature=False)
        print("Booting with a disposable disk and the hypervisor bit hidden")
        boot(iso, True, bare_metal=True)
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    print("PASS: PDX-009 storage test")
    return 0


if __name__ == "__main__":
    sys.exit(main())
