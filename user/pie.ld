/* Static position-independent executables, for conversion to KX
   (tools/kx: elf2kx). Linked at 0x400000, but the kernel loads each task at
   a random base: elf2kx records every pointer that must move with it.

   Each segment starts on its own page, since a KX segment has exactly one
   permission. Data that holds pointers (.got, .data.rel.ro) goes with the
   read-only data: the loader relocates it before mapping it read-only. The
   dynamic-linking tables are there only for elf2kx to read. */
ENTRY(_start)

PHDRS
{
    text    PT_LOAD FLAGS(5);   /* R X */
    rodata  PT_LOAD FLAGS(4);   /* R   */
    data    PT_LOAD FLAGS(6);   /* R W */
    dynamic PT_DYNAMIC FLAGS(4);
}

SECTIONS
{
    . = 0x400000;
    __image_base = .;   /* where the image starts, as the program sees it */

    .text   : ALIGN(4K) { *(.text._start) *(.text .text.*) } :text

    . = ALIGN(4K);
    .rodata       : { *(.rodata .rodata.*) } :rodata
    .data.rel.ro  : { *(.data.rel.ro .data.rel.ro.*) } :rodata
    .got          : { *(.got) *(.got.plt) } :rodata
    .dynamic      : { *(.dynamic) } :rodata :dynamic
    .rela.dyn     : { *(.rela.dyn) } :rodata
    .dynsym       : { *(.dynsym) } :rodata
    .dynstr       : { *(.dynstr) } :rodata
    .hash         : { *(.hash) } :rodata
    .gnu.hash     : { *(.gnu.hash) } :rodata

    . = ALIGN(4K);
    .data   : { *(.data .data.*) } :data
    .bss    : { *(.bss .bss.*) *(COMMON) } :data

    /DISCARD/ : { *(.eh_frame*) *(.comment) *(.note*) *(.interp) }
}
