// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DCX SPI controller, the second SPI block of the DVF99 SoCs.
 *
 * The controller has a 32-entry FIFO of 16-bit frames and raises its
 * end-of-transfer interrupt once a programmed number of frames has been
 * sent.  Chip selects are GPIOs.
 */

#include <linux/bitfield.h>
#include <linux/clk.h>
#include <linux/completion.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/iopoll.h>
#include <linux/minmax.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/reset.h>
#include <linux/spi/spi.h>
#include <linux/unaligned.h>

#define DCX_SPI_GLOBAL		0x00
#define  DCX_GLOBAL_FIFO_RES	BIT(2)
#define  DCX_GLOBAL_BLRES	BIT(1)
#define DCX_SPI_CON		0x04
#define  DCX_CON_SHIFT_OFF	BIT(13)
#define  DCX_CON_BPW		GENMASK(12, 9)
#define  DCX_CON_MODE3		BIT(8)
#define  DCX_CON_MASTER		BIT(7)
#define  DCX_CON_DIV		GENMASK(6, 0)
#define DCX_SPI_FRM		0x08
#define DCX_SPI_IER		0x0c
#define  DCX_IER_EOT		BIT(6)
#define DCX_SPI_STAT		0x10
#define  DCX_STAT_BUSY		BIT(6)
#define DCX_SPI_DAT		0x14

#define DCX_SPI_FIFO_SIZE	32
#define DCX_SPI_TIMEOUT_MS	1000

struct dcx_spi {
	void __iomem *regs;
	struct clk *clk;
	struct completion done;
};

static int dcx_spi_setup(struct spi_device *spi)
{
	u32 mode = spi->mode & SPI_MODE_X_MASK;

	/* The controller has one mode bit, which selects mode 3 over 0. */
	if (mode != SPI_MODE_0 && mode != SPI_MODE_3) {
		dev_err(&spi->dev, "SPI mode %u is not supported\n", mode);
		return -EINVAL;
	}

	return 0;
}

static void dcx_spi_fifo_reset(struct dcx_spi *dcx)
{
	u16 val;

	writew(DCX_GLOBAL_FIFO_RES, dcx->regs + DCX_SPI_GLOBAL);
	readw_poll_timeout(dcx->regs + DCX_SPI_GLOBAL, val, !val, 0, 100);
}

static int dcx_spi_transfer_one(struct spi_controller *host,
				struct spi_device *spi,
				struct spi_transfer *xfer)
{
	struct dcx_spi *dcx = spi_controller_get_devdata(host);
	unsigned int width = xfer->bits_per_word > 8 ? 2 : 1;
	unsigned int words = xfer->len / width;
	unsigned long rate = clk_get_rate(dcx->clk);
	const u8 *tx = xfer->tx_buf;
	u8 *rx = xfer->rx_buf;
	unsigned int div, i, n;
	u16 con, val;

	div = clamp_val(DIV_ROUND_UP(rate, 2 * xfer->speed_hz), 1, 127);
	xfer->effective_speed_hz = rate / (2 * div);

	con = DCX_CON_MASTER | FIELD_PREP(DCX_CON_DIV, div) |
	      FIELD_PREP(DCX_CON_BPW, xfer->bits_per_word - 1);
	if ((spi->mode & SPI_MODE_X_MASK) == SPI_MODE_3)
		con |= DCX_CON_MODE3;

	while (words) {
		n = min(words, DCX_SPI_FIFO_SIZE);

		dcx_spi_fifo_reset(dcx);
		writew(con, dcx->regs + DCX_SPI_CON);
		/* A single frame is programmed as 0, not 1. */
		writew(n > 1 ? n : 0, dcx->regs + DCX_SPI_FRM);

		reinit_completion(&dcx->done);
		writew(DCX_IER_EOT, dcx->regs + DCX_SPI_IER);
		for (i = 0; i < n; i++) {
			val = 0;
			if (tx) {
				val = width == 2 ? get_unaligned((const u16 *)tx) : *tx;
				tx += width;
			}
			writew(val, dcx->regs + DCX_SPI_DAT);
		}

		if (!wait_for_completion_timeout(&dcx->done,
						 msecs_to_jiffies(DCX_SPI_TIMEOUT_MS))) {
			writew(0, dcx->regs + DCX_SPI_IER);
			dev_err(&host->dev, "timeout, status %#x\n",
				readw(dcx->regs + DCX_SPI_STAT));
			return -ETIMEDOUT;
		}

		/*
		 * The end-of-transfer interrupt can come before the last frame
		 * has left the shift register.
		 */
		readw_poll_timeout(dcx->regs + DCX_SPI_STAT, val,
				   !(val & DCX_STAT_BUSY), 1, 100);
		writew(con | DCX_CON_SHIFT_OFF, dcx->regs + DCX_SPI_CON);

		for (i = 0; i < n; i++) {
			val = readw(dcx->regs + DCX_SPI_DAT);
			if (!rx)
				continue;
			if (width == 2)
				put_unaligned(val, (u16 *)rx);
			else
				*rx = val;
			rx += width;
		}

		words -= n;
	}

	return 0;
}

static irqreturn_t dcx_spi_irq(int irq, void *dev_id)
{
	struct dcx_spi *dcx = dev_id;

	if (!readw(dcx->regs + DCX_SPI_IER))
		return IRQ_NONE;

	writew(0, dcx->regs + DCX_SPI_IER);
	complete(&dcx->done);

	return IRQ_HANDLED;
}

static int dcx_spi_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct spi_controller *host;
	struct reset_control *rst;
	struct dcx_spi *dcx;
	unsigned long rate;
	u16 val;
	int irq, ret;

	host = devm_spi_alloc_host(dev, sizeof(*dcx));
	if (!host)
		return -ENOMEM;

	dcx = spi_controller_get_devdata(host);
	init_completion(&dcx->done);

	dcx->regs = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(dcx->regs))
		return PTR_ERR(dcx->regs);

	irq = platform_get_irq(pdev, 0);
	if (irq < 0)
		return irq;

	dcx->clk = devm_clk_get_enabled(dev, NULL);
	if (IS_ERR(dcx->clk))
		return dev_err_probe(dev, PTR_ERR(dcx->clk), "failed to get clock\n");

	rate = clk_get_rate(dcx->clk);
	if (!rate)
		return dev_err_probe(dev, -EINVAL, "clock rate is 0\n");

	rst = devm_reset_control_get_optional_exclusive_deasserted(dev, NULL);
	if (IS_ERR(rst))
		return dev_err_probe(dev, PTR_ERR(rst), "failed to get reset\n");

	writew(0, dcx->regs + DCX_SPI_IER);
	writew(DCX_GLOBAL_BLRES | DCX_GLOBAL_FIFO_RES, dcx->regs + DCX_SPI_GLOBAL);
	ret = readw_poll_timeout(dcx->regs + DCX_SPI_GLOBAL, val, !val, 1, 1000);
	if (ret)
		return dev_err_probe(dev, ret, "controller reset timed out\n");

	ret = devm_request_irq(dev, irq, dcx_spi_irq, 0, dev_name(dev), dcx);
	if (ret)
		return dev_err_probe(dev, ret, "failed to request IRQ\n");

	host->bus_num = -1;
	host->mode_bits = SPI_CPOL | SPI_CPHA;
	host->bits_per_word_mask = SPI_BPW_RANGE_MASK(3, 16);
	host->max_speed_hz = rate / 2;
	host->min_speed_hz = DIV_ROUND_UP(rate, 2 * 127);
	host->use_gpio_descriptors = true;
	host->setup = dcx_spi_setup;
	host->transfer_one = dcx_spi_transfer_one;

	return devm_spi_register_controller(dev, host);
}

static const struct of_device_id dcx_spi_of_match[] = {
	{ .compatible = "dspg,spi-dcx" },
	{ }
};
MODULE_DEVICE_TABLE(of, dcx_spi_of_match);

static struct platform_driver dcx_spi_driver = {
	.probe = dcx_spi_probe,
	.driver = {
		.name = "spi-dspg-dcx",
		.of_match_table = dcx_spi_of_match,
	},
};
module_platform_driver(dcx_spi_driver);

MODULE_DESCRIPTION("DSP Group DCX SPI controller driver");
MODULE_LICENSE("GPL");
