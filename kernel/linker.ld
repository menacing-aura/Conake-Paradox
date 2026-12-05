ENTRY(_paradox_boot32)

/* PDX-008HH: the kernel is linked in the top 2 GiB of the address space
 * (x86_64 kernel code model) and loaded by Multiboot2 at physical 1 MiB.
 * Virtual = physical + KERNEL_VMA for everything after .boot.
 *
 * .boot (Multiboot2 header, 32-bit trampoline, its GDT) is the only part
 * linked at its physical address, because it runs before paging is on. */
KERNEL_VMA = 0xffffffff80000000;

SECTIONS
{
    . = 1M;
    __paradox_kernel_start = .;     /* physical */

    /* Multiboot2 header first so it lands within the first 32 KiB of the file. */
    .boot : ALIGN(8)
    {
        KEEP(*(.multiboot2))
        *(.text.boot32)
        *(.rodata.boot)
    }

    . = ALIGN(4K);
    . += KERNEL_VMA;

    .text : AT(ADDR(.text) - KERNEL_VMA) ALIGN(4K)
    {
        __paradox_text_start = .;
        *(.text .text.*)
        __paradox_text_end = .;
    }

    .rodata : AT(ADDR(.rodata) - KERNEL_VMA) ALIGN(4K)
    {
        __paradox_rodata_start = .;
        *(.rodata .rodata.*)
    }

    .data : AT(ADDR(.data) - KERNEL_VMA) ALIGN(4K)
    {
        __paradox_writable_start = .;
        *(.data .data.*)
    }

    .bss : AT(ADDR(.bss) - KERNEL_VMA) ALIGN(4K)
    {
        *(COMMON)
        *(.bss .bss.*)
    }

    . = ALIGN(4K);
    __paradox_kernel_end = .;       /* virtual */

    /* Physical addresses for the 32-bit trampoline (paging is off there). */
    paradox_boot_p4_phys      = paradox_boot_page_tables_start - KERNEL_VMA;
    paradox_boot_p3_low_phys  = paradox_boot_page_tables_start - KERNEL_VMA + 0x1000;
    paradox_boot_p3_high_phys = paradox_boot_page_tables_start - KERNEL_VMA + 0x2000;
    paradox_boot_p2_phys      = paradox_boot_page_tables_start - KERNEL_VMA + 0x3000;
    paradox_boot_stack_top_phys = paradox_boot_stack_top - KERNEL_VMA;
    paradox_mb2_magic_phys    = paradox_mb2_magic - KERNEL_VMA;
    paradox_mb2_info_phys     = paradox_mb2_info - KERNEL_VMA;

    /DISCARD/ :
    {
        *(.eh_frame)
        *(.comment)
    }
}
