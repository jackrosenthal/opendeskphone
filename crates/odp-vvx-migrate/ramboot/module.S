// SPDX-License-Identifier: GPL-2.0-or-later
// The module's layout, as stock 2.6.27.18 modules have it, the loader's
// slot, and the code that leaves Linux.

	.section .modinfo, "a", %progbits
	.asciz	"license=GPL"
	.asciz	"depends="
	.asciz	"vermagic=2.6.27.18 preempt mod_unload ARMv6 "

// struct module: the name at 0x0c, init at 0xb4, exit at 0x104.
	.section .gnu.linkonce.this_module, "aw", %progbits
	.balign	32
	.globl	__this_module
	.type	__this_module, %object
__this_module:
	.space	0x0c
	.asciz	"odp_vvx_ramboot"
	.space	0xb4 - (. - __this_module)
	.word	init_module
	.space	0x104 - (. - __this_module)
	.word	cleanup_module
	.space	0x140 - (. - __this_module)
	.size	__this_module, . - __this_module

// `ODPI`, the image's length, and the image, which odp-vvx-migrate patches
// at the section's file offset.
	.section .odp_image, "a", %progbits
	.balign	4
	.globl	odp_image
	.type	odp_image, %object
odp_image:
	.ascii	"ODPI"
	.word	0
	.space	0x1f000
	.size	odp_image, . - odp_image

	.text
	.arm

// ramboot_enter(section): r0 is the virtual address of the translation
// table's entry for 0x00100000.  Maps 0x00100000–0x001fffff flat, and
// enters the stub at 0x001f0000.
	.globl	ramboot_enter
	.type	ramboot_enter, %function
ramboot_enter:
	mov	r1, #0
	mcr	p15, 0, r1, c7, c14, 0		// clean and invalidate the D-cache
	mcr	p15, 0, r1, c7, c10, 4		// drain the write buffer
	// Section, normal memory without caching (TEX 001, C 0, B 0), full
	// access, domain 0, executable.
	ldr	r2, =0x00100000 | 1 << 12 | 3 << 10 | 2
	str	r2, [r0]
	mcr	p15, 0, r1, c7, c10, 4
	mvn	r2, #0
	mcr	p15, 0, r2, c3, c0, 0		// every domain manager
	mcr	p15, 0, r1, c8, c7, 0		// invalidate the TLBs
	mcr	p15, 0, r1, c7, c5, 0		// invalidate the I-cache
	mcr	p15, 0, r1, c7, c5, 6		// flush the branch predictor
	mcr	p15, 0, r1, c7, c5, 4		// flush the prefetch buffer
	ldr	pc, =0x001f0000
	.ltorg
	.size	ramboot_enter, . - ramboot_enter

// Copied to 0x001f0000 and run there, so position independent.  Leaves
// the MMU, the D-cache, alignment checks, and high vectors off, keeps the
// I-cache and branch prediction on, as BootL1 leaves them, and enters the
// loader at 0x4010 with r0 = 0, in SVC mode with IRQ and FIQ masked.  r4
// and r5 hold odp_vvx_boot::ram::RAM_BOOT_MARK, which tells the loader
// that the module started the loader, and so to skip stock mode.
	.balign	4
	.globl	ramboot_stub, ramboot_stub_end
ramboot_stub:
	mrc	p15, 0, r1, c1, c0, 0
	bic	r1, r1, #1 << 13
	bic	r1, r1, #1 << 2 | 1 << 1 | 1 << 0
	orr	r1, r1, #1 << 12 | 1 << 11
	mcr	p15, 0, r1, c1, c0, 0
	mov	r0, #0
	mcr	p15, 0, r0, c7, c5, 4
	mcr	p15, 0, r0, c8, c7, 0
	mcr	p15, 0, r0, c7, c5, 0
	mcr	p15, 0, r0, c7, c5, 6
	mcr	p15, 0, r0, c7, c10, 4
	mcr	p15, 0, r0, c7, c5, 4
	ldr	r4, .Lmark
	ldr	r5, .Lmark + 4
	mov	r1, #0x4000
	orr	r1, r1, #0x10
	mov	pc, r1
.Lmark:
	.ascii	"ODPR"
	.ascii	"BOOT"
ramboot_stub_end:
