# Conake Paradox OS

Conake Paradox OS is a private, experimental operating system built from scratch.

It is **not a Linux distribution**. The project starts with an independent x86_64 kernel and will grow into its own userspace, graphics stack, package format, app platform, and Paradox Shell.

## Current milestone: v0.0.1 bootstrap

- [x] Freestanding Rust kernel source
- [x] VGA text output primitive
- [x] Panic handler
- [x] x86_64 bare-metal build target
- [x] Multiboot2 boot path + BIOS ISO image (GRUB loader), tested in QEMU
- [x] COM1 serial debug output, tested in QEMU
- [ ] Keyboard interrupts
- [ ] Physical + virtual memory managers
- [ ] Kernel heap
- [ ] Userspace + syscalls
- [ ] Graphical compositor
- [ ] Paradox Hub app store

## Build and boot (PDX-002)

Boot chain: QEMU (SeaBIOS) -> GRUB 2 (temporary Multiboot2 loader, isolated in `boot/`)
-> `_paradox_boot32` trampoline (`kernel/src/arch/x86_64/boot.s`, enters long mode)
-> Rust `_start()`.

Host tools (Debian/Ubuntu):

```bash
sudo apt-get install qemu-system-x86 grub-common grub-pc-bin xorriso mtools
curl -sSf https://sh.rustup.rs | sh   # toolchain is pinned by rust-toolchain.toml (stable)
```

`grub-pc-bin` only exists for x86 hosts. On an arm64 host, extract GRUB's
i386-pc modules from the amd64 package and point `GRUB_PC_DIR` at them:

```bash
curl -LO http://deb.debian.org/debian/pool/main/g/grub2/grub-pc-bin_2.12-9+deb13u4_amd64.deb
dpkg-deb -x grub-pc-bin_2.12-9+deb13u4_amd64.deb /tmp/grubpc
export GRUB_PC_DIR=/tmp/grubpc/usr/lib/grub/i386-pc
```

Build, boot, test:

```bash
cargo build                      # kernel ELF only
tools/build-image.sh             # -> target/paradox.iso (add "release" for a release kernel)
tools/run-qemu.sh                # VGA window + COM1 on this terminal
tools/run-qemu.sh --headless     # COM1 only (Ctrl-A X to quit QEMU)
tools/test-boot.sh               # automated: checks COM1 log + VGA text buffer, exit 0 = PASS
```

Expected COM1 output:

```text
[paradox] _start() reached: Paradox Kernel v0.0.1 (x86_64 long mode)
[paradox] multiboot2 magic=0x36d76289 info=0x...
[paradox] VGA text output written
[paradox] halting
```

Tested in QEMU only (BIOS boot). Not tested on real hardware; no UEFI boot yet.

> Private development repository. Do not publish the repository or release source without explicit project-owner approval.
