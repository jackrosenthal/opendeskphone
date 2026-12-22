/*
 * Code, constants, and the initial data run from ITCM at address 0, the
 * reset vector; the loader fills the boot block at 0x20.  Data and the
 * stacks are in DTCM, which start.rs maps at 0x00100000 and fills from the
 * copy in ITCM.
 */
OUTPUT_ARCH(arm)
ENTRY(_start)

MEMORY
{
    ITCM : ORIGIN = 0x00000000, LENGTH = 0x44000
    DTCM : ORIGIN = 0x00100000, LENGTH = 0x20000
}

SECTIONS
{
    .text : {
        KEEP(*(.vectors))
        . = 0x20;
        /* The boot block, which the loader fills. */
        QUAD(0) QUAD(0) QUAD(0) QUAD(0)
        *(.text .text.*)
    } > ITCM
    .rodata : ALIGN(4) {
        *(.rodata .rodata.*)
        . = ALIGN(4);
    } > ITCM
    .data : ALIGN(4) {
        _data_start = .;
        *(.data .data.*)
        . = ALIGN(4);
        _data_end = .;
    } > DTCM AT > ITCM
    _data_load = LOADADDR(.data);
    _image_end = LOADADDR(.data) + SIZEOF(.data);

    .bss (NOLOAD) : ALIGN(4) {
        _bss_start = .;
        *(.bss .bss.* COMMON)
        . = ALIGN(4);
        _bss_end = .;
    } > DTCM

    /* The main loop, which runs the echo cancellers. */
    _svc_stack_top = ORIGIN(DTCM) + LENGTH(DTCM);
    _fiq_stack_top = _svc_stack_top - 0x2000;
    _exception_stack_top = _fiq_stack_top - 0x800;
    ASSERT(_bss_end <= _exception_stack_top - 0x200, "DTCM is full")

    /DISCARD/ : { *(.ARM.exidx*) *(.ARM.extab*) }
}
