ENTRY(_start)
PHDRS
{
    text PT_LOAD FLAGS(5);
    data PT_LOAD FLAGS(6);
}
SECTIONS
{
    . = 0x84000000;
    .text : ALIGN(4) {
        KEEP(*(.text.entry))
        *(.text .text.*)
        *(.plt .plt.*)
    } :text
    .rodata : ALIGN(8) {
        *(.rodata .rodata.*)
        *(.srodata .srodata.*)
        *(.sdata2 .sdata2.*)
        *(.eh_frame_hdr .eh_frame)
    } :text
    . = ALIGN(4096);
    .data : ALIGN(8) {
        *(.data .data.*)
        *(.got .got.*)
        *(.init_array .init_array.*)
        *(.fini_array .fini_array.*)
        *(.preinit_array .preinit_array.*)
        *(.dynamic)
    } :data
    .sdata : ALIGN(8) {
        *(.sdata .sdata.*)
        PROVIDE(__global_pointer$ = . + 0x800);
    } :data
    PROVIDE(_DYNAMIC = ADDR(.text));
    .bss : ALIGN(8) {
        *(.bss .bss.*)
        *(.sbss .sbss.*)
        *(COMMON)
    } :data
    /DISCARD/ : { *(.comment) *(.note .note.*) *(.riscv.attributes) }
}
