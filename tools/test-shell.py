#!/usr/bin/env python3
"""PDX-008 userspace foundation + shell test in headless QEMU.

Boots the normal image with COM1 (kernel log) and COM2 (console mirror),
types into the PS/2 keyboard through QMP, and checks the console output:
PID 1 and the ring-3 shell, blocking keyboard input through READ, command
parsing, builtins, programs from the embedded registry, spawn/wait/exit
status, pipes, the user heap, process isolation, malicious programs, crash
reporting, Ctrl+C, line editing and history, frame-leak checks over repeated
launches, and finally `shutdown` (or `reboot` with --reboot) through init.
Also checks the PDX-008H boot checkpoints 1-9 and the platform line.
--bare-metal hides the CPUID hypervisor bit (as on real hardware): shutdown
must only halt, without writing QEMU's emulated power-off ports.
"""

import argparse
import importlib.util
import json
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

TIMEOUT = 30
PROMPT = "paradox> "
SHIFTED = {
    "!": "1", "@": "2", "#": "3", "$": "4", "%": "5", "^": "6", "&": "7", "*": "8",
    "(": "9", ")": "0", "_": "minus", "+": "equal", "{": "bracket_left",
    "}": "bracket_right", ":": "semicolon", '"': "apostrophe", "~": "grave_accent",
    "|": "backslash", "<": "comma", ">": "dot", "?": "slash",
}
PLAIN = {
    " ": "spc", "\n": "ret", "-": "minus", "=": "equal", "[": "bracket_left",
    "]": "bracket_right", ";": "semicolon", "'": "apostrophe", "`": "grave_accent",
    "\\": "backslash", ",": "comma", ".": "dot", "/": "slash",
}


class Guest:
    def __init__(self, monitor, com1, com2):
        self.monitor = monitor
        self.com1 = com1
        self.com2 = com2
        self.position = 0

    def console(self):
        return pdx003.serial_log(self.com2).replace("\r", "")

    def kernel_log(self):
        return pdx003.serial_log(self.com1)

    def wait_for(self, pattern, timeout=TIMEOUT):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            self.alive()
            match = re.search(pattern, self.console()[self.position:])
            if match:
                self.position += match.end()
                return match
            time.sleep(0.05)
        tail = self.console()[self.position:][-600:]
        raise RuntimeError(f"console never matched {pattern!r}; recent output:\n{tail}")

    def alive(self):
        if re.search(r"(KERNEL PANIC|fatal exception)", self.kernel_log()):
            raise RuntimeError("kernel reported a fatal error:\n" + self.kernel_log()[-800:])

    def events(self, keys, down):
        events = [{"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": key}}}
                  for key in keys]
        pdx003.command(self.monitor, "input-send-event", events=events)

    def press(self, *keys):
        self.events(keys, True)
        self.events(tuple(reversed(keys)), False)
        time.sleep(0.015)

    def type(self, text):
        for char in text:
            if char.isalpha() and char.isupper():
                self.press("shift", char.lower())
            elif char.isalnum():
                self.press(char)
            elif char in SHIFTED:
                self.press("shift", SHIFTED[char])
            elif char in PLAIN:
                self.press(PLAIN[char])
            else:
                raise ValueError(f"cannot type {char!r}")

    def run(self, command, expect, timeout=TIMEOUT):
        """Type a command, wait for `expect`, then for the next prompt."""
        self.type(command + "\n")
        match = self.wait_for(expect, timeout)
        self.wait_for(re.escape(PROMPT), timeout)
        print(f"ok: {command}")
        return match


def check_session(guest, monitor, mode):
    guest.wait_for(r"CONAKE PARADOX OS\n")
    for line in ("Kernel entered successfully.", "Scheduler initialized",
                 "Boot checkpoints 1-7 passed", "Starting paradox-init...", "paradox-init: running as PID 1",
                 "Starting Paradox Shell...", "Paradox Shell 0.1",
                 'Type "help" for commands.'):
        guest.wait_for(re.escape(line) + r"\n")
    guest.wait_for(re.escape(PROMPT))
    log = guest.kernel_log()
    if not re.search(r"^\[paradox\] spawn: init pid=1 parent=0 ", log, re.MULTILINE):
        raise RuntimeError("PID 1 was not paradox-init")
    if not re.search(r"^\[paradox\] spawn: shell pid=\d+ parent=1 ", log, re.MULTILINE):
        raise RuntimeError("shell was not started by init")
    # PDX-008H: all nine hardware checkpoints, in order.
    numbers = [int(n) for n in re.findall(r"^\[paradox\] checkpoint (\d)/9: ", log, re.MULTILINE)]
    if numbers != list(range(1, 10)):
        raise RuntimeError(f"boot checkpoints out of order or missing: {numbers}")
    platform = "bare metal" if mode == "bare-metal" else "QEMU/KVM"
    if f"Platform: {platform}" not in guest.console():
        raise RuntimeError(f"console does not report platform {platform}")
    print(f"ok: checkpoints 1-9 in order; platform reported as {platform}")
    # The shell is blocked in READ: the CPU must idle in HLT with IF=1.
    pdx003.wait_for_halt(monitor, interrupts_enabled=True)
    print("ok: boot to shell; idle HLT with IF=1 while the shell waits for input")

    if mode != "full":
        guest.run("pid", r"\n\d+\n")
        return

    guest.run("help", r"Builtins:")
    guest.run("echo \"hello   paradox\" 'x y' a\\ b", r"\nhello   paradox x y a b\n")
    guest.run("pid", r"\n(\d+)\n")
    guest.run("tid", r"\n(\d+)\n")
    guest.run("version", r"Paradox Shell 0\.1, v0\.0\.1 \(PDX-008M\) \(syscall ABI v3\)")
    guest.run("uname -a", r"Paradox v0\.0\.1 \(PDX-008M\) [\w.-]+ x86_64")
    guest.run("uptime", r"up [\d.ms ]+\(\d+ ticks\)")
    guest.run("ps", r"\s+1\s+0 running .*init\n(.|\n)*shell")
    guest.run("threads", r"idle")
    guest.run("mem", r"usable \d+ KiB, free \d+ KiB(.|\n)*RAM discovered \d+ MiB, managed \d+ MiB, highest managed \d+ MiB, MAXPHYADDR \d+ bits\n(.|\n)*free by zone: DMA \d+ KiB, DMA32 \d+ MiB, Normal \d+ MiB")
    guest.run("hello world", r"Hello from Paradox userspace! \(pid \d+, tid \d+, ring 3\)\n  arg 1: world\n")
    guest.run("run hello", r"Hello from Paradox userspace!")
    guest.run("calc 2*(3+4)-10/5", r"2\*\(3\+4\)-10/5 = 12\n")
    guest.run("calc 1/0", r"calc: division by zero")
    guest.run("echo $?", r"\n1\n")
    guest.run("sysinfo", r"Syscall ABI     v3\n(.|\n)*Processes       \d+")
    guest.run("uptime", r"up ")
    guest.run("meminfo", r"User heap test   Box\+Vec\(20000\)\+String: PASS")
    guest.run("procdemo", r"pipe carried \d+ bytes(.|\n)*3 concurrent children exited, status sum 6")
    guest.run("hello one two | wc", r"\n3 lines, \d+ words, \d+ bytes\n")
    guest.run("utest isolation", r"same VA, separate memory: PASS")
    guest.run("utest attack", r"utest attack: PASS\n", timeout=60)
    guest.run("crash-test", r"Process \d+ crashed: page fault at 0x0 \(rip=0x[0-9a-f]+, error=0x[0-9a-f]+\)")
    guest.run("echo $?", r"\n142\n")
    guest.run("bench", r"bench: 2000 syscalls")
    # Debug builds: a userspace panic exits 101; release builds have no panic-test.
    guest.run("panic-test", r"(panic: (.|\n)*?utest panic requested(.|\n)*\[utest exited with status 101\]|unknown command 'panic-test')")
    guest.run("nosuchprogram", r"unknown command 'nosuchprogram'")
    guest.run("echo $?", r"\n127\n")
    guest.run("echo \"unterminated", r"unterminated double quote")
    guest.run("sleep 300ms", r"")
    guest.run("utest spawnloop 20", r"utest spawnloop: 20/20 launches, free frames (\d+) -> \1, kernel heap (\d+) -> \2 bytes: PASS", timeout=90)

    # Line editing: backspace, cursor movement and history.
    guest.type("echo hx")
    guest.press("backspace")
    guest.type("i\n")
    guest.wait_for(r"\nhi\n")
    guest.wait_for(re.escape(PROMPT))
    guest.type("echo ac")
    guest.press("left")
    guest.type("b\n")
    guest.wait_for(r"\nabc\n")
    guest.wait_for(re.escape(PROMPT))
    guest.press("up")
    guest.press("up")
    guest.type("\n")
    guest.wait_for(r"\nhi\n")
    guest.wait_for(re.escape(PROMPT))
    guest.run("history", r"echo hi\n.*echo abc\n")
    print("ok: backspace, left-arrow insert, history recall")

    # Ctrl+C terminates a CPU-bound foreground program; the shell survives.
    guest.type("utest spin\n")
    time.sleep(0.5)
    guest.press("ctrl", "c")
    guest.wait_for(r"Process \d+ was terminated")
    guest.wait_for(re.escape(PROMPT))
    guest.run("echo after-ctrl-c", r"\nafter-ctrl-c\n")
    print("ok: Ctrl+C terminated the foreground program")

    guest.run("ps", r"PID")
    listing = guest.console()[guest.console().rfind("  PID  PPID"):]
    rows = [line for line in listing.splitlines()[1:] if re.match(r"\s+\d+\s", line)]
    if len(rows) != 2 or "zombie" in listing:
        raise RuntimeError(f"expected only init and shell after the session:\n{listing}")
    print("ok: no leaked or zombie processes")


def check_bare_metal_shutdown(guest, monitor):
    """Without the hypervisor bit the kernel must not write the QEMU PM1a
    ports: shutdown halts with a message and QEMU sees no power-off."""
    guest.type("shutdown\n")
    guest.wait_for(r"System halted\. It is safe to turn the power off\.")
    if "[paradox] power: halted (no ACPI power-off)" not in guest.kernel_log():
        raise RuntimeError("kernel did not report the halt")
    pdx003.wait_for_halt(monitor, interrupts_enabled=False)
    status = pdx003.command(monitor, "query-status")
    if status.get("status") != "running":
        raise RuntimeError(f"QEMU left the running state: {status}")
    print("ok: bare-metal shutdown halts without touching the QEMU power ports")


def check_power(guest, monitor, qemu, reboot):
    command = "reboot" if reboot else "shutdown"
    guest.type(command + "\n")
    guest.wait_for(rf"paradox-init: {command} requested, stopping processes\.\.\.")
    guest.wait_for(r"paradox-init: all processes stopped")
    deadline = time.monotonic() + TIMEOUT
    while time.monotonic() < deadline:
        if f"[paradox] power: {command}" in guest.kernel_log():
            break
        time.sleep(0.05)
    else:
        raise RuntimeError("kernel never performed the power action")
    # -no-reboot turns a guest reset into a shutdown; -no-shutdown keeps QEMU
    # alive, so the SHUTDOWN event's reason tells power-off from reset.
    expected = "guest-reset" if reboot else "guest-shutdown"
    deadline = time.monotonic() + TIMEOUT
    while time.monotonic() < deadline:
        reply = pdx003.read_qmp(monitor)
        if reply.get("event") == "SHUTDOWN":
            reason = reply.get("data", {}).get("reason")
            if reason != expected:
                raise RuntimeError(f"expected {expected}, QEMU reported {reason}")
            print(f"ok: {command} reached QEMU ({reason})")
            return
    raise RuntimeError(f"guest did not {command}")


def run(iso, mode, keep=None):
    with tempfile.TemporaryDirectory(prefix="paradox-shell-") as directory:
        com1 = Path(directory) / "com1.log"
        com2 = Path(directory) / "com2.log"
        address = Path(directory) / "qmp.sock"
        qemu = subprocess.Popen([
            "qemu-system-x86_64", "-machine", "pc", "-m", "128M", "-smp", "1",
            *(["-cpu", "qemu64,hypervisor=off"] if mode == "bare-metal" else []),
            "-cdrom", str(iso), "-boot", "d", "-display", "none",
            "-no-reboot", "-no-shutdown", "-S",
            "-serial", f"file:{com1}", "-serial", f"file:{com2}",
            "-qmp", f"unix:{address},server=on,wait=off",
        ])
        try:
            with socket.socket(socket.AF_UNIX) as connection:
                connection.settimeout(TIMEOUT)
                pdx003.connect(connection, address, qemu)
                with connection.makefile("rwb") as monitor:
                    if "QMP" not in pdx003.read_qmp(monitor):
                        raise RuntimeError("invalid QMP greeting")
                    pdx003.command(monitor, "qmp_capabilities")
                    pdx003.command(monitor, "cont")
                    guest = Guest(monitor, com1, com2)
                    check_session(guest, monitor, mode)
                    guest.alive()
                    if mode == "bare-metal":
                        check_bare_metal_shutdown(guest, monitor)
                    else:
                        check_power(guest, monitor, qemu, reboot=(mode == "reboot"))
                    if qemu.poll() is None:
                        monitor.write(b'{"execute":"quit"}\n')
                        monitor.flush()
                        qemu.wait(timeout=5)
        finally:
            if qemu.poll() is None:
                qemu.kill()
                qemu.wait()
            if keep:
                keep.mkdir(parents=True, exist_ok=True)
                (keep / "console.log").write_text(pdx003.serial_log(com2).replace("\r", ""))
                (keep / "kernel.log").write_text(pdx003.serial_log(com1))
            log = pdx003.serial_log(com1)
            if re.search(r"(KERNEL PANIC|fatal exception)", log):
                print(log[-1500:])
                raise RuntimeError("kernel fatal error during the session")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--iso", type=Path)
    parser.add_argument("--reboot", action="store_true", help="short session, then reboot")
    parser.add_argument("--bare-metal", action="store_true",
                        help="hide the hypervisor CPUID bit: short session, shutdown must only halt")
    parser.add_argument("--keep-logs", type=Path, help="copy the console and kernel logs here")
    args = parser.parse_args()
    iso = (args.iso or HERE.parent / "target" / "paradox.iso").resolve()
    try:
        if not iso.is_file():
            raise RuntimeError(f"image missing: {iso} (run tools/build-image.sh first)")
        mode = "bare-metal" if args.bare_metal else "reboot" if args.reboot else "full"
        run(iso, mode, args.keep_logs)
    except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired, json.JSONDecodeError) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    suffix = " (bare-metal power path)" if args.bare_metal else " (reboot)" if args.reboot else " (shutdown)"
    print("PASS: PDX-008 userspace shell test" + suffix)
    return 0


if __name__ == "__main__":
    sys.exit(main())
