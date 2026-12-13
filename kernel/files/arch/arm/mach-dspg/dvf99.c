// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 SoC family
 */

#include <asm/mach/arch.h>

static const char *const dvf99_dt_compat[] __initconst = {
	"dspg,dvf99",
	NULL,
};

DT_MACHINE_START(DVF99, "DSP Group DVF99 (Device Tree)")
	.dt_compat	= dvf99_dt_compat,
MACHINE_END
