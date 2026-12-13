// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 clock management unit: peripheral clock gates, the slow
 * clock, peripheral resets, and system restart.
 */

#include <linux/bits.h>
#include <linux/clk-provider.h>
#include <linux/delay.h>
#include <linux/io.h>
#include <linux/of.h>
#include <linux/of_address.h>
#include <linux/reboot.h>
#include <linux/reset-controller.h>
#include <linux/slab.h>
#include <linux/spinlock.h>

#include <dt-bindings/clock/dspg,dvf99-cmu.h>

#define CMU_CLKSWCNTRL		0x1c
#define CMU_SWSYSRST		0x40
#define CMU_RSTSR		0x48
#define CMU_SWCHWRST(n)		(0x50 + 4 * (n))
#define CMU_SWCLKENR(n)		(0x58 + 4 * (n))

#define CMU_RSTSR_DECT		BIT(1)
#define CMU_RSTSR_25MHZ		BIT(2)
#define CMU_RSTSR_SW_MASK	0x38
#define CMU_SWSYSRST_KEY1	0x7496398b
#define CMU_SWSYSRST_KEY2	0xb5c9c674

#define DVF99_NR_LINES		64
#define DVF99_NR_CLKS		(DVF99_CLK_SLOW + 1)

#define DVF99_DECT_HZ		13824000

struct dvf99_cmu {
	void __iomem *base;
	spinlock_t lock;
	struct reset_controller_dev rcdev;
	struct clk_hw_onecell_data *clks;
};

struct dvf99_gate {
	struct clk_hw hw;
	struct dvf99_cmu *cmu;
	unsigned int id;
};

#define to_dvf99_gate(_hw) container_of(_hw, struct dvf99_gate, hw)

struct dvf99_gate_desc {
	unsigned int id;
	const char *name;
	unsigned long flags;
};

static const struct dvf99_gate_desc dvf99_gates[] = {
	{ DVF99_CLK_GDMAC, "gdmac" },
	{ DVF99_CLK_CSS_ARM, "css_arm" },
	{ DVF99_CLK_RTC, "rtc" },
	{ DVF99_CLK_ETHMAC, "ethmac" },
	{ DVF99_CLK_SECURE, "secure" },
	{ DVF99_CLK_ETH_RMII, "eth_rmii" },
	{ DVF99_CLK_UART1, "uart1" },
	{ DVF99_CLK_UART2, "uart2" },
	{ DVF99_CLK_CSS_DRT, "css_drt" },
	{ DVF99_CLK_TDM1, "tdm1" },
	{ DVF99_CLK_TDM2, "tdm2" },
	{ DVF99_CLK_QSPIC, "qspic" },
	{ DVF99_CLK_ISDN, "isdn" },
	{ DVF99_CLK_SDMMC, "sdmmc" },
	{ DVF99_CLK_NFC, "nfc" },
	{ DVF99_CLK_USB20_MAC, "usb20_mac" },
	{ DVF99_CLK_USB20_PHY, "usb20_phy" },
	{ DVF99_CLK_DCLASS, "dclass" },
	{ DVF99_CLK_CIU, "ciu" },
	{ DVF99_CLK_PMU, "pmu" },
	{ DVF99_CLK_LCDC, "lcdc" },
	{ DVF99_CLK_SEC, "sec" },
	{ DVF99_CLK_CSS, "css" },
	{ DVF99_CLK_GPU, "gpu" },
	{ DVF99_CLK_RFAPU, "rfapu" },
	{ DVF99_CLK_APU, "apu" },
	{ DVF99_CLK_ETM, "etm" },
	{ DVF99_CLK_REFOUT, "refout" },
	{ DVF99_CLK_CSS_ADPCM, "css_adpcm" },
	{ DVF99_CLK_BMP, "bmp" },
	{ DVF99_CLK_CSS_ETM, "css_etm" },
	{ DVF99_CLK_TIMER1, "timer1" },
	{ DVF99_CLK_TIMER2, "timer2" },
	{ DVF99_CLK_TIMER3, "timer3" },
	{ DVF99_CLK_TIMER4, "timer4" },
	{ DVF99_CLK_I2C1, "i2c1" },
	{ DVF99_CLK_I2C2, "i2c2" },
	{ DVF99_CLK_SPI1, "spi1" },
	{ DVF99_CLK_SPI2, "spi2" },
	{ DVF99_CLK_USB11, "usb11" },
	{ DVF99_CLK_MPMC, "mpmc", CLK_IS_CRITICAL },
	{ DVF99_CLK_CLKOUTDIV, "clkoutdiv" },
	{ DVF99_CLK_DRAMCTRL, "dramctrl", CLK_IS_CRITICAL },
	{ DVF99_CLK_CSS_TIMER1, "css_timer1" },
	{ DVF99_CLK_CSS_TIMER2, "css_timer2" },
	{ DVF99_CLK_CSS_GDMAC, "css_gdmac" },
	{ DVF99_CLK_ETH_REF, "eth_ref" },
	{ DVF99_CLK_ETH_INT, "eth_int" },
	{ DVF99_CLK_CORESIGHT, "coresight" },
};

/* The enable registers can drop a write, so repeat until it reads back. */
static void dvf99_cmu_update(struct dvf99_cmu *cmu, void __iomem *reg,
			     u32 mask, bool set)
{
	unsigned int tries = 100;
	unsigned long flags;
	u32 val, want;

	spin_lock_irqsave(&cmu->lock, flags);
	val = readl(reg);
	want = set ? val | mask : val & ~mask;
	do {
		writel(want, reg);
		val = readl(reg);
	} while ((val & mask) != (want & mask) && --tries);
	spin_unlock_irqrestore(&cmu->lock, flags);
}

static int dvf99_gate_enable(struct clk_hw *hw)
{
	struct dvf99_gate *gate = to_dvf99_gate(hw);

	dvf99_cmu_update(gate->cmu, gate->cmu->base + CMU_SWCLKENR(gate->id / 32),
			 BIT(gate->id % 32), true);
	return 0;
}

static void dvf99_gate_disable(struct clk_hw *hw)
{
	struct dvf99_gate *gate = to_dvf99_gate(hw);

	dvf99_cmu_update(gate->cmu, gate->cmu->base + CMU_SWCLKENR(gate->id / 32),
			 BIT(gate->id % 32), false);
}

static int dvf99_gate_is_enabled(struct clk_hw *hw)
{
	struct dvf99_gate *gate = to_dvf99_gate(hw);

	return !!(readl(gate->cmu->base + CMU_SWCLKENR(gate->id / 32)) &
		  BIT(gate->id % 32));
}

static const struct clk_ops dvf99_gate_ops = {
	.enable = dvf99_gate_enable,
	.disable = dvf99_gate_disable,
	.is_enabled = dvf99_gate_is_enabled,
};

#define to_dvf99_cmu(_rcdev) container_of(_rcdev, struct dvf99_cmu, rcdev)

static int dvf99_reset_assert(struct reset_controller_dev *rcdev,
			      unsigned long id)
{
	struct dvf99_cmu *cmu = to_dvf99_cmu(rcdev);

	dvf99_cmu_update(cmu, cmu->base + CMU_SWCHWRST(id / 32),
			 BIT(id % 32), true);
	return 0;
}

static int dvf99_reset_deassert(struct reset_controller_dev *rcdev,
				unsigned long id)
{
	struct dvf99_cmu *cmu = to_dvf99_cmu(rcdev);

	dvf99_cmu_update(cmu, cmu->base + CMU_SWCHWRST(id / 32),
			 BIT(id % 32), false);
	return 0;
}

static int dvf99_reset_reset(struct reset_controller_dev *rcdev,
			     unsigned long id)
{
	dvf99_reset_assert(rcdev, id);
	udelay(1);
	return dvf99_reset_deassert(rcdev, id);
}

static int dvf99_reset_status(struct reset_controller_dev *rcdev,
			      unsigned long id)
{
	struct dvf99_cmu *cmu = to_dvf99_cmu(rcdev);

	return !!(readl(cmu->base + CMU_SWCHWRST(id / 32)) & BIT(id % 32));
}

static const struct reset_control_ops dvf99_reset_ops = {
	.assert = dvf99_reset_assert,
	.deassert = dvf99_reset_deassert,
	.reset = dvf99_reset_reset,
	.status = dvf99_reset_status,
};

static int dvf99_restart(struct sys_off_data *data)
{
	struct dvf99_cmu *cmu = data->cb_data;

	writel(readl(cmu->base + CMU_RSTSR) | CMU_RSTSR_SW_MASK,
	       cmu->base + CMU_RSTSR);
	writel(CMU_SWSYSRST_KEY1, cmu->base + CMU_SWSYSRST);
	writel(CMU_SWSYSRST_KEY2, cmu->base + CMU_SWSYSRST);
	mdelay(1000);

	return NOTIFY_DONE;
}

static void __init dvf99_cmu_add(struct dvf99_cmu *cmu, struct device_node *np,
				 unsigned int id, const char *name,
				 struct clk_hw *hw)
{
	if (IS_ERR(hw)) {
		pr_err("%pOF: failed to register %s: %ld\n", np, name,
		       PTR_ERR(hw));
		return;
	}
	cmu->clks->hws[id] = hw;
}

/* The reference clock, from the boot straps. */
static unsigned long __init dvf99_main_rate(struct dvf99_cmu *cmu)
{
	u32 rstsr = readl(cmu->base + CMU_RSTSR);

	if (rstsr & CMU_RSTSR_DECT)
		return DVF99_DECT_HZ;
	return rstsr & CMU_RSTSR_25MHZ ? 25000000 : 50000000;
}

static void __init dvf99_register_rates(struct dvf99_cmu *cmu,
					struct device_node *np)
{
	void __iomem *clksw = cmu->base + CMU_CLKSWCNTRL;

	dvf99_cmu_add(cmu, np, DVF99_CLK_MAIN, "mainclk",
		      clk_hw_register_fixed_rate(NULL, "mainclk", NULL, 0,
						 dvf99_main_rate(cmu)));

	/* The watchdog and the RTC count the slow clock. */
	clk_hw_register_divider(NULL, "slowclk_div", "mainclk", 0, clksw, 4, 11,
				CLK_DIVIDER_ROUND_CLOSEST, &cmu->lock);
	dvf99_cmu_add(cmu, np, DVF99_CLK_SLOW, "slowclk",
		      clk_hw_register_gate(NULL, "slowclk", "slowclk_div",
					   CLK_SET_RATE_PARENT |
					   CLK_IGNORE_UNUSED,
					   clksw, 3, 0, &cmu->lock));
}

static void __init dvf99_cmu_init(struct device_node *np)
{
	struct dvf99_gate *gates = NULL;
	const char *parent;
	struct dvf99_cmu *cmu;
	unsigned int i;
	int ret;

	parent = of_clk_get_parent_name(np, 0);
	if (!parent) {
		pr_err("%pOF: missing parent clock\n", np);
		return;
	}

	cmu = kzalloc_obj(*cmu);
	if (!cmu)
		return;

	cmu->clks = kzalloc_flex(*cmu->clks, hws, DVF99_NR_CLKS);
	gates = kzalloc_objs(*gates, ARRAY_SIZE(dvf99_gates));
	if (!cmu->clks || !gates)
		goto err_free;
	cmu->clks->num = DVF99_NR_CLKS;
	for (i = 0; i < DVF99_NR_CLKS; i++)
		cmu->clks->hws[i] = ERR_PTR(-ENOENT);

	spin_lock_init(&cmu->lock);
	cmu->base = of_iomap(np, 0);
	if (!cmu->base) {
		pr_err("%pOF: failed to map registers\n", np);
		goto err_free;
	}

	dvf99_register_rates(cmu, np);

	for (i = 0; i < ARRAY_SIZE(dvf99_gates); i++) {
		const struct dvf99_gate_desc *desc = &dvf99_gates[i];
		struct clk_init_data init = {
			.name = desc->name,
			.ops = &dvf99_gate_ops,
			.parent_names = &parent,
			.num_parents = 1,
			.flags = desc->flags | CLK_IGNORE_UNUSED,
		};
		struct dvf99_gate *gate = &gates[i];

		gate->cmu = cmu;
		gate->id = desc->id;
		gate->hw.init = &init;

		ret = clk_hw_register(NULL, &gate->hw);
		dvf99_cmu_add(cmu, np, desc->id, desc->name,
			      ret ? ERR_PTR(ret) : &gate->hw);
	}

	ret = of_clk_add_hw_provider(np, of_clk_hw_onecell_get, cmu->clks);
	if (ret)
		pr_err("%pOF: failed to add clock provider: %d\n", np, ret);

	cmu->rcdev.ops = &dvf99_reset_ops;
	cmu->rcdev.owner = THIS_MODULE;
	cmu->rcdev.of_node = np;
	cmu->rcdev.nr_resets = DVF99_NR_LINES;
	ret = reset_controller_register(&cmu->rcdev);
	if (ret)
		pr_err("%pOF: failed to register reset controller: %d\n", np,
		       ret);

	register_sys_off_handler(SYS_OFF_MODE_RESTART, SYS_OFF_PRIO_PLATFORM,
				 dvf99_restart, cmu);
	return;

err_free:
	kfree(gates);
	kfree(cmu->clks);
	kfree(cmu);
}
CLK_OF_DECLARE(dvf99_cmu, "dspg,dvf99-cmu", dvf99_cmu_init);
