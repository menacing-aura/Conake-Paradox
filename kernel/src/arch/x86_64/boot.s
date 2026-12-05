# Conake Paradox OS - x86_64 Multiboot2 entry trampoline (PDX-002)
#
# GRUB (or any Multiboot2 loader) enters here in 32-bit protected mode with
# paging off, EAX = Multiboot2 magic and EBX = physical address of the
# Multiboot2 boot information structure.
#
# This stub: verifies the Multiboot2 magic, verifies CPU long-mode support,
# maps the first 1 GiB of physical memory twice with 2 MiB pages (identity,
# for this stub and early physical access, and at KERNEL_VMA =
# 0xffffffff80000000, where the kernel is linked: PDX-008HH), enables PAE +
# long mode + paging, loads a minimal 64-bit GDT and jumps to the
# higher-half Rust kernel `_start()`. Only this stub is linked low; it uses
# the linker's *_phys symbols because paging is off while it runs. The
# kernel's address-space switch (memory/kspace.rs) drops the identity half.
# The bootloader is only used to load this ELF; everything after this entry
# point is owned by Paradox.

.set MB2_MAGIC,        0xE85250D6
.set MB2_ARCH_I386,    0
.set MB2_BOOT_MAGIC,   0x36D76289

# ---------------------------------------------------------------------------
# Multiboot2 header (must be 8-byte aligned and within the first 32 KiB).
# ---------------------------------------------------------------------------
.section .multiboot2, "a"
.balign 8
mb2_header_start:
    .long MB2_MAGIC
    .long MB2_ARCH_I386
    .long mb2_header_end - mb2_header_start
    .long 0x100000000 - (MB2_MAGIC + MB2_ARCH_I386 + (mb2_header_end - mb2_header_start))
    # end tag
    .short 0
    .short 0
    .long 8
mb2_header_end:

# ---------------------------------------------------------------------------
# 32-bit entry
# ---------------------------------------------------------------------------
.section .text.boot32, "ax"
.code32
.global _paradox_boot32
_paradox_boot32:
    cli
    cld
    movl $paradox_boot_stack_top_phys, %esp

    # Save boot handoff values for later kernel milestones (PDX-004 memory map).
    movl %eax, paradox_mb2_magic_phys
    movl %ebx, paradox_mb2_info_phys

    cmpl $MB2_BOOT_MAGIC, %eax
    jne .Lerr_no_mb2

    # CPUID extended function 0x80000001 must exist and report LM (bit 29).
    movl $0x80000000, %eax
    cpuid
    cmpl $0x80000001, %eax
    jb .Lerr_no_lm
    movl $0x80000001, %eax
    cpuid
    testl $(1 << 29), %edx
    jz .Lerr_no_lm

    # P4[0] -> P3 low, P3 low[0] -> P2         (identity 0..1 GiB)
    # P4[511] -> P3 high, P3 high[510] -> P2   (0xffffffff80000000.. -> 0..1 GiB)
    # (present | writable)
    movl $paradox_boot_p3_low_phys, %eax
    orl $0x3, %eax
    movl %eax, paradox_boot_p4_phys
    movl $paradox_boot_p3_high_phys, %eax
    orl $0x3, %eax
    movl %eax, paradox_boot_p4_phys + 511 * 8
    movl $paradox_boot_p2_phys, %eax
    orl $0x3, %eax
    movl %eax, paradox_boot_p3_low_phys
    movl %eax, paradox_boot_p3_high_phys + 510 * 8

    # P2[i] = i * 2 MiB | present | writable | huge
    xorl %ecx, %ecx
1:
    movl %ecx, %eax
    shll $21, %eax
    orl $0x83, %eax
    movl %eax, paradox_boot_p2_phys(,%ecx,8)
    movl $0, paradox_boot_p2_phys+4(,%ecx,8)
    incl %ecx
    cmpl $512, %ecx
    jne 1b

    movl $paradox_boot_p4_phys, %eax
    movl %eax, %cr3

    movl %cr4, %eax
    orl $(1 << 5), %eax            # CR4.PAE
    movl %eax, %cr4

    movl $0xC0000080, %ecx         # IA32_EFER
    rdmsr
    orl $(1 << 8), %eax            # EFER.LME
    wrmsr

    movl %cr0, %eax
    orl $((1 << 31) | 1), %eax     # CR0.PG | CR0.PE
    movl %eax, %cr0

    lgdt gdt64_ptr
    ljmp $0x08, $long_mode_entry

# Error path: print "PDX BOOT ERR: <c>" to VGA and halt forever.
.Lerr_no_mb2:
    movb $'M', %al
    jmp .Lerr
.Lerr_no_lm:
    movb $'L', %al
.Lerr:
    movl $0x4F444F50, 0xB8000      # "PD"  white on red
    movl $0x4F204F58, 0xB8004      # "X "
    movl $0x4F524F45, 0xB8008      # "ER"
    movl $0x4F3A4F52, 0xB800C      # "R:"
    movl $0x4F204F20, 0xB8010      # "  "
    movb %al, 0xB8012
    movb $0x4F, 0xB8013
2:
    hlt
    jmp 2b

# ---------------------------------------------------------------------------
# 64-bit entry
# ---------------------------------------------------------------------------
.code64
long_mode_entry:
    xorw %ax, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %fs
    movw %ax, %gs
    movw %ax, %ss
    # Leave the identity half: higher-half stack, then the higher-half kernel.
    movabsq $boot_stack_top, %rsp
    xorq %rbp, %rbp
    movabsq $_start, %rax
    call *%rax
3:
    cli
    hlt
    jmp 3b

# ---------------------------------------------------------------------------
# Minimal 64-bit GDT: null + kernel code segment.
# ---------------------------------------------------------------------------
.section .rodata.boot, "a"
.balign 8
gdt64:
    .quad 0
    .quad (1 << 43) | (1 << 44) | (1 << 47) | (1 << 53)
gdt64_ptr:
    .short gdt64_ptr - gdt64 - 1
    .long gdt64

.section .data.boot, "aw"
.balign 4
.global paradox_mb2_magic
paradox_mb2_magic:
    .long 0
.global paradox_mb2_info
paradox_mb2_info:
    .long 0

.section .bss.boot, "aw", @nobits
.balign 4096
# Bootstrap page tables and stack bounds are exported so the PDX-004 memory
# manager can reserve them explicitly (they are also inside the kernel image).
.global paradox_boot_page_tables_start
.global paradox_boot_page_tables_end
.global paradox_boot_stack_bottom
.global paradox_boot_stack_top
paradox_boot_page_tables_start:
boot_p4:
    .skip 4096
boot_p3_low:
    .skip 4096
boot_p3_high:
    .skip 4096
boot_p2:
    .skip 4096
paradox_boot_page_tables_end:
paradox_boot_stack_bottom:
boot_stack_bottom:
    .skip 65536
paradox_boot_stack_top:
boot_stack_top:
