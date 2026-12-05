#!/usr/bin/env bash
# Boot target/paradox.iso in QEMU with COM1 on this terminal.
#   tools/run-qemu.sh            # VGA window + serial on stdio
#   tools/run-qemu.sh --headless # no display, serial on stdio (Ctrl-A X quits)
set -euo pipefail
cd "$(dirname "$0")/.."

DISPLAY_ARGS=()
if [[ "${1:-}" == "--headless" ]]; then
    DISPLAY_ARGS=(-display none)
fi

exec qemu-system-x86_64 \
    -machine pc -m 128M \
    -cdrom target/paradox.iso -boot d \
    -serial stdio -no-reboot \
    "${DISPLAY_ARGS[@]}"
