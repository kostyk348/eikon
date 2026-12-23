/* A static ELF linked at its own slice of the 16 MiB guest window. Two guests
   can run at once because their code and stack pages are disjoint. */
ENTRY(_start)
SECTIONS
{
    . = 0x84400000;
    .text : { *(.text.entry) *(.text*) }
    .rodata : { *(.rodata*) }
    .data : { *(.data*) }
    .bss : { *(.bss*) *(COMMON) }
}
