#!/usr/bin/env python3
"""Create a disposable PDX-010 fixture or exercise its VFS in headless QEMU."""

import argparse
import importlib.util
from pathlib import Path
import re
import socket
import struct
import subprocess
import sys
import tempfile
import zlib

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("pdx008", HERE / "test-shell.py")
shell = importlib.util.module_from_spec(spec)
spec.loader.exec_module(shell)
qmp = shell.pdx003

SECTOR_SIZE = 512
SECTORS = 2048
SUPERBLOCK = 128
NODE_START = 129
DATA_START = 192
NODE_COUNT = 32
FILE_SECTORS = 16
MODEL = "PARADOX PDX010 TEST"
SIGNATURE = b"PDX010-DISPOSABLE"
MOUNTED = "[paradox] vfs: mounted PDX-010 fixture"
REJECTED = "[paradox] vfs: rejected invalid PDX-010 filesystem"
ATA_SKIPPED = "[paradox] storage: ATA probe skipped outside QEMU TCG"
DIR = 2
FILE = 1


def checksummed(payload):
    body = payload.ljust(SECTOR_SIZE - 4, b"\0")
    return body + struct.pack("<I", zlib.crc32(body))


def file_start(slot):
    return DATA_START + FILE_SECTORS * slot


def node(kind, slot, name=b"", *, parent=0, size=0, first_data=None):
    if first_data is None:
        first_data = file_start(slot) if kind == FILE else 0
    return checksummed(struct.pack("<BBHII", kind, len(name), parent, size, first_data) + name)


def set_sector(image, lba, data):
    start = lba * SECTOR_SIZE
    assert len(data) == SECTOR_SIZE and 0 <= lba < SECTORS
    image[start:start + SECTOR_SIZE] = data


def new_fixture():
    # Distinct sentinels make unrelated sectors a meaningful guard for writes.
    image = bytearray(b"".join(
        struct.pack("<Q", lba) + bytes([lba % 251 + 1]) * (SECTOR_SIZE - 8)
        for lba in range(SECTORS)
    ))
    start = SUPERBLOCK * SECTOR_SIZE
    end = (DATA_START + FILE_SECTORS * NODE_COUNT) * SECTOR_SIZE
    image[start:end] = bytes(end - start)
    set_sector(image, 0, SIGNATURE.ljust(SECTOR_SIZE, b"\0"))
    set_sector(image, SUPERBLOCK, checksummed(
        struct.pack("<8sIIII", b"PARADOX1", 1, NODE_COUNT, DATA_START, FILE_SECTORS)
    ))
    set_sector(image, NODE_START, node(DIR, 0))
    return image


def changed_sectors(before, after):
    return [
        lba for lba in range(SECTORS)
        if before[lba * SECTOR_SIZE:(lba + 1) * SECTOR_SIZE]
        != after[lba * SECTOR_SIZE:(lba + 1) * SECTOR_SIZE]
    ]


def describe_sectors(lbas):
    ranges = []
    for lba in lbas:
        if ranges and lba == ranges[-1][1] + 1:
            ranges[-1][1] = lba
        else:
            ranges.append([lba, lba])
    return ", ".join(str(a) if a == b else f"{a}-{b}" for a, b in ranges) or "none"


def verify_image(disk, before, expected):
    actual = disk.read_bytes()
    if len(actual) != len(expected):
        raise RuntimeError(f"disk size changed from {len(expected)} to {len(actual)}")
    if actual != expected:
        bad = describe_sectors(changed_sectors(expected, actual))
        raise RuntimeError(f"unexpected bytes in LBAs {bad}")
    lbas = describe_sectors(changed_sectors(before, actual))
    print(f"ok: whole image matches expected bytes, changed LBAs: {lbas}")


def expect_output(guest, command, pattern):
    # Match the output after the terminal echoes the command. This can also
    # distinguish an empty directory listing from one containing extra entries.
    guest.type(command + "\n")
    guest.wait_for(re.escape(command) + r"\n")
    output = guest.wait_for(r"(?s)^(.*?)" + re.escape(shell.PROMPT))[1]
    if not re.fullmatch(pattern, output):
        raise RuntimeError(f"{command!r}: expected {pattern!r}, got {output!r}")
    print(f"ok: {command}")


def boot(iso, disk, exercise, *, bare_metal=False):
    with tempfile.TemporaryDirectory(prefix="paradox-vfs-qmp-") as directory:
        work = Path(directory)
        com1 = work / "com1.log"
        com2 = work / "com2.log"
        address = work / "qmp.sock"
        disk_args = []
        if disk is not None:
            disk_args = [
                "-drive", f"file={disk},format=raw,if=none,id=pdx010",
                "-device", f"ide-hd,bus=ide.0,unit=0,drive=pdx010,model={MODEL},serial=PDX010-DISPOSABLE",
            ]
        qemu = subprocess.Popen([
            "qemu-system-x86_64", "-machine", "pc", "-accel", "tcg", "-m", "128M", "-smp", "1",
            *(["-cpu", "qemu64,hypervisor=off"] if bare_metal else []),
            "-cdrom", str(iso), "-boot", "d", "-display", "none",
            "-no-reboot", "-no-shutdown", "-S",
            "-serial", f"file:{com1}", "-serial", f"file:{com2}",
            "-qmp", f"unix:{address},server=on,wait=off", *disk_args,
        ])
        try:
            with socket.socket(socket.AF_UNIX) as connection:
                connection.settimeout(shell.TIMEOUT)
                qmp.connect(connection, address, qemu)
                with connection.makefile("rwb") as monitor:
                    if "QMP" not in qmp.read_qmp(monitor):
                        raise RuntimeError("invalid QMP greeting")
                    qmp.command(monitor, "qmp_capabilities")
                    qmp.command(monitor, "cont")
                    guest = shell.Guest(monitor, com1, com2)
                    shell.check_session(guest, monitor, "bare-metal" if bare_metal else "vfs")
                    exercise(guest)
                    guest.alive()
                    if bare_metal:
                        shell.check_bare_metal_shutdown(guest, monitor)
                    else:
                        shell.check_power(guest, monitor, qemu, reboot=False)
                    monitor.write(b'{"execute":"quit"}\n')
                    monitor.flush()
                    status = qemu.wait(timeout=5)
                    if status != 0:
                        raise RuntimeError(f"QEMU exited with status {status}")
        except Exception:
            print("COM1 tail:\n" + qmp.serial_log(com1)[-2600:], file=sys.stderr)
            print("COM2 tail:\n" + qmp.serial_log(com2)[-1600:], file=sys.stderr)
            raise
        finally:
            if qemu.poll() is None:
                qemu.kill()
                qemu.wait()


def require_mount(guest):
    if MOUNTED not in guest.kernel_log().splitlines():
        raise RuntimeError("valid PDX-010 fixture did not mount")


def check_shell_files(guest):
    require_mount(guest)
    expect_output(guest, "ls /", r"notes/\n")
    expect_output(guest, "ls /notes", r"msg\n")
    expect_output(guest, "stat /notes", r"directory 0 bytes\n")
    expect_output(guest, "stat /notes/msg", r"file 11 bytes\n")
    expect_output(guest, "cat /notes/msg", r"one message")


def create_shell_files(guest):
    require_mount(guest)
    expect_output(guest, "ls", "")
    expect_output(guest, "stat /", r"directory 0 bytes\n")
    expect_output(guest, "mkdir /notes", "")
    expect_output(guest, "touch /notes/msg", "")
    expect_output(guest, "stat /notes/msg", r"file 0 bytes\n")
    expect_output(guest, 'writefile /notes/msg "one message"', "")
    check_shell_files(guest)
    expect_output(guest, "mkdir /notes", r"mkdir: (already exists|file exists)\n")
    expect_output(guest, "cat /missing", r"cat: no such (file or directory|program|file|entry|path)\n")
    expect_output(guest, "echo $?", r"1\n")


def shell_and_persistence(iso, disk):
    print("Booting a clean host-initialized fixture and exercising the shell")
    before = new_fixture()
    disk.write_bytes(before)
    expected = before.copy()
    set_sector(expected, NODE_START + 1, node(DIR, 1, b"notes"))
    set_sector(expected, NODE_START + 2, node(FILE, 2, b"msg", parent=1, size=11))
    set_sector(expected, file_start(2), b"one message".ljust(SECTOR_SIZE, b"\0"))
    boot(iso, disk, create_shell_files)
    verify_image(disk, before, expected)
    print("Restarting QEMU with the same fixture to check persistence")
    boot(iso, disk, check_shell_files)
    verify_image(disk, expected, expected)


def check_abi(iso, disk, *, full):
    label = "fs-full" if full else "fs"
    print(f"Booting a clean fixture for utest {label}")
    before = new_fixture()
    disk.write_bytes(before)
    expected = before.copy()
    if full:
        for slot in range(1, NODE_COUNT):
            name = f"fill{slot - 1:02}".encode("ascii")
            set_sector(expected, NODE_START + slot, node(FILE, slot, name))
    else:
        size = FILE_SECTORS * SECTOR_SIZE
        set_sector(expected, NODE_START + 1, node(FILE, 1, b"abi", size=size))
        for index in range(FILE_SECTORS):
            set_sector(expected, file_start(1) + index, bytes([ord("A") + index]) * SECTOR_SIZE)

    def exercise(guest):
        require_mount(guest)
        guest.run(f"utest {label}", rf"\nutest {label}: PASS\n", timeout=60)
        expect_output(guest, "echo $?", r"0\n")

    boot(iso, disk, exercise)
    verify_image(disk, before, expected)


def check_unavailable(iso, disk, *, reason=None, reject=False, bare_metal=False):
    def exercise(guest):
        lines = guest.kernel_log().splitlines()
        rejected = any(line.startswith(REJECTED) for line in lines)
        if MOUNTED in lines or (reject and not rejected):
            raise RuntimeError(f"unexpected mount outcome for {reason}")
        if bare_metal:
            storage = [line for line in lines if line.startswith("[paradox] storage")]
            if storage != [ATA_SKIPPED]:
                raise RuntimeError(f"hidden-hypervisor guest touched the ATA path: {storage}")
            expect_output(guest, "diskinfo", r"No block devices detected\.\n")
        expect_output(guest, "writefile /unexpected forbidden", r"writefile: no such device\n")

    print(f"Checking that the VFS remains unavailable for {reason}")
    before = disk.read_bytes() if disk is not None else None
    boot(iso, disk, exercise, bare_metal=bare_metal)
    if disk is not None:
        verify_image(disk, before, before)


def rejected_fixtures(iso, disk):
    image = new_fixture()
    image[SECTOR_SIZE - 1] = 1  # Prefix still matches, full sector does not.
    disk.write_bytes(image)
    check_unavailable(iso, disk, reason="mismatched fixture identity")

    image = new_fixture()
    set_sector(image, SUPERBLOCK, bytes(SECTOR_SIZE))
    set_sector(image, NODE_START, bytes(SECTOR_SIZE))
    disk.write_bytes(image)
    check_unavailable(iso, disk, reason="uninitialized matching disk", reject=True)

    image = new_fixture()
    image[NODE_START * SECTOR_SIZE + 508] ^= 1
    disk.write_bytes(image)
    check_unavailable(iso, disk, reason="corrupt metadata checksum", reject=True)

    image = new_fixture()
    # These corrupt records have valid checksums, so mount must check structure.
    set_sector(image, NODE_START + 1, node(DIR, 1, b"cycle", parent=1))
    disk.write_bytes(image)
    check_unavailable(iso, disk, reason="directory parent cycle", reject=True)

    image = new_fixture()
    set_sector(image, NODE_START + 1, node(FILE, 1, b"outside", size=1, first_data=SECTORS))
    disk.write_bytes(image)
    check_unavailable(iso, disk, reason="out-of-range file extent", reject=True)

    disk.write_bytes(new_fixture())
    check_unavailable(iso, disk, reason="matching disk with CPUID hypervisor bit hidden", bare_metal=True)
    check_unavailable(iso, None, reason="no disk")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--iso", type=Path, help="normal Paradox ISO to test (default target/paradox.iso)")
    mode.add_argument("--create-fixture", type=Path, help="create a fresh raw fixture, then stop")
    args = parser.parse_args()
    try:
        if args.create_fixture is not None:
            with args.create_fixture.open("xb") as output:
                output.write(new_fixture())
            print(f"created {args.create_fixture} ({SECTORS} sectors of {SECTOR_SIZE} bytes)")
            return 0
        iso = (args.iso or HERE.parent / "target" / "paradox.iso").resolve()
        if not iso.is_file():
            raise RuntimeError(f"image missing: {iso} (run tools/build-image.sh debug)")
        with tempfile.TemporaryDirectory(prefix="paradox-pdx010-") as directory:
            disk = Path(directory) / "fixture.img"
            shell_and_persistence(iso, disk)
            check_abi(iso, disk, full=False)
            check_abi(iso, disk, full=True)
            rejected_fixtures(iso, disk)
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    print("PASS: PDX-010 filesystem test")
    return 0


if __name__ == "__main__":
    sys.exit(main())
