/*
 * boot0 runs from the flash reset vector (KSEG1) until the memory
 * controller is up, then from a copy in RAM.  .text.reset stays in flash;
 * everything else is linked in RAM and stored in flash after it.
 */
OUTPUT_ARCH(mips)
ENTRY(_start)

MEMORY
{
    FLASH : ORIGIN = 0xBFC00000, LENGTH = 64K
    RAM   : ORIGIN = 0x80F00000, LENGTH = 0xE0000
}

PHDRS
{
    reset PT_LOAD;
    ram PT_LOAD;
}

SECTIONS
{
    .reset : { KEEP(*(.text.reset)) } > FLASH :reset

    .text : ALIGN(16) {
        _ram_start = .;
        *(.text .text.*)
    } > RAM AT > FLASH :ram
    /* Ends aligned, as .data does, so that the image ends at _boot0_size
     * even when .data is empty. */
    .rodata : ALIGN(4) {
        *(.rodata .rodata.*)
        . = ALIGN(4);
    } > RAM AT > FLASH :ram
    .data : ALIGN(4) {
        *(.data .data.* .sdata .sdata.*)
        . = ALIGN(4);
        _ram_end = .;
    } > RAM AT > FLASH :ram
    _ram_lma = LOADADDR(.text);
    ASSERT(LOADADDR(.data) - _ram_lma == ADDR(.data) - _ram_start, "RAM sections must keep their layout in flash")
    ASSERT(_boot0_size <= LENGTH(FLASH), "boot0 does not fit the boot sector")
    _boot0_size = LOADADDR(.data) + SIZEOF(.data) - ORIGIN(FLASH);

    .bss (NOLOAD) : ALIGN(4) {
        _bss_start = .;
        *(.bss .bss.* .sbss .sbss.* COMMON)
        . = ALIGN(4);
        _bss_end = .;
    } > RAM

    _stack_top = ORIGIN(RAM) + LENGTH(RAM);

    /DISCARD/ : { *(.MIPS.abiflags) *(.reginfo) *(.got) *(.pdr) *(.comment) }
}
