# Paradox syscall ABI v1

Status: implemented and tested in QEMU. The ABI is interrupt-gate based:
userspace executes `INT 0x80`; the kernel entry is at DPL 3.

## Calling convention

- `RAX`: syscall number and return value
- `RDI`, `RSI`, `RDX`: arguments
- `RDX`: second return value for `IDS`
- Negative return values are two's-complement Linux-style errno values

| Number | Name | Arguments | Return |
|---:|---|---|---|
| 0 | `VERSION` | none | ABI version (`1`) |
| 1 | `WRITE` | `RDI=user_address`, `RSI=length` | bytes written or negative errno |
| 2 | `YIELD` | none | `0` after scheduling resumes |
| 3 | `EXIT` | `RDI=status` | does not return |
| 4 | `IDS` | none | `RAX=PID`, `RDX=TID` |

Initial errno values:

- `-14` (`BAD_ADDRESS`): invalid or inaccessible userspace pointer/range
- `-22` (`INVALID_ARGUMENT`): invalid argument or output encoding
- `-38` (`NO_SYSCALL`): unknown syscall number

## Pointer validation

For `WRITE`, the kernel validates:

1. the start and `length` do not overflow;
2. the address is canonical;
3. the complete requested range is inside the data/stack region;
4. every page is present and has effective `USER` and `WRITABLE` permissions;
5. the kernel validates all pages before copying; and
6. the output is bounded to 128 bytes and printable ASCII.

The syscall handler does not expose kernel addresses or pass raw userspace
pointers through to memory helpers. Invalid pointers return `BAD_ADDRESS` instead
of dereferencing the caller's virtual address.

## Entry and return

`INT 0x80` uses the calling thread's TSS `RSP0` kernel stack. The interrupt
frame is normalized in assembly and dispatch updates `RAX`/`RDX` for IRETQ
return. `YIELD` and `EXIT` integrate with the existing scheduler.
