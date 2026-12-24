/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef __LEDS_YEALINK_T54W_H
#define __LEDS_YEALINK_T54W_H

#include <linux/types.h>

struct device_node;

/*
 * Gets the version of the microcontroller at @np.  The lowest byte is the
 * board's revision.  Returns -EPROBE_DEFER until the microcontroller is ready.
 */
int t54w_mcu_get_version(struct device_node *np, u64 *version);

#endif
