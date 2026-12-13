//! The entry from the stock preloader, which jumps to byte 0 with no
//! arguments.  Up to the stack, the code is U-Boot's ARM926EJ-S entry
//! instruction for instruction, so the loader leaves the preloader's
//! handoff as U-Boot did; then `.bss` is zeroed.

use core::arch::global_asm;

/// The top of the stack, below the loader in bank 0.
const STACK_TOP: u32 = 0xC810_0000;

global_asm!(
    r#"
    .section .text.start, "ax"
    .global _start
    .arm
_start:
    b       .Lreset

.Lreset:
    mrs     r0, cpsr
    bic     r0, r0, #0x1f
    orr     r0, r0, #0xd3
    msr     cpsr, r0
    bl      .Lcpu_init_crit
    ldr     r0, ={stack}
    bic     r0, r0, #7
    mov     sp, r0
    ldr     r0, =_bss_start
    ldr     r1, =_bss_end
    mov     r2, #0
.Lzero:
    cmp     r0, r1
    strlo   r2, [r0], #4
    blo     .Lzero
    bl      edge_b_main
.Lhang:
    b       .Lhang

    @ Cleans the data cache and invalidates the TLBs and the instruction
    @ cache, then writes SCTLR once: M, C, B, S, R, and V cleared, A and I
    @ set.
.Lcpu_init_crit:
    mov     r0, #0
.Lclean:
    mrc     p15, 0, APSR_nzcv, c7, c10, 3
    bne     .Lclean
    mcr     p15, 0, r0, c8, c7, 0
    mcr     p15, 0, r0, c7, c5, 0
    mrc     p15, 0, r0, c1, c0, 0
    bic     r0, r0, #0x00000300
    bic     r0, r0, #0x00000087
    bic     r0, r0, #0x00002000
    orr     r0, r0, #0x00000002
    orr     r0, r0, #0x00001000
    mcr     p15, 0, r0, c1, c0, 0
    mov     pc, lr
    .ltorg
    "#,
    stack = const STACK_TOP,
);
