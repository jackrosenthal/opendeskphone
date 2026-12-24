/*
 * U-Boot copies the uImage's payload, i.e., the stub, the zImage, and the
 * device tree, to 0x02008000 and starts the first byte.  `objcopy -O binary`
 * makes the stub's part.
 */
OUTPUT_ARCH(arm)
ENTRY(_start)

SECTIONS
{
    . = 0x02008000;
    .text : {
        KEEP(*(.text.start))
        *(.text .text.*)
    }
    .rodata : ALIGN(4) {
        *(.rodata .rodata.*)
        /* The device tree, after the zImage, needs a multiple of 8. */
        . = ALIGN(64);
    }
    /* The zImage. */
    _end = .;

    .data : { *(.data .data.* .bss .bss.* COMMON) }
    ASSERT(SIZEOF(.data) == 0, "a static would overlap the zImage")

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
