/* Paradox userspace programs: static, non-PIE, linked into the private
 * per-process range at IMAGE_BASE (paradox_abi::layout). One PT_LOAD per
 * permission, each starting on its own page: text R+X, rodata R, data R+W. */
ENTRY(_start)
PHDRS
{
    text PT_LOAD FLAGS(5);
    rodata PT_LOAD FLAGS(4);
    data PT_LOAD FLAGS(6);
}
SECTIONS
{
    . = 0x8000000000;
    .text : { *(.text.entry) *(.text .text.*) } :text
    . = ALIGN(4K);
    .rodata : { *(.rodata .rodata.*) *(.got .got.*) *(.data.rel.ro .data.rel.ro.*) } :rodata
    . = ALIGN(4K);
    .data : { *(.data .data.*) } :data
    .bss : ALIGN(16) { *(.bss .bss.*) *(COMMON) } :data
    /DISCARD/ : { *(.eh_frame*) *(.comment) *(.note*) *(.dynamic) *(.interp) }
}
