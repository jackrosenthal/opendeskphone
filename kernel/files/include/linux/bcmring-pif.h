/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The Broadcom BCMRING parallel interface (PIF), for the drivers of the
 * devices on the bus: one direct write at a time, in two steps, so that a
 * driver can change its own control lines while the write runs.
 */
#ifndef _LINUX_BCMRING_PIF_H
#define _LINUX_BCMRING_PIF_H

#include <linux/err.h>
#include <linux/types.h>

struct device;
struct bcmring_pif;

#if IS_ENABLED(CONFIG_BCMRING_PIF)
/* The bus of a child device, or an ERR_PTR() when the parent is no PIF */
struct bcmring_pif *bcmring_pif_get(struct device *child);
/*
 * Starts a write of @data to the 6-bit address @addr and returns at once,
 * holding the bus.  bcmring_pif_wait() must follow, unless this fails.
 */
int bcmring_pif_write_start(struct bcmring_pif *pif, u8 addr, u32 data);
/* Waits for the write to end, and releases the bus */
int bcmring_pif_wait(struct bcmring_pif *pif);
#else
static inline struct bcmring_pif *bcmring_pif_get(struct device *child)
{
	return ERR_PTR(-ENODEV);
}

static inline int bcmring_pif_write_start(struct bcmring_pif *pif, u8 addr,
					  u32 data)
{
	return -ENODEV;
}

static inline int bcmring_pif_wait(struct bcmring_pif *pif)
{
	return -ENODEV;
}
#endif

#endif
