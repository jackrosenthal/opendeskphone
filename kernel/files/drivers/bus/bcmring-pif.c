// SPDX-License-Identifier: GPL-2.0-only
/*
 * Broadcom BCMRING parallel interface (PIF): an 8080 and 6800 host bus on
 * the LCD pads, which Broadcom's code also calls the SMI.  The driver uses
 * the direct mode alone, for writes, as the stock kernel of the Polycom
 * VVX 301 does, and populates the devices on the bus.
 *
 * Written from the stock VVX 301 kernel (Linux 2.6.27.18, pifHw_*).  The
 * registers and fields match the BCM2835's SMI.
 */

#include <linux/bitfield.h>
#include <linux/bits.h>
#include <linux/clk.h>
#include <linux/bcmring-pif.h>
#include <linux/io.h>
#include <linux/iopoll.h>
#include <linux/mfd/syscon.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/of.h>
#include <linux/of_platform.h>
#include <linux/platform_device.h>
#include <linux/regmap.h>
#include <linux/reset.h>

#define PIF_CS			0x00
#define PIF_CS_ENABLE		BIT(0)
#define PIF_EI			0x0c
#define PIF_EI_HIGHSPEED	BIT(8)
#define PIF_DSW0		0x14
#define PIF_DCS			0x34
#define PIF_DCS_ENABLE		BIT(0)
#define PIF_DCS_START		BIT(1)
#define PIF_DCS_DONE		BIT(2)
#define PIF_DCS_WRITE		BIT(3)
#define PIF_DA			0x38
#define PIF_DA_ADDR		GENMASK(5, 0)
#define PIF_DA_DEVICE		GENMASK(9, 8)
#define PIF_DD			0x3c

/*
 * Write timing set 0 as the stock kernel leaves the register: setup, hold,
 * pace, and strobe 63 cycles each.  Stock asks for 8 bits and 0x7f setup
 * and hold, and the overflow sets a 16-bit width and the swap bit.
 * Direct writes put the byte on the low data lines either way.
 */
#define PIF_DSW0_STOCK		0x7f7f3f3f

#define PIF_TIMEOUT_US		100

/* The LCD pads' drive strength and the CLFP pull, in chipc */
#define CHIPC_LCD_DRIVE		0x15c
#define CHIPC_LCD_DRIVE_MASK	0x07077777
#define CHIPC_LCD_DRIVE_12MA	0x07077777
#define CHIPC_LCD_DRIVE_4MA	0x02022222
#define CHIPC_LCD_PULL		0x170
#define CHIPC_LCD_PULL_CLFP	GENMASK(27, 26)
#define CHIPC_LCD_PULL_CLFP_UP	FIELD_PREP(CHIPC_LCD_PULL_CLFP, 1)

struct bcmring_pif {
	struct device *dev;
	void __iomem *base;
	struct regmap *chipc;
	/* Held from a write's start to its end */
	struct mutex lock;
};

struct bcmring_pif *bcmring_pif_get(struct device *child)
{
	struct device *parent = child->parent;

	if (!parent || !of_device_is_compatible(parent->of_node, "brcm,bcmring-pif"))
		return ERR_PTR(-ENODEV);

	return dev_get_drvdata(parent);
}
EXPORT_SYMBOL_GPL(bcmring_pif_get);

int bcmring_pif_write_start(struct bcmring_pif *pif, u8 addr, u32 data)
	__acquires(&pif->lock)
{
	if (addr > FIELD_MAX(PIF_DA_ADDR))
		return -EINVAL;

	mutex_lock(&pif->lock);

	writel(0, pif->base + PIF_DCS);
	writel(0, pif->base + PIF_CS);
	writel(readl(pif->base + PIF_EI) & ~PIF_EI_HIGHSPEED, pif->base + PIF_EI);
	writel(FIELD_PREP(PIF_DA_ADDR, addr) | FIELD_PREP(PIF_DA_DEVICE, 0),
	       pif->base + PIF_DA);
	writel(data, pif->base + PIF_DD);
	writel(PIF_DCS_WRITE | PIF_DCS_DONE | PIF_DCS_ENABLE, pif->base + PIF_DCS);
	writel(PIF_DCS_WRITE | PIF_DCS_DONE | PIF_DCS_ENABLE | PIF_DCS_START,
	       pif->base + PIF_DCS);

	return 0;
}
EXPORT_SYMBOL_GPL(bcmring_pif_write_start);

int bcmring_pif_wait(struct bcmring_pif *pif)
	__releases(&pif->lock)
{
	u32 val;
	int ret;

	ret = readl_poll_timeout_atomic(pif->base + PIF_DCS, val,
					val & PIF_DCS_DONE, 0, PIF_TIMEOUT_US);
	writel(PIF_DCS_DONE, pif->base + PIF_DCS);
	mutex_unlock(&pif->lock);

	if (ret)
		dev_err_ratelimited(pif->dev, "Write timed out\n");

	return ret;
}
EXPORT_SYMBOL_GPL(bcmring_pif_wait);

static void bcmring_pif_release_pads(void *data)
{
	struct bcmring_pif *pif = data;

	regmap_update_bits(pif->chipc, CHIPC_LCD_DRIVE, CHIPC_LCD_DRIVE_MASK,
			   CHIPC_LCD_DRIVE_4MA);
}

static int bcmring_pif_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct reset_control *rst;
	struct bcmring_pif *pif;
	struct clk *clk;
	int ret;

	pif = devm_kzalloc(dev, sizeof(*pif), GFP_KERNEL);
	if (!pif)
		return -ENOMEM;
	pif->dev = dev;

	ret = devm_mutex_init(dev, &pif->lock);
	if (ret)
		return ret;

	pif->base = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(pif->base))
		return PTR_ERR(pif->base);

	pif->chipc = syscon_regmap_lookup_by_phandle(dev->of_node, "brcm,chipc");
	if (IS_ERR(pif->chipc))
		return dev_err_probe(dev, PTR_ERR(pif->chipc), "Failed to get chipc\n");

	rst = devm_reset_control_get_exclusive_deasserted(dev, NULL);
	if (IS_ERR(rst))
		return dev_err_probe(dev, PTR_ERR(rst), "Failed to get reset\n");

	clk = devm_clk_get_enabled(dev, "pif");
	if (IS_ERR(clk))
		return dev_err_probe(dev, PTR_ERR(clk), "Failed to get PIF clock\n");

	clk = devm_clk_get_enabled(dev, "bus");
	if (IS_ERR(clk))
		return dev_err_probe(dev, PTR_ERR(clk), "Failed to get bus clock\n");

	/* The stock kernel's pads: 12 mA, with a pull-up on CLFP */
	regmap_update_bits(pif->chipc, CHIPC_LCD_DRIVE, CHIPC_LCD_DRIVE_MASK,
			   CHIPC_LCD_DRIVE_12MA);
	regmap_update_bits(pif->chipc, CHIPC_LCD_PULL, CHIPC_LCD_PULL_CLFP,
			   CHIPC_LCD_PULL_CLFP_UP);
	ret = devm_add_action_or_reset(dev, bcmring_pif_release_pads, pif);
	if (ret)
		return ret;

	writel(0, pif->base + PIF_DCS);
	writel(0, pif->base + PIF_CS);
	writel(PIF_DSW0_STOCK, pif->base + PIF_DSW0);
	writel(readl(pif->base + PIF_EI) & ~PIF_EI_HIGHSPEED, pif->base + PIF_EI);

	platform_set_drvdata(pdev, pif);

	return devm_of_platform_populate(dev);
}

static const struct of_device_id bcmring_pif_of_match[] = {
	{ .compatible = "brcm,bcmring-pif" },
	{ }
};
MODULE_DEVICE_TABLE(of, bcmring_pif_of_match);

static struct platform_driver bcmring_pif_driver = {
	.driver = {
		.name = "bcmring-pif",
		.of_match_table = bcmring_pif_of_match,
	},
	.probe = bcmring_pif_probe,
};
module_platform_driver(bcmring_pif_driver);

MODULE_DESCRIPTION("Broadcom BCMRING parallel interface driver");
MODULE_LICENSE("GPL");
