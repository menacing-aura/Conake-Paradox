ENTRY(_paradox_boot32)

SECTIONS
{
    . = 1M;
    __paradox_kernel_start = .;

    /* Multiboot2 header first so it lands within the first 32 KiB of the file. */
    .boot : ALIGN(8)
    {
        KEEP(*(.multiboot2))
        *(.text.boot32)
    }

    .text : ALIGN(4K)
    {
        *(.text .text.*)
    }

    .rodata : ALIGN(4K)
    {
        *(.rodata .rodata.*)
    }

    .data : ALIGN(4K)
    {
        *(.data .data.*)
    }

    .bss : ALIGN(4K)
    {
        *(COMMON)
        *(.bss .bss.*)
    }

    . = ALIGN(4K);
    __paradox_kernel_end = .;

    /DISCARD/ :
    {
        *(.eh_frame)
        *(.comment)
    }
}
