/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Low-level debug output on a DSP Group DVF99 UART
 */

#define DSPG_UART_TX_DATA	0x2c
#define DSPG_UART_STAT		0x34
#define DSPG_UART_STAT_TX_EMPTY	(1 << 0)
#define DSPG_UART_STAT_TX_FULL	(1 << 1)

		.macro	addruart, rp, rv, tmp
		ldr	\rp, =CONFIG_DEBUG_UART_PHYS
		ldr	\rv, =CONFIG_DEBUG_UART_VIRT
		.endm

		.macro	senduart, rd, rx
		strh	\rd, [\rx, #DSPG_UART_TX_DATA]
		.endm

		.macro	waituartcts, rd, rx
		.endm

		.macro	waituarttxrdy, rd, rx
1001:		ldrh	\rd, [\rx, #DSPG_UART_STAT]
		tst	\rd, #DSPG_UART_STAT_TX_FULL
		bne	1001b
		.endm

		.macro	busyuart, rd, rx
1002:		ldrh	\rd, [\rx, #DSPG_UART_STAT]
		tst	\rd, #DSPG_UART_STAT_TX_EMPTY
		beq	1002b
		.endm
