# Paradox block storage (PDX-009)

PDX-009 provides synchronous block I/O on the QEMU PC reference machine.
The continuation is based on the reviewed PDX-008M hardware-safety candidate
(`780eb44ed2e81887f753bed92ca79fccf85fe06f`). Storage integration is gated on
the PDX-008M laptop checkpoint, including MTRR preflight.

## Kernel interface

`kernel/src/storage/mod.rs` defines `BlockDevice` and a four-slot,
boot-populated registry. `storage::device(index)` obtains a reference to a
device. `storage::info(index)` reads a snapshot of its logical block size,
block count, model, read-only flag, and flush support. The registry releases
its interrupt-safe lock before a reference can perform I/O.

`read_blocks` and `write_blocks` take a starting LBA and a kernel buffer.
The buffer must be a nonempty exact multiple of the logical block size
and can hold up to 128 blocks per call. The entire half-open LBA range
is checked for arithmetic overflow and device bounds before touching
the controller. A successful operation covers the whole buffer. A device
failure during a transfer may leave earlier blocks transferred. The last
attempted write can also have an indeterminate result. Callers must handle
that possibility, and call `flush` when they require completed
writes to reach the backing device. Boot indices are usable as registry
references for this boot and can change with future discovery support.

## QEMU PC driver

`arch/x86_64/ata.rs` probes the primary master on the legacy ATA
compatibility ports `0x1f0–0x1f7` and `0x3f6`. ATA IDENTIFY supplies the
model and geometry. The driver supports 512-byte logical blocks and
LBA28, with capacity capped at 2^28 logical blocks (128 GiB). If the disk
does not advertise FLUSH CACHE, the driver offers read-only access.
The read-only flag describes driver policy. The device may still reject
a particular write at the hardware or backing-file level.

The driver uses synchronous PIO with one ATA command per requested block
and `FLUSH CACHE` for an explicit flush. The command path owns the channel
through an atomic claim. Contending kernel threads receive `Busy`; the
driver leaves maskable interrupts enabled when the caller entered with
them enabled. The controller's own ATA IRQ is disabled with nIEN. The
driver polls alternate status with a cap of 100,000 reads per wait for
busy, data-ready, and completion transitions. A timed-out channel returns
`Timeout` on further requests until reboot to avoid issuing a second
command against an unfinished transfer. Device faults and command errors
are reported separately.

Discovery runs after the paging migration and boot scheduler/process checks.
The probe and fixture self-test run only when CPUID identifies QEMU TCG.
The hardware-default path returns before accessing ATA ports and leaves
the registry empty. Floating status or an absent target also leaves the
registry empty. A packet device or unsupported geometry is logged and skipped.
The normal boot path issues no media writes. PIO uses legacy port I/O and
introduces no mappings in the kernel address space. [T13 ATA/ATAPI command set](https://read.seas.harvard.edu/cs161/2020/pdf/ata-atapi-8.pdf)

The reference guest uses a BIOS PC configuration with legacy IDE enabled.
The driver has no PCI enumeration, DMA, AHCI, NVMe, hotplug, or controller
reset. The poll count gives a finite limit and does not specify a fixed
wall-clock duration. The physical PDX-008M checkpoint uses the storage-free
hardware-safety candidate.

## Userspace metadata

The shell's `diskinfo` builtin calls ABI v3 `STORAGE_INFO` (23), a
read-only metadata query documented in [syscalls.md](syscalls.md).
The syscall copies a fixed 64-byte record after validating the entire
writable output range. An absent index returns `ENODEV`. The metadata
contains no kernel addresses, physical addresses, or device handles.
Block I/O stays in the kernel.

## Disposable test image

Run the disk-present, disk-absent, fixture-mismatch, and hardware-default
checks in both profiles.

```bash
for profile in debug release; do
    tools/build-image.sh "$profile" --storage-test
    tools/test-storage.py
done
```

The runner generates a fresh 1 MiB raw file in a private temporary
directory, attaches it as QEMU `ide.0` unit 0, and boots the CD on a
separate IDE channel. The test disk has model `PARADOX PDX009 TEST` and
2048 sectors of 512 bytes. Each sector encodes its LBA and a reproducible
byte pattern. Sector 0 starts with `PDX009-DISPOSABLE`. The test feature
checks the model, geometry, flush support, and all 512 bytes of sector 0
before writing any sector.

| LBAs | Check |
|---|---|
| 0, 7, 35–37, 2047 | Single-block, multi-block, and last-block reads |
| 2048 and requests crossing 2047 | Read and write rejected |
| 64, 80–82 | Write, overwrite, flush, and read back |
| 63, 65, 79, 83 | Neighbors keep their initial bytes |

After guest shutdown, the runner verifies every byte of the disk image.
Only LBAs 64 and 80–82 may differ on the matching TCG fixture. A disk with
an altered signature must keep every byte. A second matching fixture boots
with `-cpu qemu64,hypervisor=off` to exercise the hardware-default path.
The runner requires the ATA-skip marker, an empty registry in `diskinfo`,
and a byte-identical disk. The guest checks bounded request errors,
repeated I/O, PIT progress and stable resource counts. With and without
the disk, the runner also exercises `diskinfo`, rejects invalid metadata
output buffers, checks process cleanup and reaches the shell prompt.

PDX-010 can build on the registry, checked block requests, capacity and
flush semantics. All on-disk format and directory/file behavior belongs to
a higher layer.
