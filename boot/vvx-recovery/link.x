/*
 * The loader copies the program here from a uImage of the kernel kind
 * (odp_vvx_boot::ram::KERNEL_LOAD) and jumps to the first word.  The stack
 * grows down from the end of the kernel RAM.
 */
OUTPUT_ARCH(arm)
ENTRY(_start)

MEMORY
{
    RAM : ORIGIN = 0x04000040, LENGTH = 0xf00000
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
    } > RAM :image
    .rodata : ALIGN(8) {
        *(.rodata .rodata.*)
    } > RAM
    .data : ALIGN(8) {
        *(.data .data.*)
        . = ALIGN(4);
    } > RAM

    .bss (NOLOAD) : ALIGN(8) {
        _bss_start = .;
        *(.bss .bss.* COMMON)
        . = ALIGN(4);
        _bss_end = .;
    } > RAM :bss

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
