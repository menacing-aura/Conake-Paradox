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
        __paradox_text_start = .;
        *(.text .text.*)
        __paradox_text_end = .;
    }

    .rodata : ALIGN(4K)
    {
        __paradox_rodata_start = .;
        *(.rodata .rodata.*)
    }

    .data : ALIGN(4K)
    {
        __paradox_writable_start = .;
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
