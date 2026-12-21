// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * Driver for Sitronix ST7567 connected to the parallel interface (PIF) of
 * a Broadcom BCMRING SoC, with A0 on bit 0 of the PIF address, as on the
 * Polycom VVX 101, 150, and 201.
 */

#include <linux/bcmring-pif.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/property.h>
#include <linux/regmap.h>

#include "st7571.h"

/* The PIF address takes A0 in bit 0. */
#define ST7571_PIF_MAX_ADDR	0x3e

struct st7571_pif_transport {
	struct bcmring_pif *pif;
	/* The address for commands */
	u8 addr;
};

static int st7571_pif_regmap_write(void *context, const void *data, size_t count)
{
	struct st7571_pif_transport *t = context;
	const u8 *buf = data;
	u8 addr = t->addr | (buf[0] == ST7571_DATA_MODE);
	int ret;

	for (size_t i = 1; i < count; i++) {
		ret = bcmring_pif_write_start(t->pif, addr, buf[i]);
		if (ret)
			return ret;

		ret = bcmring_pif_wait(t->pif);
		if (ret)
			return ret;
	}

	return 0;
}

/* regmap writes through .write only on a bus that also has .read. */
static int st7571_pif_regmap_read(void *context, const void *reg_buf,
				  size_t reg_size, void *val_buf, size_t val_size)
{
	return -EOPNOTSUPP;
}

static const struct regmap_bus st7571_pif_regmap_bus = {
	.read = st7571_pif_regmap_read,
	.write = st7571_pif_regmap_write,
};

static const struct regmap_config st7571_pif_regmap_config = {
	.reg_bits = 8,
	.val_bits = 8,
};

static int st7571_pif_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct st7571_pif_transport *t;
	struct st7571_device *st7571;
	struct regmap *regmap;
	u32 addr;
	int ret;

	t = devm_kzalloc(dev, sizeof(*t), GFP_KERNEL);
	if (!t)
		return -ENOMEM;

	t->pif = bcmring_pif_get(dev);
	if (IS_ERR(t->pif))
		return dev_err_probe(dev, PTR_ERR(t->pif), "Not on a PIF\n");

	ret = device_property_read_u32(dev, "reg", &addr);
	if (ret)
		return dev_err_probe(dev, ret, "Failed to get the PIF address\n");
	if (addr > ST7571_PIF_MAX_ADDR || addr & 1)
		return dev_err_probe(dev, -EINVAL, "Bad PIF address %#x\n", addr);
	t->addr = addr;

	regmap = devm_regmap_init(dev, &st7571_pif_regmap_bus, t,
				  &st7571_pif_regmap_config);
	if (IS_ERR(regmap))
		return dev_err_probe(dev, PTR_ERR(regmap),
				     "Failed to initialize regmap\n");

	st7571 = st7571_probe(dev, regmap);
	if (IS_ERR(st7571))
		return dev_err_probe(dev, PTR_ERR(st7571),
				     "Failed to initialize the display\n");

	platform_set_drvdata(pdev, st7571);
	return 0;
}

static void st7571_pif_remove(struct platform_device *pdev)
{
	st7571_remove(platform_get_drvdata(pdev));
}

static const struct of_device_id st7571_of_match[] = {
	{ .compatible = "sitronix,st7567", .data = &st7567_config },
	{ .compatible = "sitronix,st7571", .data = &st7571_config },
	{},
};
MODULE_DEVICE_TABLE(of, st7571_of_match);

static struct platform_driver st7571_pif_driver = {
	.driver = {
		.name = "st7571-pif",
		.of_match_table = st7571_of_match,
	},
	.probe = st7571_pif_probe,
	.remove = st7571_pif_remove,
};
module_platform_driver(st7571_pif_driver);

MODULE_DESCRIPTION("DRM Driver for Sitronix ST7571 LCD controller (BCMRING PIF)");
MODULE_LICENSE("GPL");
MODULE_IMPORT_NS("DRM_ST7571");
