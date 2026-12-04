# Conake Paradox OS

Conake Paradox OS is a private, experimental operating system built from scratch.

It is **not a Linux distribution**. The project starts with an independent x86_64 kernel and will grow into its own userspace, graphics stack, package format, app platform, and Paradox Shell.

## Current milestone: v0.0.1 bootstrap

- [x] Freestanding Rust kernel source
- [x] VGA text output primitive
- [x] Panic handler
- [x] x86_64 bare-metal build target
- [ ] Boot protocol / image builder
- [ ] Keyboard interrupts
- [ ] Physical + virtual memory managers
- [ ] Kernel heap
- [ ] Userspace + syscalls
- [ ] Graphical compositor
- [ ] Paradox Hub app store

## Build the kernel

Install Rust, then:

```bash
rustup target add x86_64-unknown-none
cargo build
```

The current bootstrap produces a freestanding kernel ELF. The next milestone wires it into a bootable UEFI/QEMU image.

> Private development repository. Do not publish the repository or release source without explicit project-owner approval.
