/*
 * Entry at the image's first byte.  Position-independent until the jump
 * to the linked address, so a loader may enter through KSEG1.  a0 and
 * a1 reach the board's entry function unchanged.
 */
	.set	push
	.set	noreorder
	.set	noat
	.pushsection .text.start, "ax", @progbits
	.globl	_start
	.type	_start, @function
_start:
	move	$s0, $a0
	move	$s1, $a1
	lui	$t0, 0x1040		/* Status: CU0, BEV; kernel mode, interrupts off */
	mtc0	$t0, $12
	ssnop
	ssnop
	ssnop
	mtc0	$zero, $13		/* Cause: IV and software interrupts clear */

	/* Run from the KSEG1 alias until the caches are reset. */
	bal	1f
	 nop
1:	lui	$t0, 0x2000
	or	$t0, $ra, $t0
	addiu	$t0, $t0, 2f - 1b
	jr	$t0
	 nop

2:	mfc0	$t0, $16		/* Config.K0 = 3: KSEG0 cacheable, write-back */
	li	$t1, -8
	and	$t0, $t0, $t1
	ori	$t0, $t0, 3
	mtc0	$t0, $16
	mtc0	$zero, $28		/* TagLo: invalid, unlocked */
	ssnop
	ssnop
	ssnop

	/*
	 * Store TagLo into every line of both caches, dropping lines left by
	 * a halted OS without writing them back: line = 2 << L,
	 * sets = 64 << S, ways = A + 1.
	 */
	mfc0	$t0, $16, 1		/* Config1 */
	lui	$t1, 0x8000

	srl	$t2, $t0, 19		/* I-cache */
	andi	$t2, $t2, 7
	beqz	$t2, 4f
	 li	$t3, 2
	sllv	$t3, $t3, $t2
	srl	$t4, $t0, 22
	andi	$t4, $t4, 7
	li	$t5, 64
	sllv	$t5, $t5, $t4
	srl	$t6, $t0, 16
	andi	$t6, $t6, 7
	addiu	$t6, $t6, 1
	mul	$t5, $t5, $t6
	move	$t7, $t1
3:	cache	0x08, 0($t7)		/* Index_Store_Tag_I */
	addiu	$t5, $t5, -1
	bnez	$t5, 3b
	 addu	$t7, $t7, $t3
4:
	srl	$t2, $t0, 10		/* D-cache */
	andi	$t2, $t2, 7
	beqz	$t2, 6f
	 li	$t3, 2
	sllv	$t3, $t3, $t2
	srl	$t4, $t0, 13
	andi	$t4, $t4, 7
	li	$t5, 64
	sllv	$t5, $t5, $t4
	srl	$t6, $t0, 7
	andi	$t6, $t6, 7
	addiu	$t6, $t6, 1
	mul	$t5, $t5, $t6
	move	$t7, $t1
5:	cache	0x09, 0($t7)		/* Index_Store_Tag_D */
	addiu	$t5, $t5, -1
	bnez	$t5, 5b
	 addu	$t7, $t7, $t3
6:	sync

	la	$t0, 7f
	jr	$t0
	 nop

7:	la	$sp, _stack_top
	la	$gp, _gp
	la	$t0, __bss_start
	la	$t1, __bss_end
8:	beq	$t0, $t1, 9f
	 nop
	sw	$zero, 0($t0)
	b	8b
	 addiu	$t0, $t0, 4
9:	move	$a0, $s0
	move	$a1, $s1
	la	$t9, __adm5120_start_rust
	jalr	$t9
	 nop
10:	b	10b
	 nop
	.size	_start, . - _start
	.popsection
	.set	pop
