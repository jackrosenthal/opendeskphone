//! Vectors and the reset path: caches and MMU off, vectors low, DTCM at
//! 0x00100000, a stack for each mode, data copied in, then `main`.  The
//! frame interrupt is the only interrupt, as an FIQ; every other exception
//! is a fault.

use core::arch::global_asm;

global_asm!(
    r#"
    .section .vectors, "ax"
    .arm
    .global _start
_start:
    b       reset
    b       undefined
    b       swi
    b       prefetch_abort
    b       data_abort
    b       .
    b       irq
    b       fiq_entry

    .section .text.start, "ax"
reset:
    mrc     p15, 0, r0, c1, c0, 0
    bic     r0, r0, #0x3000         @ I-cache off, vectors at 0
    bic     r0, r0, #0x0005         @ MMU and D-cache off
    mcr     p15, 0, r0, c1, c0, 0
    ldr     r0, =0x00100001         @ DTCM region: base, enable
    mcr     p15, 0, r0, c9, c1, 0

    msr     cpsr_c, #0xd1           @ FIQ, interrupts masked
    ldr     sp, =_fiq_stack_top
    msr     cpsr_c, #0xd2           @ IRQ
    ldr     sp, =_exception_stack_top
    msr     cpsr_c, #0xd7           @ abort
    ldr     sp, =_exception_stack_top
    msr     cpsr_c, #0xdb           @ undefined
    ldr     sp, =_exception_stack_top
    msr     cpsr_c, #0xd3           @ supervisor
    ldr     sp, =_svc_stack_top

    ldr     r0, =_data_load
    ldr     r1, =_data_start
    ldr     r2, =_data_end
1:  cmp     r1, r2
    ldrlo   r3, [r0], #4
    strlo   r3, [r1], #4
    blo     1b
    ldr     r1, =_bss_start
    ldr     r2, =_bss_end
    mov     r3, #0
2:  cmp     r1, r2
    strlo   r3, [r1], #4
    blo     2b
    bl      main
    b       .

fiq_entry:
    push    {{r0-r3, r12, lr}}
    bl      fiq
    pop     {{r0-r3, r12, lr}}
    subs    pc, lr, #4

undefined:
    mov     r0, #1
    sub     r1, lr, #4
    b       fault
swi:
    mov     r0, #2
    sub     r1, lr, #4
    b       fault
prefetch_abort:
    mov     r0, #3
    sub     r1, lr, #4
    b       fault
data_abort:
    mov     r0, #4
    sub     r1, lr, #8
    b       fault
irq:
    mov     r0, #5
    sub     r1, lr, #4
    b       fault
    .ltorg
"#
);

// The fault codes above are those of dvf99_css_shm::fault.
const _: () = {
    use dvf99_css_shm::fault::*;
    assert!(UNDEFINED == 1 && SWI == 2 && PREFETCH_ABORT == 3);
    assert!(DATA_ABORT == 4 && IRQ == 5);
};
