#!/usr/bin/env bash
# Automated PDX-002 boot test. Boots target/paradox.iso headless in QEMU,
# captures COM1, dumps the VGA text buffer through the QEMU monitor, and
# checks both for proof of kernel entry. Exit 0 = pass.
set -euo pipefail
cd "$(dirname "$0")/.."

OUT=target/boot-test
rm -rf "$OUT" && mkdir -p "$OUT"
SERIAL="$OUT/serial.log"
MON="$OUT/monitor.sock"
BOOT_WAIT="${BOOT_WAIT:-25}"  # PDX-008M: debug boot runs the memory torture suite (~11 s under TCG)

qemu-system-x86_64 \
    -machine pc -m 128M \
    -cdrom target/paradox.iso -boot d \
    -display none -no-reboot \
    -serial "file:$SERIAL" \
    -monitor "unix:$MON,server,nowait" &
QEMU_PID=$!
stop_qemu() {
    kill "$QEMU_PID" 2>/dev/null || true
    wait "$QEMU_PID" 2>/dev/null || true
}
trap stop_qemu EXIT

sleep "$BOOT_WAIT"

# Save the 80x25 VGA text buffer (0xb8000, 4000 bytes) via the QEMU monitor,
# then decode the character bytes into plain text.
python3 - "$MON" "$OUT/vga.bin" "$OUT/vga.txt" <<'PY'
import os, socket, sys, time
mon, binpath, txtpath = sys.argv[1:4]
sock = socket.socket(socket.AF_UNIX); sock.connect(mon); sock.settimeout(3)
def send(c):
    sock.sendall((c + "\n").encode())
    buf = b""
    while not buf.rstrip().endswith(b"(qemu)"):
        try:
            chunk = sock.recv(4096)
        except socket.timeout:
            break
        if not chunk:
            break
        buf += chunk
try:
    sock.recv(4096)  # monitor greeting
except socket.timeout:
    pass
send('pmemsave 0xb8000 4000 "' + os.path.abspath(binpath) + '"')
for _ in range(50):
    if os.path.exists(binpath) and os.path.getsize(binpath) == 4000:
        break
    time.sleep(0.1)
data = open(binpath, "rb").read()
rows = []
for r in range(25):
    line = data[r*160:(r+1)*160:2]
    rows.append("".join(chr(b) if 32 <= b < 127 else " " for b in line).rstrip())
open(txtpath, "w").write("\n".join(rows) + "\n")
sock.close()
PY

# Stop QEMU directly after the dump. The HMP session can close before a
# queued `quit` has been processed.
stop_qemu
trap - EXIT

echo "----- COM1 serial ($SERIAL) -----"; tr -d '\r' < "$SERIAL"
echo "----- VGA text buffer ($OUT/vga.txt) -----"; sed '/^$/d' "$OUT/vga.txt"
echo "-----"

fail=0
grep -q "\[paradox\] _start() reached" "$SERIAL" || { echo "FAIL: serial missing _start() marker"; fail=1; }
grep -q "multiboot2 magic=0x36d76289" "$SERIAL"   || { echo "FAIL: serial missing multiboot2 magic"; fail=1; }
grep -q "\[paradox\] idle: interrupts enabled" "$SERIAL" || { echo "FAIL: serial missing idle marker"; fail=1; }
grep -q "CONAKE PARADOX OS" "$OUT/vga.txt"        || { echo "FAIL: VGA missing banner"; fail=1; }
grep -q "Kernel entered successfully." "$OUT/vga.txt" || { echo "FAIL: VGA missing entry line"; fail=1; }

if [[ $fail -eq 0 ]]; then echo "PASS: PDX-002 boot test"; else exit 1; fi
