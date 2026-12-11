/*
 * Loaded and entered at 0x80002000, the stock kernel's load address.  One
 * PT_LOAD segment holds the image; the ELF headers are not loaded.
 */
OUTPUT_ARCH(mips)
ENTRY(_start)

PHDRS
{
    image PT_LOAD;
}

MEMORY
{
    RAM : ORIGIN = 0x80002000, LENGTH = 0x80E00000 - 0x80002000
}

/* Switch descriptor rings and packet buffers, used through KSEG1. */
__dma_start = 0x80E00000;
__dma_end = 0x80E40000;
/* 0x80F00000-0x80F0FFFF: chain-loader stub.  Main stack below 0x81000000. */
_stack_top = 0x81000000;
PROVIDE(__heap_end = 0x80E00000);

SECTIONS
{
    .text : {
        KEEP(*(.text.start))
        *(.text .text.*)
    } > RAM :image
    .rodata : ALIGN(4) {
        *(.rodata .rodata.*)
    } > RAM :image
    .data : ALIGN(16) {
        *(.data .data.*)
        _gp = ALIGN(16) + 0x7FF0;
        *(.got)
        *(.sdata .sdata.*)
    } > RAM :image
    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .;
        *(.sbss .sbss.*)
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    } > RAM :image
    __heap_start = __bss_end;

    /DISCARD/ : {
        *(.MIPS.abiflags)
        *(.MIPS.options)
        *(.reginfo)
        *(.pdr)
        *(.eh_frame)
        *(.eh_frame_hdr)
    }
}
