/*
 * BootL1 loads the boot image at 0x4000: a 0x40-byte header, then the
 * loaded bytes here (.text, .rodata, and .data), then a 4-byte checksum.
 * The loader runs in place, with .bss after the image, all below
 * 0x44000 (odp_vvx_boot::ram::LOADER_END).
 */
OUTPUT_ARCH(arm)
ENTRY(_start)

MEMORY
{
    LOADER : ORIGIN = 0x4040, LENGTH = 0x44000 - 0x4040
}

/* Without the ELF headers, which would load below the link address. */
PHDRS
{
    image PT_LOAD;
    bss PT_LOAD;
}

SECTIONS
{
    .text : {
        KEEP(*(.text.start))
        *(.text .text.*)
    } > LOADER :image
    .rodata : ALIGN(4) {
        *(.rodata .rodata.*)
    } > LOADER
    .data : ALIGN(4) {
        *(.data .data.*)
        . = ALIGN(4);
    } > LOADER
    _image_end = .;
    /* odp_vvx_boot::bootblock::BOOT_IMAGE_MAX, less the header and the sum. */
    ASSERT(_image_end - ORIGIN(LOADER) <= 0x1f000 - 0x40 - 4, "vvx-boot0 exceeds BOOT_IMAGE_MAX")

    .bss (NOLOAD) : ALIGN(4) {
        _bss_start = .;
        *(.bss .bss.* COMMON)
        . = ALIGN(4);
        _bss_end = .;
    } > LOADER :bss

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
