// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 watchdog timer
 */

#include <linux/bits.h>
#include <linux/clk.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/iopoll.h>
#include <linux/mfd/syscon.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/regmap.h>
#include <linux/watchdog.h>

#define WDT_CTRL		0x00
#define WDT_CTRL_SCALE		GENMASK(1, 0)
#define WDT_CTRL_EN		BIT(2)
#define WDT_KEY			0x04
#define WDT_KEY_START		0xabcd
#define WDT_REFRESH		0x08
#define WDT_REFRESH_KEY1	0xa5a5
#define WDT_REFRESH_KEY2	0x5a5a
#define WDT_STATUS		0x0c
#define WDT_STATUS_MASK		GENMASK(2, 0)
#define WDT_STATUS_RUNNING	3
#define WDT_CNT(n)		(0x10 + 4 * (n))
#define WDT_INTCLR		0x1c

#define CMU_RSTSR		0x48
#define CMU_RSTSR_WDT		BIT(3)

/* The period is 32768 * 10^scale input clocks. */
#define WDT_BASE_TICKS		32768
#define WDT_MAX_SCALE		3
#define WDT_DEFAULT_TIMEOUT	10

struct dvf99_wdt {
	struct watchdog_device wdd;
	void __iomem *base;
	unsigned long rate;
};

static u32 dvf99_wdt_ticks(unsigned int scale)
{
	u32 ticks = WDT_BASE_TICKS;

	while (scale--)
		ticks *= 10;
	return ticks;
}

static u32 dvf99_wdt_count(struct dvf99_wdt *wdt)
{
	return (readw(wdt->base + WDT_CNT(2)) & 0x1ff) << 16 |
	       (readw(wdt->base + WDT_CNT(1)) & 0xff) << 8 |
	       (readw(wdt->base + WDT_CNT(0)) & 0xff);
}

static u32 dvf99_wdt_kick(struct dvf99_wdt *wdt)
{
	writew(WDT_REFRESH_KEY1, wdt->base + WDT_REFRESH);
	writew(WDT_REFRESH_KEY2, wdt->base + WDT_REFRESH);
	return dvf99_wdt_count(wdt);
}

static u16 dvf99_wdt_unlock(struct dvf99_wdt *wdt)
{
	writew(WDT_KEY_START, wdt->base + WDT_KEY);
	writew(WDT_KEY_START, wdt->base + WDT_KEY);
	return readw(wdt->base + WDT_STATUS);
}

static bool dvf99_wdt_running(struct dvf99_wdt *wdt)
{
	return (readw(wdt->base + WDT_STATUS) & WDT_STATUS_MASK) ==
	       WDT_STATUS_RUNNING;
}

static int dvf99_wdt_start(struct watchdog_device *wdd)
{
	struct dvf99_wdt *wdt = watchdog_get_drvdata(wdd);
	u16 sts;
	int ret;

	ret = read_poll_timeout_atomic(dvf99_wdt_unlock, sts,
				       (sts & WDT_STATUS_MASK) == WDT_STATUS_RUNNING,
				       1, 100, false, wdt);
	if (ret)
		return ret;

	writew(readw(wdt->base + WDT_CTRL) | WDT_CTRL_EN, wdt->base + WDT_CTRL);
	return 0;
}

static int dvf99_wdt_ping(struct watchdog_device *wdd)
{
	struct dvf99_wdt *wdt = watchdog_get_drvdata(wdd);
	u32 old, cnt;

	/* The counter restarts from zero, so zero means just refreshed. */
	old = dvf99_wdt_count(wdt);
	if (!old)
		return 0;

	/* A refresh can be lost; repeat it until the counter restarts. */
	return read_poll_timeout(dvf99_wdt_kick, cnt, cnt < old, 20, 2000,
				 false, wdt);
}

static unsigned int dvf99_wdt_scale_timeout(struct dvf99_wdt *wdt,
					    unsigned int scale)
{
	return dvf99_wdt_ticks(scale) / wdt->rate;
}

static int dvf99_wdt_set_timeout(struct watchdog_device *wdd,
				 unsigned int timeout)
{
	struct dvf99_wdt *wdt = watchdog_get_drvdata(wdd);
	unsigned int scale = 0;
	u16 ctrl;

	/* The hardware keeps the period it started with. */
	if (dvf99_wdt_running(wdt)) {
		scale = readw(wdt->base + WDT_CTRL) & WDT_CTRL_SCALE;
		wdd->timeout = dvf99_wdt_scale_timeout(wdt, scale);
		return 0;
	}

	while (scale < WDT_MAX_SCALE &&
	       dvf99_wdt_scale_timeout(wdt, scale) < timeout)
		scale++;

	ctrl = readw(wdt->base + WDT_CTRL) & ~WDT_CTRL_SCALE;
	writew(ctrl | scale, wdt->base + WDT_CTRL);
	/* Past the longest period, the core pings at the hardware's rate. */
	wdd->timeout = max(timeout, dvf99_wdt_scale_timeout(wdt, scale));

	return 0;
}

static unsigned int dvf99_wdt_get_timeleft(struct watchdog_device *wdd)
{
	struct dvf99_wdt *wdt = watchdog_get_drvdata(wdd);
	unsigned int scale = readw(wdt->base + WDT_CTRL) & WDT_CTRL_SCALE;
	u32 ticks = dvf99_wdt_ticks(scale);
	u32 cnt = dvf99_wdt_count(wdt);

	return cnt < ticks ? (ticks - cnt) / wdt->rate : 0;
}

static irqreturn_t dvf99_wdt_irq(int irq, void *data)
{
	struct dvf99_wdt *wdt = data;

	writew(1, wdt->base + WDT_INTCLR);
	dev_crit(wdt->wdd.parent, "watchdog expired\n");

	return IRQ_HANDLED;
}

static const struct watchdog_info dvf99_wdt_info = {
	.options = WDIOF_SETTIMEOUT | WDIOF_KEEPALIVEPING | WDIOF_MAGICCLOSE |
		   WDIOF_CARDRESET,
	.identity = "DVF99 Watchdog",
};

/*
 * The watchdog cannot be stopped once started, so there is no stop, and
 * the core keeps the watchdog fed while the device is closed, which needs
 * max_hw_heartbeat_ms.
 */
static const struct watchdog_ops dvf99_wdt_ops = {
	.owner = THIS_MODULE,
	.start = dvf99_wdt_start,
	.ping = dvf99_wdt_ping,
	.set_timeout = dvf99_wdt_set_timeout,
	.get_timeleft = dvf99_wdt_get_timeleft,
};

/* The CMU is not a syscon, so its regmap is made from the node directly. */
static unsigned int dvf99_wdt_bootstatus(struct device *dev)
{
	struct device_node *np;
	struct regmap *cmu;
	u32 rstsr;

	np = of_parse_phandle(dev->of_node, "dspg,cmu", 0);
	if (!np)
		return 0;

	cmu = device_node_to_regmap(np);
	of_node_put(np);
	if (IS_ERR(cmu) || regmap_read(cmu, CMU_RSTSR, &rstsr)) {
		dev_warn(dev, "cannot read reset status\n");
		return 0;
	}

	return rstsr & CMU_RSTSR_WDT ? WDIOF_CARDRESET : 0;
}

static int dvf99_wdt_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct watchdog_device *wdd;
	struct dvf99_wdt *wdt;
	struct clk *clk;
	int irq, ret;

	wdt = devm_kzalloc(dev, sizeof(*wdt), GFP_KERNEL);
	if (!wdt)
		return -ENOMEM;

	wdt->base = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(wdt->base))
		return PTR_ERR(wdt->base);

	clk = devm_clk_get_enabled(dev, NULL);
	if (IS_ERR(clk))
		return dev_err_probe(dev, PTR_ERR(clk), "failed to get clock\n");

	wdt->rate = clk_get_rate(clk);
	if (!wdt->rate || dvf99_wdt_ticks(WDT_MAX_SCALE) < wdt->rate)
		return dev_err_probe(dev, -EINVAL, "unsupported clock rate %lu\n",
				     wdt->rate);

	wdd = &wdt->wdd;
	wdd->parent = dev;
	wdd->info = &dvf99_wdt_info;
	wdd->ops = &dvf99_wdt_ops;
	wdd->min_timeout = 1;
	wdd->max_hw_heartbeat_ms =
		dvf99_wdt_scale_timeout(wdt, WDT_MAX_SCALE) * MSEC_PER_SEC;
	wdd->timeout = WDT_DEFAULT_TIMEOUT;
	wdd->bootstatus = dvf99_wdt_bootstatus(dev);
	watchdog_set_drvdata(wdd, wdt);
	watchdog_init_timeout(wdd, 0, dev);

	if (dvf99_wdt_running(wdt))
		set_bit(WDOG_HW_RUNNING, &wdd->status);

	ret = dvf99_wdt_set_timeout(wdd, wdd->timeout);
	if (ret)
		return ret;

	irq = platform_get_irq_optional(pdev, 0);
	if (irq > 0) {
		ret = devm_request_irq(dev, irq, dvf99_wdt_irq, 0,
				       dev_name(dev), wdt);
		if (ret)
			return ret;
	} else if (irq != -ENXIO) {
		return irq;
	}

	return devm_watchdog_register_device(dev, wdd);
}

static const struct of_device_id dvf99_wdt_of_match[] = {
	{ .compatible = "dspg,dvf99-wdt" },
	{ }
};
MODULE_DEVICE_TABLE(of, dvf99_wdt_of_match);

static struct platform_driver dvf99_wdt_driver = {
	.probe = dvf99_wdt_probe,
	.driver = {
		.name = "dvf99-wdt",
		.of_match_table = dvf99_wdt_of_match,
	},
};
module_platform_driver(dvf99_wdt_driver);

MODULE_DESCRIPTION("DSP Group DVF99 watchdog driver");
MODULE_LICENSE("GPL");
