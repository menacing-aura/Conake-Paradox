# Paradox fixture filesystem and VFS (PDX-010)

PDX-010 gives Paradox Shell persistent files and directories on a single
disposable QEMU disk. The kernel mounts the filesystem as `/` after
the PDX-009 block-device registry starts. File and directory descriptors
use the existing per-process handle table.

## Fixture and mount gate

ATA discovery remains QEMU TCG only. The filesystem requires the ATA model
`PARADOX PDX010 TEST`, exactly 2,048 sectors of 512 bytes, write and flush
support, and an exact match for all of LBA 0. That sector is the 17 ASCII
bytes `PDX010-DISPOSABLE` followed by zero bytes. The host creates and
formats the disposable fixture explicitly. Boot examines the fixture and
validates the entire metadata table before making the mount available.
An absent, unrecognized, or invalid image leaves the shell usable without
a mounted volume. The mount path issues no writes.

The PDX-008M hardware checkpoint remains gated on MTRR/E820 preflight and
uses the storage-free hardware candidate.

## Disk layout, version 1

All integers on disk are unsigned and little-endian.

| LBA range | Contents |
|---|---|
| 0 | Immutable fixture identity |
| 1–127 | Outside the filesystem |
| 128 | Superblock |
| 129–160 | 32 node records, one record per sector |
| 161–191 | Reserved |
| 192–703 | One 16-sector extent per node slot |
| 704–2047 | Outside the filesystem |

The 512-byte superblock begins with the eight ASCII bytes `PARADOX1`.
The four `u32` values at offsets 8, 12, 16, and 20 are version `1`,
node count `32`, first data LBA `192`, and sectors per extent `16`.
Bytes 24–507 are zero. The `u32` at offset 508 contains the IEEE CRC-32
of bytes 0–507.

An unused node record consists entirely of zero bytes. Each occupied record
uses this encoding.

| Byte offset | Encoding |
|---:|---|
| 0 | `u8` kind. File is 1 and directory is 2 |
| 1 | `u8` name length in bytes |
| 2 | `u16` parent directory slot |
| 4 | `u32` file size in bytes. Directories use zero |
| 8 | `u32` first data LBA. Files use `192 + 16 * slot` and directories use zero |
| 12 | 32-byte name field. Bytes after the name are zero |
| 44 | Zero padding through byte 507 |
| 508 | `u32` IEEE CRC-32 of bytes 0–507 |

Slot 0 is the root directory with an empty name and parent slot 0. Every
other occupied slot names a child of a directory. Siblings have unique
names. Directory enumeration walks the child records in ascending slot
order. Creation takes the lowest free slot, so any mix of files and
directories can consume the 31 available non-root slots. Each file owns
its fixed 8 KiB extent. The filesystem derives I/O addresses from the node
slot and validated byte offset. Directory extents are unused. The mount
keeps a fixed-size node table in memory and transfers file data with bounded
buffers.

Mount checks the exact superblock geometry, checksums, canonical records,
names, file sizes, and the expected extent for each file. It also checks
that every parent is an occupied directory, parent chains reach root
without cycling, and siblings have distinct names. A checksum detects
accidental metadata corruption. It provides no authentication and file
data has no checksum.

Filesystem writes target node records and sectors in the associated file
extent. A growing write flushes file data, then updates and flushes its
node record. Creation and truncation flush their node record before
returning. An I/O failure makes the mounted view unavailable for the
rest of the boot. A device failure or reset during a mutation can leave
partial data or invalid metadata, because the format has no journal or
crash-atomic update guarantee. Truncation sets logical size to zero.
Bytes beyond logical EOF are inaccessible, and stale sector contents
may remain after truncation.

## Paths, descriptors, and ABI

The VFS accepts absolute paths of at most 128 bytes, including separators.
Use one slash between components and `/` for the mount root. Names are
case-sensitive ASCII alphanumerics, underscores, hyphens, and periods.
Each component is at most 32 bytes, and `.` and `..` are invalid names.
An intermediate component must resolve to a directory.

Each process has 16 handle slots shared by console streams, pipes, files,
and directories. Opening a path uses one slot and creates an open
description with its own cursor. Duplicated or inherited handles that
refer to that description share its cursor. A second open starts with
an independent cursor. Closing a handle releases its reference, and
process exit releases its remaining references.

The following calls extend ABI v3 with new numbers. Existing `READ`,
`WRITE`, `CLOSE`, and `DUP` accept the new descriptor types where applicable.
Path arguments are a byte pointer and explicit length.

| Nr | Call | Arguments | Success result |
|---:|---|---|---|
| 24 | `OPEN` | path pointer, length, flags | Handle starting at cursor zero |
| 25 | `STAT` | path pointer, length, `*FileStat` | 0 |
| 26 | `MKDIR` | path pointer, length | 0 |
| 27 | `READDIR` | directory handle, `*DirEntry` | 1 for an entry, 0 at end |

`OPEN` flags are `READ=1`, `WRITE=2`, `CREATE=4`, `EXCLUSIVE=8`, and
`TRUNCATE=16`. Read and write control descriptor access, create permits
an absent final component, exclusive create rejects an existing name,
and truncate resets a writable file to zero length. At least one access
bit is required. `CREATE` and `TRUNCATE` require `WRITE`, and `EXCLUSIVE`
requires `CREATE`. Use a read-only open and `READDIR` for directories.
Nonempty byte I/O on a directory returns `EISDIR`. A file read validates
the output and transfers up to 1,024 bytes per call, advancing the
cursor by the number of bytes read. EOF returns zero.

A file write copies its full input, up to 4,096 bytes per call, before
starting disk I/O. Writes start at the descriptor cursor and may extend
a file up to 8 KiB. A call that would exceed 8 KiB returns `EFBIG` before
changing any sectors. A cursor past EOF after another descriptor
truncates the file returns `EINVAL` on write.

`FileStat` contains `u64 kind` and `u64 size`. `DirEntry` contains one
`FileStat` followed by a zero-padded 32-byte name. The kernel checks user
output ranges before copying metadata to them. A bad descriptor returns
`EBADF`, a full handle table returns `EMFILE`, and an exhausted node
table returns `ENOSPC`. If the fixture is absent or could not be mounted,
filesystem access returns `ENODEV`. If mounted I/O fails, it returns
`EIO`. See [the syscall reference](syscalls.md) for the shared ABI.

## Shell and QEMU tests

Inside a guest with the fixture mounted, a short write can be exercised
through the shell.

```text
mkdir /notes
touch /notes/empty
writefile /notes/hello "hello from Paradox"
ls /notes
stat /notes/hello
cat /notes/hello
```

`ls` without a path lists root. A shell path without a leading slash also
resolves from root. `touch` preserves an existing file's contents.
`writefile` creates or truncates the target and stores the supplied text
without adding a newline.

```bash
for profile in debug release; do
    tools/build-image.sh "$profile"
    tools/test-filesystem.py
done
```

The runner creates temporary raw images, checks whole-image contents after
mutation, and boots the same image again to check persistence. Fault cases
compare every byte of the disk before and after failed mount or file
operations. The hypervisor-hidden case checks that ATA discovery is skipped
even with a matching disk attached. These are QEMU tests.

For an interactive run, create a fixture at a new path. The creation
command refuses to overwrite an existing file.

```bash
tools/build-image.sh debug
tools/test-filesystem.py --create-fixture /tmp/paradox-pdx010.img
qemu-system-x86_64 -accel tcg -machine pc -m 128M -smp 1 -boot d \
    -cdrom target/paradox.iso \
    -drive file=/tmp/paradox-pdx010.img,format=raw,if=none,id=pdx010 \
    -device 'ide-hd,bus=ide.0,unit=0,drive=pdx010,model=PARADOX PDX010 TEST,serial=PDX010-DISPOSABLE'
```
