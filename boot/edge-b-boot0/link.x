/*
 * The stock preloader copies the image (.text, .rodata, and .data) to
 * 0xC8400000 and jumps to its first byte.  The loader runs where the
 * preloader put it, with .bss after the image.
 */
OUTPUT_ARCH(arm)
ENTRY(_start)

MEMORY
{
    LOADER : ORIGIN = 0xC8400000, LENGTH = 256K
}

SECTIONS
{
    .text : {
        KEEP(*(.text.start))
        *(.text .text.*)
    } > LOADER
    .rodata : ALIGN(4) {
        *(.rodata .rodata.*)
    } > LOADER
    .data : ALIGN(4) {
        *(.data .data.*)
        . = ALIGN(4);
    } > LOADER
    _image_size = . - ORIGIN(LOADER);
    /* Block 0's room after the stock header and preloader. */
    ASSERT(_image_size <= 122644, "edge-b-boot0 does not fit block 0")

    .bss (NOLOAD) : ALIGN(4) {
        _bss_start = .;
        *(.bss .bss.* COMMON)
        . = ALIGN(4);
        _bss_end = .;
    } > LOADER

    /*
     * Outside the image.  build.rs links with --orphan-handling=error, so
     * the link fails on any section this script does not place.
     */
    .ARM.attributes 0 : { KEEP(*(.ARM.attributes)) }
    .debug_abbrev 0 : { *(.debug_abbrev) }
    .debug_aranges 0 : { *(.debug_aranges) }
    .debug_frame 0 : { *(.debug_frame) }
    .debug_info 0 : { *(.debug_info) }
    .debug_line 0 : { *(.debug_line) }
    .debug_ranges 0 : { *(.debug_ranges) }
    .debug_str 0 : { *(.debug_str) }
    .symtab 0 : { *(.symtab) }
    .strtab 0 : { *(.strtab) }
    .shstrtab 0 : { *(.shstrtab) }

    /DISCARD/ : { *(.ARM.exidx .ARM.exidx.*) *(.ARM.extab .ARM.extab.*) *(.comment) }
}
