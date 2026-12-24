//! The entry, as a kernel's: the MMU and the data cache are off, and r2 has
//! the address of the ATAG list.

use core::arch::global_asm;

use crate::memory::STACK_TOP;

global_asm!(
    r#"
    .section .text.start, "ax"
    .global _start
    .arm
_start:
    mrs     r0, cpsr
    bic     r0, r0, #0x1f
    orr     r0, r0, #0xd3
    msr     cpsr_c, r0
    ldr     sp, ={stack}
    ldr     r0, =_bss_start
    ldr     r1, =_bss_end
    mov     r3, #0
1:
    cmp     r0, r1
    strlo   r3, [r0], #4
    blo     1b
    mov     r0, r2
    bl      vvx_recovery
2:
    b       2b
    .ltorg
    "#,
    stack = const STACK_TOP,
);
