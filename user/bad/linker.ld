/* A plain static ELF at a fixed address inside the guest window. */
ENTRY(_start)
SECTIONS
{
    . = 0x84000000;
    .text : { *(.text.entry) *(.text*) }
    .rodata : { *(.rodata*) }
    .data : { *(.data*) }
    .bss : { *(.bss*) *(COMMON) }
}
