/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef __SOC_DSPG_CCU_H
#define __SOC_DSPG_CCU_H

#include <linux/err.h>

struct device;
struct dspg_ccu;

#if IS_ENABLED(CONFIG_SOC_DSPG_CCU)
/*
 * Look up the CCU named by the "dspg,ccu" phandle of @dev.  Returns NULL
 * when the property is absent and ERR_PTR(-EPROBE_DEFER) before the CCU
 * has probed.
 */
struct dspg_ccu *devm_dspg_ccu_get(struct device *dev);

/* Wait until bus master writes routed through @ccu have reached memory. */
void dspg_ccu_barrier(struct dspg_ccu *ccu);
#else
static inline struct dspg_ccu *devm_dspg_ccu_get(struct device *dev)
{
	return NULL;
}

static inline void dspg_ccu_barrier(struct dspg_ccu *ccu)
{
}
#endif

#endif
