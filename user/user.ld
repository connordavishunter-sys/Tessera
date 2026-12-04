/* Every user program is linked at the same address; each runs in its own
   address space. */
ENTRY(_start)

SECTIONS
{
    . = 0x400000;

    .text   : ALIGN(4K) { *(.text._start) *(.text .text.*) }
    .rodata : ALIGN(4K) { *(.rodata .rodata.*) }
    .data   : ALIGN(4K) { *(.data .data.*) }
    .bss    : ALIGN(4K) { *(.bss .bss.*) *(COMMON) }

    /DISCARD/ : { *(.eh_frame*) *(.comment) *(.note*) }
}
