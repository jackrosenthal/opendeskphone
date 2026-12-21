//! The entry at 0x4040, where `BootL1`'s jump to 0x4010 arrives through
//! the header's zeros, which run as `andeq`.  The first word branches over
//! the [`odp_vvx_boot::bootblock::LoaderId`].
//!
//! A loader started elsewhere than its link address copies its loaded
//! bytes to the link address and continues there.  The start code masks
//! interrupts in SVC mode and leaves SCTLR as `BootL1` does, with the MMU,
//! the data cache, and alignment checks off and the instruction cache and
//! branch prediction on, before it copies anything.
//!
//! r4 and r5 at entry reach `vvx_main` as its arguments, unchanged.

use core::arch::global_asm;

use odp_vvx_boot::ram::STACK_TOP;

use crate::VERSION;

const fn parse(s: &[u8], mut at: usize) -> (u32, usize) {
    let mut n = 0;
    while at < s.len() && s[at] != b'.' {
        assert!(s[at].is_ascii_digit());
        n = n * 10 + (s[at] - b'0') as u32;
        at += 1;
    }
    (n, at + 1)
}

const fn version() -> [u32; 3] {
    let s = VERSION.as_bytes();
    let (major, at) = parse(s, 0);
    let (minor, at) = parse(s, at);
    let (patch, at) = parse(s, at);
    assert!(at > s.len());
    [major, minor, patch]
}

const ID: [u32; 3] = version();

global_asm!(
    r#"
    .section .text.start, "ax"
    .global _start
    .arm
_start:
    b       .Lreset
    .ascii  "ODPV"
    .word   {major}, {minor}, {patch}

.Lreset:
    mrs     r0, cpsr
    bic     r0, r0, #0x1f
    orr     r0, r0, #0xd3
    msr     cpsr_c, r0
    mov     r0, #0
    mcr     p15, 0, r0, c7, c14, 0
    mcr     p15, 0, r0, c7, c10, 4
    mrc     p15, 0, r0, c1, c0, 0
    bic     r0, r0, #0x7
    orr     r0, r0, #0x1800
    mcr     p15, 0, r0, c1, c0, 0

    adr     r0, _start
    ldr     r1, =_start
    cmp     r0, r1
    beq     .Lplaced
    ldr     r3, =_image_end
    sub     r3, r3, r1
    bhi     .Lforward
    @ The copy lies above the source: copy from the end down.
.Lbackward:
    subs    r3, r3, #4
    bmi     .Lcopied
    ldr     r2, [r0, r3]
    str     r2, [r1, r3]
    b       .Lbackward
.Lforward:
    ldr     r2, [r0], #4
    str     r2, [r1], #4
    subs    r3, r3, #4
    bne     .Lforward
.Lcopied:
    @ The ARM1176 erratum 411920 workaround, as cp15::invalidate_icache.
    mov     r0, #0
    mcr     p15, 0, r0, c7, c10, 4
    mcr     p15, 0, r0, c7, c5, 0
    mcr     p15, 0, r0, c7, c5, 0
    mcr     p15, 0, r0, c7, c5, 0
    mcr     p15, 0, r0, c7, c5, 0
    mcr     p15, 0, r0, c7, c5, 6
    .rept   11
    nop
    .endr
    ldr     pc, =.Lplaced

.Lplaced:
    ldr     sp, ={stack}
    ldr     r0, =_bss_start
    ldr     r1, =_bss_end
    mov     r2, #0
.Lzero:
    cmp     r0, r1
    strlo   r2, [r0], #4
    blo     .Lzero
    mov     r0, r4
    mov     r1, r5
    bl      vvx_main
.Lhang:
    b       .Lhang
    .ltorg
    "#,
    major = const ID[0],
    minor = const ID[1],
    patch = const ID[2],
    stack = const STACK_TOP,
);
