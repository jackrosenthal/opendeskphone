/*
 * The miniloader copies the image to 0x00600000 and starts the first byte.
 * `_start` also runs at another address, and moves the image here.
 */
OUTPUT_ARCH(arm)
ENTRY(_start)

SECTIONS
{
    . = 0x00600000;
    .text : {
        KEEP(*(.text.start))
        *(.text .text.*)
    }
    .rodata : ALIGN(4) { *(.rodata .rodata.*) }
    .data : ALIGN(4) {
        *(.data .data.*)
        . = ALIGN(4);
    }
    _image_end = .;

    .bss (NOLOAD) : ALIGN(4) {
        _bss_start = .;
        *(.bss .bss.* COMMON)
        . = ALIGN(4);
        _bss_end = .;
    }
    ASSERT(_bss_end <= 0x006f0000, "no room for the stack")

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
