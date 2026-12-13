// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF9A analog companion of the DVF99 SoC
 *
 * The SoC reaches the DVF9A through the DAIF controller.  DVF9A registers
 * 0x00-0x3f have mirrors in the DAIF that read directly and forward writes,
 * registers 0x40-0x7f go through the indirect read (RAPU) and write (WAPU)
 * ports, and 16-bit registers, numbered here from 0x80 in steps of two, go
 * through an index and data window in registers 0x41-0x46.
 */

#include <linux/bitfield.h>
#include <linux/bits.h>
#include <linux/clk.h>
#include <linux/delay.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/iopoll.h>
#include <linux/mfd/core.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/regmap.h>
#include <linux/reset.h>

#define DAIF_MIRROR(r)		((r) * 4)
#define DAIF_RAPU		0xa4
#define DAIF_RAPU_VALID		BIT(15)
#define DAIF_PORT_ADDR		GENMASK(14, 8)
#define DAIF_PORT_DATA		GENMASK(7, 0)
#define DAIF_WAPU		0x100
#define DAIF_CTRL		0x1d4
#define DAIF_CTRL_MIRROR_LOAD	2
#define DAIF_WAPU_BUSY		0x1d8
#define DAIF_PENDING(r)		(0x1dc + 4 * ((r) / 16))

#define DAIF_TIMEOUT_US		100000

#define DVF9A_VERSION		0x00
#define DVF9A_IRQ_EN2		0x1f
#define DVF9A_DCIN_CTRL		0x20
#define DVF9A_RAPU_PORT		0x29
#define DVF9A_NUM_MIRRORS	0x40
#define DVF9A_EXT_WR_LO		0x41
#define DVF9A_EXT_WR_HI		0x42
#define DVF9A_EXT_WR_IDX	0x43
#define DVF9A_EXT_RD_IDX	0x44
#define DVF9A_EXT_RD_LO		0x45
#define DVF9A_EXT_RD_HI		0x46
#define DVF9A_IRQ_EN0		0x62
#define DVF9A_IRQ_EN1		0x64
#define DVF9A_IRQ_ACK0		0x67
#define DVF9A_IRQ_STAT1		0x68
#define DVF9A_IRQ_STAT0		0x6c
#define DVF9A_EXT_BASE		0x80
#define DVF9A_EXT_IDX(r)	(((r) - DVF9A_EXT_BASE) / 2)

/* Mirrored registers whose mirror goes stale; read them through the RAPU. */
#define DVF9A_UNMIRRORED	(BIT_ULL(7) | BIT_ULL(23) | BIT_ULL(26) | \
				 BIT_ULL(29) | BIT_ULL(52) | BIT_ULL(53) | \
				 BIT_ULL(55))

#define DVF9A_NUM_IRQS		13

struct dvf9a_variant {
	unsigned int max_register;
	u32 holes[6];
};

struct dvf9a {
	void __iomem *base;
	const struct dvf9a_variant *variant;
	struct regmap *regmap;
	struct regmap_irq_chip irq_chip;
};

static const struct dvf9a_variant dvf9a_v2 = {
	.max_register = 0xa0,
	.holes = { 0x08003200, 0xfff42200, 0x04010001, 0xfff98200,
		   0x00000000, 0xfffffff0 },
};

static const struct dvf9a_variant dvf9a_v10 = {
	.max_register = 0xac,
	.holes = { 0x58003200, 0xff002a38, 0xf8040001, 0xff818200,
		   0x330fffc3, 0xffffc300 },
};

static u16 dvf9a_rapu_poll(struct dvf9a *d, unsigned int reg)
{
	u16 v = readw(d->base + DAIF_RAPU);

	/* A stale result for another address needs the request again. */
	if ((v & DAIF_RAPU_VALID) && FIELD_GET(DAIF_PORT_ADDR, v) != reg)
		writew(reg, d->base + DAIF_RAPU);

	return v;
}

static int dvf9a_rapu_read(struct dvf9a *d, unsigned int reg,
			   unsigned int *val)
{
	u16 v;
	int ret;

	writew(reg, d->base + DAIF_RAPU);
	ret = read_poll_timeout(dvf9a_rapu_poll, v,
				(v & DAIF_RAPU_VALID) &&
				FIELD_GET(DAIF_PORT_ADDR, v) == reg,
				0, DAIF_TIMEOUT_US, false, d, reg);
	if (ret)
		return ret;

	*val = FIELD_GET(DAIF_PORT_DATA, v);
	return 0;
}

static int dvf9a_wapu_write(struct dvf9a *d, unsigned int reg,
			    unsigned int val)
{
	u16 v;

	writew(FIELD_PREP(DAIF_PORT_ADDR, reg) | FIELD_PREP(DAIF_PORT_DATA, val),
	       d->base + DAIF_WAPU);
	return readw_poll_timeout(d->base + DAIF_WAPU_BUSY, v, !v, 0,
				  DAIF_TIMEOUT_US);
}

static int dvf9a_mirror_write(struct dvf9a *d, unsigned int reg,
			      unsigned int val)
{
	void __iomem *pending = d->base + DAIF_PENDING(reg);
	u16 bit = BIT(reg % 16);
	u16 v;
	int ret;

	ret = readw_poll_timeout(pending, v, !(v & bit), 0, DAIF_TIMEOUT_US);
	if (ret)
		return ret;

	writew(val, d->base + DAIF_MIRROR(reg));
	return readw_poll_timeout(pending, v, !(v & bit), 0, DAIF_TIMEOUT_US);
}

static int dvf9a_reg_read(void *ctx, unsigned int reg, unsigned int *val)
{
	struct dvf9a *d = ctx;
	unsigned int hi, lo;
	int ret;

	if (reg < DVF9A_NUM_MIRRORS && !(DVF9A_UNMIRRORED & BIT_ULL(reg))) {
		*val = readw(d->base + DAIF_MIRROR(reg));
		return 0;
	}

	if (reg < DVF9A_EXT_BASE)
		return dvf9a_rapu_read(d, reg, val);

	ret = dvf9a_wapu_write(d, DVF9A_EXT_RD_IDX, DVF9A_EXT_IDX(reg));
	if (ret)
		return ret;
	ret = dvf9a_rapu_read(d, DVF9A_EXT_RD_HI, &hi);
	if (ret)
		return ret;
	fsleep(20);
	ret = dvf9a_rapu_read(d, DVF9A_EXT_RD_LO, &lo);
	if (ret)
		return ret;

	*val = hi << 8 | lo;
	return 0;
}

static int dvf9a_reg_write(void *ctx, unsigned int reg, unsigned int val)
{
	struct dvf9a *d = ctx;
	int ret;

	if (reg < DVF9A_NUM_MIRRORS)
		return dvf9a_mirror_write(d, reg, val);

	if (reg < DVF9A_EXT_BASE)
		return dvf9a_wapu_write(d, reg, val);

	ret = dvf9a_wapu_write(d, DVF9A_EXT_WR_HI, val >> 8);
	if (ret)
		return ret;
	ret = dvf9a_wapu_write(d, DVF9A_EXT_WR_LO, val & 0xff);
	if (ret)
		return ret;
	return dvf9a_wapu_write(d, DVF9A_EXT_WR_IDX, DVF9A_EXT_IDX(reg));
}

static bool dvf9a_accessible_reg(struct device *dev, unsigned int reg)
{
	struct dvf9a *d = dev_get_drvdata(dev);

	if (reg >= DVF9A_EXT_BASE && reg % 2)
		return false;

	return !(d->variant->holes[reg / 32] & BIT(reg % 32));
}

static const struct regmap_config dvf9a_regmap_config = {
	.reg_bits = 8,
	.val_bits = 16,
	.reg_read = dvf9a_reg_read,
	.reg_write = dvf9a_reg_write,
	.readable_reg = dvf9a_accessible_reg,
	.writeable_reg = dvf9a_accessible_reg,
};

/* Copy every mirrored register from the DVF9A into the DAIF. */
static int dvf9a_load_mirrors(struct dvf9a *d)
{
	unsigned int reg, val;
	int ret = 0;

	writew(DAIF_CTRL_MIRROR_LOAD, d->base + DAIF_CTRL);
	for (reg = 0; reg < DVF9A_NUM_MIRRORS; reg++) {
		if (reg == DVF9A_RAPU_PORT)
			continue;
		ret = dvf9a_rapu_read(d, reg, &val);
		if (ret)
			break;
		fsleep(20);
		writew(val, d->base + DAIF_MIRROR(reg));
	}
	writew(0, d->base + DAIF_CTRL);

	return ret;
}

static int dvf9a_init_daif(struct device *dev, struct dvf9a *d)
{
	struct reset_control *rst;
	int ret;

	rst = devm_reset_control_get_optional_exclusive(dev, NULL);
	if (IS_ERR(rst))
		return PTR_ERR(rst);

	ret = reset_control_deassert(rst);
	if (ret)
		return ret;

	ret = dvf9a_load_mirrors(d);
	if (!ret || !rst)
		return ret;

	dev_warn(dev, "DAIF does not respond, resetting\n");
	reset_control_assert(rst);
	usleep_range(2000, 3000);
	reset_control_deassert(rst);
	usleep_range(2000, 3000);

	return dvf9a_load_mirrors(d);
}

/* Bit in DVF9A_IRQ_EN2 that each interrupt needs as well, or -1 */
static const s8 dvf9a_irq_en2_bit[DVF9A_NUM_IRQS] = {
	0, 1, 2, 3, 4, -1, 6, -1, -1, -1, -1, 7, -1,
};

static const struct regmap_irq dvf9a_irqs[DVF9A_NUM_IRQS] = {
	REGMAP_IRQ_REG_LINE(0, 7),
	REGMAP_IRQ_REG_LINE(1, 7),
	REGMAP_IRQ_REG_LINE(2, 7),
	REGMAP_IRQ_REG_LINE(3, 7),
	REGMAP_IRQ_REG_LINE(4, 7),
	REGMAP_IRQ_REG_LINE(5, 7),
	REGMAP_IRQ_REG_LINE(6, 7),
	REGMAP_IRQ_REG_LINE(7, 7),
	REGMAP_IRQ_REG_LINE(8, 7),
	REGMAP_IRQ_REG_LINE(9, 7),
	REGMAP_IRQ_REG_LINE(10, 7),
	REGMAP_IRQ_REG_LINE(11, 7),
	REGMAP_IRQ_REG_LINE(12, 7),
};

static unsigned int dvf9a_get_irq_reg(struct regmap_irq_chip_data *data,
				      unsigned int base, int index)
{
	if (!index)
		return base;

	switch (base) {
	case DVF9A_IRQ_STAT0:
	case DVF9A_IRQ_ACK0:
		return DVF9A_IRQ_STAT1;
	case DVF9A_IRQ_EN0:
		return DVF9A_IRQ_EN1;
	default:
		return base;
	}
}

static int dvf9a_irq_mask_sync(int index, unsigned int mask_buf_def,
			       unsigned int mask_buf, void *irq_drv_data)
{
	struct dvf9a *d = irq_drv_data;
	unsigned int unmasked = mask_buf_def & ~mask_buf;
	unsigned int en2_mask = 0, en2 = 0;
	int i, ret;

	ret = regmap_update_bits(d->regmap, index ? DVF9A_IRQ_EN1 : DVF9A_IRQ_EN0,
				 mask_buf_def, unmasked);
	if (ret)
		return ret;

	for (i = 0; i < DVF9A_NUM_IRQS; i++) {
		if (dvf9a_irqs[i].reg_offset != index || dvf9a_irq_en2_bit[i] < 0)
			continue;
		en2_mask |= BIT(dvf9a_irq_en2_bit[i]);
		if (unmasked & dvf9a_irqs[i].mask)
			en2 |= BIT(dvf9a_irq_en2_bit[i]);
	}

	return regmap_update_bits(d->regmap, DVF9A_IRQ_EN2, en2_mask, en2);
}

static const struct regmap_irq_chip dvf9a_irq_chip = {
	.name = "dvf9a",
	.status_base = DVF9A_IRQ_STAT0,
	.ack_base = DVF9A_IRQ_ACK0,
	.num_regs = 2,
	.irqs = dvf9a_irqs,
	.num_irqs = ARRAY_SIZE(dvf9a_irqs),
	.handle_mask_sync = dvf9a_irq_mask_sync,
	.get_irq_reg = dvf9a_get_irq_reg,
};

/* Interrupts off and cleared.  0x63, 0x65, and 0x72 have unknown functions. */
static const struct reg_sequence dvf9a_init_regs[] = {
	{ DVF9A_DCIN_CTRL, 0 },
	{ DVF9A_IRQ_EN0, 0 },
	{ DVF9A_IRQ_EN1, 0 },
	{ DVF9A_IRQ_EN2, 0 },
	{ DVF9A_IRQ_ACK0, 0xff },
	{ DVF9A_IRQ_STAT1, 0xff },
	{ 0x63, 0 },
	{ 0x72, 0 },
	{ 0x65, 0xff },
};

static const struct mfd_cell dvf9a_cells[] = {
	MFD_CELL_OF("dvf9a-backlight", NULL, NULL, 0, 0, "dspg,dvf9a-backlight"),
	MFD_CELL_OF("dvf9a-codec", NULL, NULL, 0, 0, "dspg,dvf9a-codec"),
};

static int dvf9a_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct regmap_config config = dvf9a_regmap_config;
	struct regmap_irq_chip_data *irq_data;
	struct dvf9a *d;
	struct clk *clk;
	unsigned int version;
	int irq, ret;

	d = devm_kzalloc(dev, sizeof(*d), GFP_KERNEL);
	if (!d)
		return -ENOMEM;
	platform_set_drvdata(pdev, d);

	d->base = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(d->base))
		return PTR_ERR(d->base);

	irq = platform_get_irq(pdev, 0);
	if (irq < 0)
		return irq;

	clk = devm_clk_get_enabled(dev, "daif");
	if (IS_ERR(clk))
		return dev_err_probe(dev, PTR_ERR(clk), "no DAIF clock\n");

	clk = devm_clk_get_enabled(dev, "apu");
	if (IS_ERR(clk))
		return dev_err_probe(dev, PTR_ERR(clk), "no APU clock\n");

	ret = dvf9a_init_daif(dev, d);
	if (ret)
		return dev_err_probe(dev, ret, "failed to initialize DAIF\n");

	ret = dvf9a_reg_read(d, DVF9A_VERSION, &version);
	if (ret)
		return ret;
	dev_dbg(dev, "DVF9A version %u\n", version);

	d->variant = version > 0xa0 ? &dvf9a_v10 : &dvf9a_v2;
	config.max_register = d->variant->max_register;
	d->regmap = devm_regmap_init(dev, NULL, d, &config);
	if (IS_ERR(d->regmap))
		return PTR_ERR(d->regmap);

	ret = regmap_multi_reg_write(d->regmap, dvf9a_init_regs,
				     ARRAY_SIZE(dvf9a_init_regs));
	if (ret)
		return ret;

	d->irq_chip = dvf9a_irq_chip;
	d->irq_chip.irq_drv_data = d;
	ret = devm_regmap_add_irq_chip(dev, d->regmap, irq, IRQF_ONESHOT, 0,
				       &d->irq_chip, &irq_data);
	if (ret)
		return dev_err_probe(dev, ret, "failed to add IRQ chip\n");

	return devm_mfd_add_devices(dev, PLATFORM_DEVID_AUTO, dvf9a_cells,
				    ARRAY_SIZE(dvf9a_cells), NULL, 0,
				    regmap_irq_get_domain(irq_data));
}

static const struct of_device_id dvf9a_of_match[] = {
	{ .compatible = "dspg,dvf9a" },
	{ }
};
MODULE_DEVICE_TABLE(of, dvf9a_of_match);

static struct platform_driver dvf9a_driver = {
	.probe = dvf9a_probe,
	.driver = {
		.name = "dvf9a",
		.of_match_table = dvf9a_of_match,
	},
};
module_platform_driver(dvf9a_driver);

MODULE_DESCRIPTION("DSP Group DVF9A analog companion driver");
MODULE_LICENSE("GPL");
