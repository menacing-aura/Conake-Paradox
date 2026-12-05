#!/usr/bin/env bash
# Build the Paradox kernel and wrap it in a BIOS-bootable ISO (GRUB as the
# temporary Multiboot2 loader). Output: target/paradox.iso
#
# Usage: tools/build-image.sh [debug|release] [--fatal|--memory-fault|--heap-oom|--stack-overflow|--user-fault|--identity-fault]
# The default profile is debug.
# --fatal builds target/paradox-fatal.iso with the intentional #GP enabled.
# --memory-fault builds target/paradox-memory-fault.iso, which reads the
# unmapped PDX-004 scratch page after the memory self-test (expects #PF).
# --heap-oom builds target/paradox-heap-oom.iso with an infallible allocation
# that exceeds the entire heap (expects a kernel panic followed by halt).
# --stack-overflow builds target/paradox-stack-overflow.iso, whose only thread
# recurses into its kernel-stack guard page (expects #DF on the IST1 stack).
# --user-fault builds target/paradox-user-fault.iso to exercise ring 3 faults
# --identity-fault builds target/paradox-identity-fault.iso (PDX-008H): the kernel
#   reads 0x30000000, which the retired bootstrap identity map used to cover
# and verify that the kernel remains operational.
#
# Needs: cargo (toolchain from rust-toolchain.toml), grub-mkrescue,
# grub-file, xorriso, and GRUB's i386-pc modules. On x86 hosts the modules
# come from the grub-pc-bin package (/usr/lib/grub/i386-pc). On non-x86 hosts
# point GRUB_PC_DIR at an extracted copy (see README.md).
set -euo pipefail

cd "$(dirname "$0")/.."
PROFILE="${1:-debug}"
GRUB_PC_DIR="${GRUB_PC_DIR:-/usr/lib/grub/i386-pc}"
ISO="target/paradox.iso"
CARGO_ARGS=()
USAGE="usage: tools/build-image.sh [debug|release] [--fatal|--memory-fault|--heap-oom|--stack-overflow|--user-fault|--identity-fault]"

case "$PROFILE" in
    debug) ;;
    release) CARGO_ARGS+=(--release) ;;
    *) echo "$USAGE" >&2; exit 2 ;;
esac

if [[ "${2:-}" == "--fatal" && $# -eq 2 ]]; then
    ISO="target/paradox-fatal.iso"
    CARGO_ARGS+=(--features test-fatal-exception)
elif [[ "${2:-}" == "--memory-fault" && $# -eq 2 ]]; then
    ISO="target/paradox-memory-fault.iso"
    CARGO_ARGS+=(--features test-unmapped-access)
elif [[ "${2:-}" == "--heap-oom" && $# -eq 2 ]]; then
    ISO="target/paradox-heap-oom.iso"
    CARGO_ARGS+=(--features test-heap-oom)
elif [[ "${2:-}" == "--stack-overflow" && $# -eq 2 ]]; then
    ISO="target/paradox-stack-overflow.iso"
    CARGO_ARGS+=(--features test-stack-overflow)
elif [[ "${2:-}" == "--user-fault" && $# -eq 2 ]]; then
    ISO="target/paradox-user-fault.iso"
    CARGO_ARGS+=(--features test-user-fault)
elif [[ "${2:-}" == "--identity-fault" && $# -eq 2 ]]; then
    ISO="target/paradox-identity-fault.iso"
    CARGO_ARGS+=(--features test-identity-access)
elif [[ $# -gt 1 ]]; then
    echo "$USAGE" >&2
    exit 2
fi

if [[ ! -f "$GRUB_PC_DIR/modinfo.sh" ]]; then
    echo "error: GRUB i386-pc modules not found in $GRUB_PC_DIR (set GRUB_PC_DIR)" >&2
    exit 1
fi

cargo build "${CARGO_ARGS[@]}"

KERNEL="target/x86_64-unknown-none/$PROFILE/paradox-kernel"
grub-file --is-x86-multiboot2 "$KERNEL" || { echo "error: $KERNEL is not a valid Multiboot2 image" >&2; exit 1; }

ISO_ROOT="target/iso-root"
rm -rf "$ISO_ROOT"
mkdir -p "$ISO_ROOT/boot/grub"
cp "$KERNEL" "$ISO_ROOT/boot/paradox-kernel"
cp boot/grub/grub.cfg "$ISO_ROOT/boot/grub/grub.cfg"

grub-mkrescue -d "$GRUB_PC_DIR" -o "$ISO" "$ISO_ROOT" 2>target/grub-mkrescue.log \
    || { cat target/grub-mkrescue.log >&2; exit 1; }

echo "built $ISO ($PROFILE kernel)"
