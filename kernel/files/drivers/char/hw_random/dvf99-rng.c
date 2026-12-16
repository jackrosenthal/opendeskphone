// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 TRNG: the random number generator of the SoC's crypto
 * engine.  Each kick writes 256 random bits to a keystore slot.
 */

#include <linux/bits.h>
#include <linux/clk.h>
#include <linux/hw_random.h>
#include <linux/io.h>
#include <linux/iopoll.h>
#include <linux/minmax.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/reset.h>

#define TRNG_CFG		0x008
#define TRNG_KICK		0x00c
#define TRNG_STATUS		0x010
#define TRNG_CLR_STATUS		0x014
/* Keystore slot TRNG_SLOT */
#define TRNG_OUT(n)		(0x17e0 + 4 * (n))

/* The last 256-bit keystore slot */
#define TRNG_SLOT		0x4f
#define TRNG_KICK_MAGIC		0xaa55bb11
#define TRNG_STATUS_BUSY	BIT(0)
#define TRNG_STATUS_READY	BIT(1)
#define TRNG_WORDS		8

/* One kick takes about 0.5 ms. */
#define TRNG_POLL_US		100
#define TRNG_TIMEOUT_US		10000

struct dvf99_rng {
	struct hwrng rng;
	void __iomem *base;
};

/* Blocks even without @wait: the TRNG answers within a millisecond. */
static int dvf99_rng_read(struct hwrng *rng, void *buf, size_t max, bool wait)
{
	struct dvf99_rng *priv = container_of(rng, struct dvf99_rng, rng);
	size_t words = min(max / 4, TRNG_WORDS);
	u32 *out = buf;
	u32 status;
	size_t i;
	int ret;

	ret = readl_poll_timeout(priv->base + TRNG_STATUS, status,
				 !(status & TRNG_STATUS_BUSY), TRNG_POLL_US,
				 TRNG_TIMEOUT_US);
	if (ret)
		return ret;

	writel(TRNG_SLOT, priv->base + TRNG_CFG);
	writel(TRNG_KICK_MAGIC, priv->base + TRNG_KICK);

	ret = readl_poll_timeout(priv->base + TRNG_STATUS, status,
				 status & TRNG_STATUS_READY, TRNG_POLL_US,
				 TRNG_TIMEOUT_US);
	if (ret)
		return ret;

	writel(1, priv->base + TRNG_CLR_STATUS);

	for (i = 0; i < words; i++)
		out[i] = readl(priv->base + TRNG_OUT(i));

	return words * 4;
}

static int dvf99_rng_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct reset_control *rst;
	struct dvf99_rng *priv;
	struct clk *clk;

	priv = devm_kzalloc(dev, sizeof(*priv), GFP_KERNEL);
	if (!priv)
		return -ENOMEM;

	priv->base = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(priv->base))
		return PTR_ERR(priv->base);

	clk = devm_clk_get_enabled(dev, NULL);
	if (IS_ERR(clk))
		return dev_err_probe(dev, PTR_ERR(clk), "no clock\n");

	rst = devm_reset_control_get_exclusive_deasserted(dev, NULL);
	if (IS_ERR(rst))
		return dev_err_probe(dev, PTR_ERR(rst), "no reset\n");

	priv->rng.name = "dvf99";
	priv->rng.read = dvf99_rng_read;

	return devm_hwrng_register(dev, &priv->rng);
}

static const struct of_device_id dvf99_rng_of_match[] = {
	{ .compatible = "dspg,dvf99-crypto" },
	{ }
};
MODULE_DEVICE_TABLE(of, dvf99_rng_of_match);

static struct platform_driver dvf99_rng_driver = {
	.probe = dvf99_rng_probe,
	.driver = {
		.name = "dvf99-rng",
		.of_match_table = dvf99_rng_of_match,
	},
};
module_platform_driver(dvf99_rng_driver);

MODULE_DESCRIPTION("DSP Group DVF99 TRNG driver");
MODULE_LICENSE("GPL");
