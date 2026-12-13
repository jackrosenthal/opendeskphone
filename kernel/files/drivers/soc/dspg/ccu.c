// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 coherency control unit
 *
 * A CCU sits between AHB bus masters and the DRAM controller.  After a DMA
 * write, a barrier makes the CCU write a dummy word to DRAM behind the
 * buffered master writes, so the CPU sees the data once the barrier ends.
 */

#include <linux/bitfield.h>
#include <linux/device.h>
#include <linux/io.h>
#include <linux/iopoll.h>
#include <linux/of.h>
#include <linux/of_platform.h>
#include <linux/platform_device.h>
#include <linux/reset.h>
#include <linux/soc/dspg/ccu.h>
#include <linux/spinlock.h>

#define CCU_CONT		0x00
#define  CCU_CONT_MODE		GENMASK(17, 16)	/* meaning unknown */
#define  CCU_CONT_FIFO_DEPTH	GENMASK(21, 18)
#define CCU_STAT		0x04
#define  CCU_STAT_BUSY		BIT(16)
#define CCU_SWTRIG		0x0c
#define  CCU_SWTRIG_KEY		0x90ee
#define CCU_DUMADR		0x10
#define CCU_DUMDAT		0x14
#define  CCU_DUMDAT_VALUE	0xdeadbeef

#define CCU_FIFO_DEPTH_MAX	16

struct dspg_ccu {
	struct device *dev;
	void __iomem *base;
	spinlock_t lock;
};

static u8 dspg_ccu_dummy[64] __aligned(64);

static void dspg_ccu_wait_idle(struct dspg_ccu *ccu)
{
	u32 stat;

	if (readl_poll_timeout_atomic(ccu->base + CCU_STAT, stat,
				      !(stat & CCU_STAT_BUSY), 0, 10000))
		dev_err_ratelimited(ccu->dev, "barrier timeout\n");
}

void dspg_ccu_barrier(struct dspg_ccu *ccu)
{
	unsigned long flags;

	if (!ccu)
		return;

	spin_lock_irqsave(&ccu->lock, flags);
	dspg_ccu_wait_idle(ccu);
	writel(CCU_SWTRIG_KEY, ccu->base + CCU_SWTRIG);
	dspg_ccu_wait_idle(ccu);
	spin_unlock_irqrestore(&ccu->lock, flags);
}
EXPORT_SYMBOL_GPL(dspg_ccu_barrier);

static void dspg_ccu_put_device(void *data)
{
	put_device(data);
}

struct dspg_ccu *devm_dspg_ccu_get(struct device *dev)
{
	struct platform_device *pdev;
	struct device_node *np;
	struct dspg_ccu *ccu;
	int ret;

	np = of_parse_phandle(dev->of_node, "dspg,ccu", 0);
	if (!np)
		return NULL;

	pdev = of_find_device_by_node(np);
	of_node_put(np);
	if (!pdev)
		return ERR_PTR(-EPROBE_DEFER);

	ret = devm_add_action_or_reset(dev, dspg_ccu_put_device, &pdev->dev);
	if (ret)
		return ERR_PTR(ret);

	ccu = platform_get_drvdata(pdev);
	return ccu ?: ERR_PTR(-EPROBE_DEFER);
}
EXPORT_SYMBOL_GPL(devm_dspg_ccu_get);

static int dspg_ccu_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct reset_control *rst;
	struct dspg_ccu *ccu;
	u32 depth;
	int ret;

	ccu = devm_kzalloc(dev, sizeof(*ccu), GFP_KERNEL);
	if (!ccu)
		return -ENOMEM;
	ccu->dev = dev;
	spin_lock_init(&ccu->lock);

	ccu->base = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(ccu->base))
		return PTR_ERR(ccu->base);

	ret = of_property_read_u32(dev->of_node, "fifo-depth", &depth);
	if (ret)
		return dev_err_probe(dev, ret, "no fifo-depth\n");
	if (depth < 1 || depth > CCU_FIFO_DEPTH_MAX)
		return dev_err_probe(dev, -EINVAL, "invalid fifo-depth %u\n",
				     depth);

	rst = devm_reset_control_get_optional_shared_deasserted(dev, NULL);
	if (IS_ERR(rst))
		return dev_err_probe(dev, PTR_ERR(rst), "no reset\n");

	writel(FIELD_PREP(CCU_CONT_FIFO_DEPTH, depth - 1) | CCU_CONT_MODE,
	       ccu->base + CCU_CONT);
	writel(virt_to_phys(dspg_ccu_dummy), ccu->base + CCU_DUMADR);
	writel(CCU_DUMDAT_VALUE, ccu->base + CCU_DUMDAT);

	platform_set_drvdata(pdev, ccu);
	return 0;
}

static const struct of_device_id dspg_ccu_of_match[] = {
	{ .compatible = "dspg,ccu" },
	{ }
};

static struct platform_driver dspg_ccu_driver = {
	.probe	= dspg_ccu_probe,
	.driver	= {
		.name			= "dspg-ccu",
		.of_match_table		= dspg_ccu_of_match,
		.suppress_bind_attrs	= true,
	},
};

static int __init dspg_ccu_init(void)
{
	return platform_driver_register(&dspg_ccu_driver);
}
arch_initcall(dspg_ccu_init);
