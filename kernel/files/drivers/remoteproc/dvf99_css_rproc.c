// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 CSS: the second ARM core of the SoC, which owns the audio
 * blocks.  The firmware is an ELF whose loadable segments go to the CSS's
 * ITCM and DTCM.  The CSS reaches the application core through a region of
 * DRAM, whose address goes in a boot block in ITCM, and the SEC mailbox.
 *
 * A child device, "dvf99-css-pcm", moves audio through the region.
 */

#include <linux/clk.h>
#include <linux/delay.h>
#include <linux/io.h>
#include <linux/mailbox_client.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/of_reserved_mem.h>
#include <linux/platform_device.h>
#include <linux/remoteproc.h>
#include <linux/remoteproc/dvf99_css.h>
#include <linux/reset.h>
#include <linux/spinlock.h>

#include "remoteproc_internal.h"

/* CSS addresses of the tightly coupled memories */
#define CSS_ITCM_DA		0x00000000
#define CSS_DTCM_DA		0x00100000

#define CSS_BOOT_OFFSET		0x20
#define CSS_BOOT_BASE		0x00
#define CSS_BOOT_SIZE		0x04
#define CSS_BOOT_LEN		0x14

#define CSS_FIRMWARE		"dvf99-css.elf"

static const char * const dvf99_css_clk_names[] = {
	"bmp", "drt", "dclass", "apu", "pmu", "timer2",
};

static const char * const dvf99_css_rst_names[] = {
	"bmp", "drt", "dclass", "timers",
};

struct dvf99_css_mem {
	void __iomem *va;
	u32 da;
	size_t size;
};

struct dvf99_css {
	struct device *dev;
	struct rproc *rproc;
	struct dvf99_css_mem itcm;
	struct dvf99_css_mem dtcm;
	void *region;
	phys_addr_t region_phys;
	size_t region_size;
	struct clk *css_clk;
	struct clk *cpu_clk;
	struct clk_bulk_data clks[ARRAY_SIZE(dvf99_css_clk_names)];
	struct reset_control *css_rst;
	struct reset_control *cpu_rst;
	struct reset_control_bulk_data rsts[ARRAY_SIZE(dvf99_css_rst_names)];
	struct mbox_client mbox_client;
	struct mbox_chan *mbox;
	/* Guards client */
	spinlock_t lock;
	struct dvf99_css_client *client;
	/* Whether this run's firmware version mismatch is logged */
	bool mismatch_logged;
};

struct dvf99_css *dvf99_css_get(struct device *dev)
{
	return dev_get_drvdata(dev->parent);
}
EXPORT_SYMBOL_GPL(dvf99_css_get);

void *dvf99_css_region(struct dvf99_css *css, phys_addr_t *phys, size_t *size)
{
	*phys = css->region_phys;
	*size = css->region_size;
	return css->region;
}
EXPORT_SYMBOL_GPL(dvf99_css_region);

int dvf99_css_ready(struct dvf99_css *css)
{
	struct dvf99_css_control *ctl = css->region;
	u32 version;

	if (READ_ONCE(css->rproc->state) != RPROC_RUNNING ||
	    le32_to_cpu(READ_ONCE(ctl->magic)) != DVF99_CSS_MAGIC)
		return -EAGAIN;

	version = le32_to_cpu(READ_ONCE(ctl->version));
	if (version == DVF99_CSS_VERSION)
		return 0;

	if (!css->mismatch_logged) {
		css->mismatch_logged = true;
		dev_err(css->dev, "firmware version %u, driver version %u\n",
			version, DVF99_CSS_VERSION);
	}
	return -EPROTO;
}
EXPORT_SYMBOL_GPL(dvf99_css_ready);

void dvf99_css_set_client(struct dvf99_css *css,
			  struct dvf99_css_client *client)
{
	unsigned long flags;

	spin_lock_irqsave(&css->lock, flags);
	css->client = client;
	spin_unlock_irqrestore(&css->lock, flags);
}
EXPORT_SYMBOL_GPL(dvf99_css_set_client);

static void dvf99_css_doorbell(struct mbox_client *cl, void *msg)
{
	struct dvf99_css *css = container_of(cl, struct dvf99_css, mbox_client);
	struct dvf99_css_control *ctl = css->region;

	if (le32_to_cpu(READ_ONCE(ctl->state)) == DVF99_CSS_STATE_FAULT) {
		dev_err(css->dev, "fault %u at %#x\n",
			le32_to_cpu(READ_ONCE(ctl->fault)),
			le32_to_cpu(READ_ONCE(ctl->fault_address)));
		rproc_report_crash(css->rproc, RPROC_FATAL_ERROR);
		return;
	}

	spin_lock(&css->lock);
	if (css->client)
		css->client->doorbell(css->client);
	spin_unlock(&css->lock);
}

/* The ARM's reset changes only with its clock stopped. */
static int dvf99_css_cpu_reset(struct dvf99_css *css, bool assert)
{
	int ret;

	clk_disable(css->cpu_clk);
	if (assert)
		ret = reset_control_assert(css->cpu_rst);
	else
		ret = reset_control_deassert(css->cpu_rst);
	clk_enable(css->cpu_clk);

	return ret;
}

/*
 * Powers the CSS and the audio blocks, with the CSS's ARM held in reset but
 * clocked, which opens the TCMs to the application core.
 */
static int dvf99_css_prepare(struct rproc *rproc)
{
	struct dvf99_css *css = rproc->priv;
	int ret;

	ret = reset_control_deassert(css->css_rst);
	if (ret)
		return ret;
	ret = clk_prepare_enable(css->css_clk);
	if (ret)
		goto err_css_rst;
	ret = clk_bulk_prepare_enable(ARRAY_SIZE(css->clks), css->clks);
	if (ret)
		goto err_css_clk;
	ret = reset_control_assert(css->cpu_rst);
	if (ret)
		goto err_clks;
	ret = clk_prepare_enable(css->cpu_clk);
	if (ret)
		goto err_clks;

	return 0;

err_clks:
	clk_bulk_disable_unprepare(ARRAY_SIZE(css->clks), css->clks);
err_css_clk:
	clk_disable_unprepare(css->css_clk);
err_css_rst:
	reset_control_assert(css->css_rst);
	return ret;
}

static int dvf99_css_unprepare(struct rproc *rproc)
{
	struct dvf99_css *css = rproc->priv;

	clk_disable_unprepare(css->cpu_clk);
	clk_bulk_disable_unprepare(ARRAY_SIZE(css->clks), css->clks);
	reset_control_assert(css->css_rst);
	usleep_range(2000, 3000);
	clk_disable_unprepare(css->css_clk);

	return 0;
}

static int dvf99_css_start(struct rproc *rproc)
{
	struct dvf99_css *css = rproc->priv;
	void __iomem *boot = css->itcm.va + CSS_BOOT_OFFSET;
	unsigned int i;
	int ret;

	for (i = 0; i < CSS_BOOT_LEN; i += 4)
		writel(0, boot + i);
	writel(css->region_phys, boot + CSS_BOOT_BASE);
	writel(css->region_size, boot + CSS_BOOT_SIZE);

	memset(css->region, 0, sizeof(struct dvf99_css_control));
	/* Clear the last run's control block before the firmware runs. */
	wmb();
	css->mismatch_logged = false;

	ret = reset_control_bulk_assert(ARRAY_SIZE(css->rsts), css->rsts);
	if (ret)
		return ret;
	udelay(1);
	ret = reset_control_bulk_deassert(ARRAY_SIZE(css->rsts), css->rsts);
	if (ret)
		return ret;

	ret = dvf99_css_cpu_reset(css, false);
	if (ret)
		return ret;
	usleep_range(2000, 3000);

	return 0;
}

static int dvf99_css_stop(struct rproc *rproc)
{
	struct dvf99_css *css = rproc->priv;
	int ret;

	spin_lock_irq(&css->lock);
	if (css->client)
		css->client->stop(css->client);
	spin_unlock_irq(&css->lock);

	ret = dvf99_css_cpu_reset(css, true);
	usleep_range(1000, 2000);
	reset_control_bulk_assert(ARRAY_SIZE(css->rsts), css->rsts);

	return ret;
}

static void *dvf99_css_da_to_va(struct rproc *rproc, u64 da, size_t len,
				bool *is_iomem)
{
	struct dvf99_css *css = rproc->priv;
	struct dvf99_css_mem *mems[] = { &css->itcm, &css->dtcm };
	unsigned int i;

	for (i = 0; i < ARRAY_SIZE(mems); i++) {
		struct dvf99_css_mem *mem = mems[i];

		if (da < mem->da || len > mem->size ||
		    da - mem->da > mem->size - len)
			continue;
		if (is_iomem)
			*is_iomem = true;
		return (void __force *)(mem->va + (da - mem->da));
	}

	return NULL;
}

static const struct rproc_ops dvf99_css_ops = {
	.prepare = dvf99_css_prepare,
	.unprepare = dvf99_css_unprepare,
	.start = dvf99_css_start,
	.stop = dvf99_css_stop,
	.da_to_va = dvf99_css_da_to_va,
	.load = rproc_elf_load_segments,
	.sanity_check = rproc_elf_sanity_check,
};

static int dvf99_css_map(struct platform_device *pdev, const char *name,
			 u32 da, struct dvf99_css_mem *mem)
{
	struct resource *res;

	mem->va = devm_platform_ioremap_resource_byname(pdev, name);
	if (IS_ERR(mem->va))
		return PTR_ERR(mem->va);

	res = platform_get_resource_byname(pdev, IORESOURCE_MEM, name);
	mem->da = da;
	mem->size = resource_size(res);
	return 0;
}

static void dvf99_css_free_mbox(void *data)
{
	mbox_free_channel(data);
}

static void dvf99_css_remove_pcm(void *data)
{
	platform_device_unregister(data);
}

static int dvf99_css_add_pcm(struct dvf99_css *css)
{
	struct platform_device *pcm;
	int ret;

	pcm = platform_device_alloc("dvf99-css-pcm", PLATFORM_DEVID_AUTO);
	if (!pcm)
		return -ENOMEM;

	pcm->dev.parent = css->dev;
	device_set_of_node_from_dev(&pcm->dev, css->dev);
	ret = platform_device_add(pcm);
	if (ret) {
		platform_device_put(pcm);
		return ret;
	}

	return devm_add_action_or_reset(css->dev, dvf99_css_remove_pcm, pcm);
}

static int dvf99_css_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct device_node *np = dev->of_node;
	const char *fw_name = CSS_FIRMWARE;
	struct resource res;
	struct dvf99_css *css;
	struct rproc *rproc;
	unsigned int i;
	int ret;

	of_property_read_string(np, "firmware-name", &fw_name);

	rproc = devm_rproc_alloc(dev, dev_name(dev), &dvf99_css_ops, fw_name,
				 sizeof(*css));
	if (!rproc)
		return -ENOMEM;
	rproc->auto_boot = false;

	css = rproc->priv;
	css->dev = dev;
	css->rproc = rproc;
	spin_lock_init(&css->lock);

	ret = dvf99_css_map(pdev, "itcm", CSS_ITCM_DA, &css->itcm);
	if (ret)
		return ret;
	ret = dvf99_css_map(pdev, "dtcm", CSS_DTCM_DA, &css->dtcm);
	if (ret)
		return ret;

	ret = of_reserved_mem_region_to_resource(np, 0, &res);
	if (ret)
		return dev_err_probe(dev, ret, "no memory-region\n");
	css->region_phys = res.start;
	css->region_size = resource_size(&res);
	if (css->region_size < sizeof(struct dvf99_css_control))
		return dev_err_probe(dev, -EINVAL, "memory-region too small\n");
	css->region = devm_memremap(dev, css->region_phys, css->region_size,
				    MEMREMAP_WC);
	if (IS_ERR(css->region))
		return PTR_ERR(css->region);

	css->css_clk = devm_clk_get(dev, "css");
	if (IS_ERR(css->css_clk))
		return dev_err_probe(dev, PTR_ERR(css->css_clk), "no css clock\n");
	css->cpu_clk = devm_clk_get(dev, "cpu");
	if (IS_ERR(css->cpu_clk))
		return dev_err_probe(dev, PTR_ERR(css->cpu_clk), "no cpu clock\n");
	for (i = 0; i < ARRAY_SIZE(css->clks); i++)
		css->clks[i].id = dvf99_css_clk_names[i];
	ret = devm_clk_bulk_get(dev, ARRAY_SIZE(css->clks), css->clks);
	if (ret)
		return dev_err_probe(dev, ret, "missing clocks\n");

	css->css_rst = devm_reset_control_get_exclusive(dev, "css");
	if (IS_ERR(css->css_rst))
		return dev_err_probe(dev, PTR_ERR(css->css_rst), "no css reset\n");
	css->cpu_rst = devm_reset_control_get_exclusive(dev, "cpu");
	if (IS_ERR(css->cpu_rst))
		return dev_err_probe(dev, PTR_ERR(css->cpu_rst), "no cpu reset\n");
	for (i = 0; i < ARRAY_SIZE(css->rsts); i++)
		css->rsts[i].id = dvf99_css_rst_names[i];
	ret = devm_reset_control_bulk_get_exclusive(dev, ARRAY_SIZE(css->rsts),
						    css->rsts);
	if (ret)
		return dev_err_probe(dev, ret, "missing resets\n");

	css->mbox_client.dev = dev;
	css->mbox_client.rx_callback = dvf99_css_doorbell;
	css->mbox = mbox_request_channel(&css->mbox_client, 0);
	if (IS_ERR(css->mbox))
		return dev_err_probe(dev, PTR_ERR(css->mbox), "no mailbox\n");
	ret = devm_add_action_or_reset(dev, dvf99_css_free_mbox, css->mbox);
	if (ret)
		return ret;

	platform_set_drvdata(pdev, css);

	ret = devm_rproc_add(dev, rproc);
	if (ret)
		return ret;

	return dvf99_css_add_pcm(css);
}

static const struct of_device_id dvf99_css_of_match[] = {
	{ .compatible = "dspg,dvf99-css" },
	{ }
};
MODULE_DEVICE_TABLE(of, dvf99_css_of_match);

static struct platform_driver dvf99_css_driver = {
	.probe = dvf99_css_probe,
	.driver = {
		.name = "dvf99-css",
		.of_match_table = dvf99_css_of_match,
	},
};
module_platform_driver(dvf99_css_driver);

MODULE_DESCRIPTION("DSP Group DVF99 CSS remote processor driver");
MODULE_LICENSE("GPL");
