/*
 * General exception entry.  The vector stub at 0x80000000, 0x80000180, and
 * 0x80000200 jumps here with EXL set.  Saves a TrapFrame on the current
 * stack, calls __adm5120_trap, and resumes the frame that it returns: the
 * same one, or the other thread's (see worker.rs).
 */
	.set	push
	.set	noreorder
	.set	noat
	.pushsection .text.adm5120_vector, "ax", @progbits
	.globl	__adm5120_vector
	.globl	__adm5120_vector_end
__adm5120_vector:
	lui	$k0, %hi(__adm5120_trap_entry)
	addiu	$k0, $k0, %lo(__adm5120_trap_entry)
	jr	$k0
	 nop
__adm5120_vector_end:
	.popsection

	.pushsection .text.adm5120_trap, "ax", @progbits
	.type	__adm5120_trap_entry, @function
__adm5120_trap_entry:
	addiu	$sp, $sp, -160
	sw	$at, 16($sp)
	sw	$v0, 20($sp)
	sw	$v1, 24($sp)
	sw	$a0, 28($sp)
	sw	$a1, 32($sp)
	sw	$a2, 36($sp)
	sw	$a3, 40($sp)
	sw	$t0, 44($sp)
	sw	$t1, 48($sp)
	sw	$t2, 52($sp)
	sw	$t3, 56($sp)
	sw	$t4, 60($sp)
	sw	$t5, 64($sp)
	sw	$t6, 68($sp)
	sw	$t7, 72($sp)
	sw	$t8, 76($sp)
	sw	$t9, 80($sp)
	sw	$ra, 84($sp)
	sw	$s0, 116($sp)
	sw	$s1, 120($sp)
	sw	$s2, 124($sp)
	sw	$s3, 128($sp)
	sw	$s4, 132($sp)
	sw	$s5, 136($sp)
	sw	$s6, 140($sp)
	sw	$s7, 144($sp)
	sw	$gp, 148($sp)
	sw	$fp, 152($sp)
	mfhi	$k0
	sw	$k0, 88($sp)
	mflo	$k0
	sw	$k0, 92($sp)
	mfc0	$k0, $14
	sw	$k0, 96($sp)
	mfc0	$k0, $12
	sw	$k0, 100($sp)
	mfc0	$k0, $13
	sw	$k0, 104($sp)
	mfc0	$k0, $8
	sw	$k0, 108($sp)
	addiu	$k0, $sp, 160
	sw	$k0, 112($sp)
	la	$t9, __adm5120_trap
	jalr	$t9
	 addiu	$a0, $sp, 16
	addiu	$sp, $v0, -16
	lw	$s0, 116($sp)
	lw	$s1, 120($sp)
	lw	$s2, 124($sp)
	lw	$s3, 128($sp)
	lw	$s4, 132($sp)
	lw	$s5, 136($sp)
	lw	$s6, 140($sp)
	lw	$s7, 144($sp)
	lw	$fp, 152($sp)
	lw	$k0, 88($sp)
	mthi	$k0
	lw	$k0, 92($sp)
	mtlo	$k0
	lw	$k0, 96($sp)
	mtc0	$k0, $14
	lw	$v0, 20($sp)
	lw	$v1, 24($sp)
	lw	$a0, 28($sp)
	lw	$a1, 32($sp)
	lw	$a2, 36($sp)
	lw	$a3, 40($sp)
	lw	$t0, 44($sp)
	lw	$t1, 48($sp)
	lw	$t2, 52($sp)
	lw	$t3, 56($sp)
	lw	$t4, 60($sp)
	lw	$t5, 64($sp)
	lw	$t6, 68($sp)
	lw	$t7, 72($sp)
	lw	$t8, 76($sp)
	lw	$t9, 80($sp)
	lw	$ra, 84($sp)
	lw	$at, 16($sp)
	addiu	$sp, $sp, 160
	eret
	.size	__adm5120_trap_entry, . - __adm5120_trap_entry
	.popsection
	.set	pop
