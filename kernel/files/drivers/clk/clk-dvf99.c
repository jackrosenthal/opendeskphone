// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 clock management unit: the clock rates, peripheral clock
 * gates, the slow clock, the audio and Ethernet clocks, peripheral resets, and
 * system restart.
 */

#include <linux/bitfield.h>
#include <linux/bits.h>
#include <linux/clk-provider.h>
#include <linux/delay.h>
#include <linux/io.h>
#include <linux/math64.h>
#include <linux/of.h>
#include <linux/of_address.h>
#include <linux/reboot.h>
#include <linux/reset-controller.h>
#include <linux/slab.h>
#include <linux/spinlock.h>

#include <dt-bindings/clock/dspg,dvf99-cmu.h>

#define CMU_PLL1		0x00
#define CMU_PLL2		0x04
#define CMU_PLL3		0x08
#define CMU_CPUCLKCNTRL		0x14
#define CMU_CLKSWCNTRL		0x1c
#define CMU_CLKDIVCNTRL1	0x20
#define CMU_CLKDIVCNTRL2	0x24
#define CMU_CLKDIVCNTRL3	0x28
#define CMU_CLKDIVCNTRL5	0x30
#define CMU_SWSYSRST		0x40
#define CMU_RSTSR		0x48
#define CMU_SWCHWRST(n)		(0x50 + 4 * (n))
#define CMU_SWCLKENR(n)		(0x58 + 4 * (n))

#define CMU_PLL_R		GENMASK(4, 0)
#define CMU_PLL_F		GENMASK(11, 5)
#define CMU_PLL_OD		GENMASK(13, 12)
#define CMU_PLL_BYPASS		BIT(16)
#define CMU_PLL1_SRC		GENMASK(20, 19)
#define CMU_CPUCLK_ALT_SRC	GENMASK(15, 14)
#define CMU_CPUCLK_AUD_SRC	GENMASK(17, 16)
#define CMU_CLKSW_SYS_PLL1	BIT(1)
#define CMU_CLKSW_AUD_SHIFT	2
#define CMU_CLKSW_APU_SHIFT	16
#define CMU_RSTSR_DECT		BIT(1)
#define CMU_RSTSR_25MHZ		BIT(2)
#define CMU_RSTSR_SW_MASK	0x38
#define CMU_SWSYSRST_KEY1	0x7496398b
#define CMU_SWSYSRST_KEY2	0xb5c9c674

#define DVF99_NR_LINES		64
#define DVF99_NR_CLKS		(DVF99_CLK_ETH_MAC_RX + 1)

#define DVF99_DECT_HZ		13824000
#define DVF99_OSC_12M_HZ	12000000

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
	const char *parent;
};

static const struct dvf99_gate_desc dvf99_gates[] = {
	{ DVF99_CLK_GDMAC, "gdmac" },
	{ DVF99_CLK_CSS_ARM, "css_arm" },
	{ DVF99_CLK_RTC, "rtc" },
	{ DVF99_CLK_ETHMAC, "ethmac" },
	{ DVF99_CLK_SECURE, "secure" },
	{ DVF99_CLK_ETH_RMII, "eth_rmii", 0, "eth_int_src" },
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
	{ DVF99_CLK_CIU, "ciu" },
	{ DVF99_CLK_PMU, "pmu" },
	{ DVF99_CLK_LCDC, "lcdc" },
	{ DVF99_CLK_SEC, "sec" },
	{ DVF99_CLK_CSS, "css" },
	{ DVF99_CLK_GPU, "gpu" },
	{ DVF99_CLK_RFAPU, "rfapu" },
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
	{ DVF99_CLK_USB11, "usb11" },
	{ DVF99_CLK_MPMC, "mpmc", CLK_IS_CRITICAL },
	{ DVF99_CLK_CLKOUTDIV, "clkoutdiv" },
	{ DVF99_CLK_DRAMCTRL, "dramctrl", CLK_IS_CRITICAL },
	{ DVF99_CLK_CSS_TIMER1, "css_timer1" },
	{ DVF99_CLK_CSS_TIMER2, "css_timer2" },
	{ DVF99_CLK_CSS_GDMAC, "css_gdmac" },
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

/*
 * The PLLs, the system clock, and the audio source clock keep the rates the
 * boot loader set.
 */
struct dvf99_fixed {
	struct clk_hw hw;
	struct dvf99_cmu *cmu;
	/* The PLL's control register */
	u8 reg;
};

#define to_dvf99_fixed(_hw) container_of(_hw, struct dvf99_fixed, hw)

static unsigned long dvf99_pll_rate(u32 ctl, unsigned long in)
{
	u64 rate;

	if (ctl & CMU_PLL_BYPASS)
		return in;

	rate = div_u64((u64)in * (FIELD_GET(CMU_PLL_F, ctl) + 1),
		       FIELD_GET(CMU_PLL_R, ctl) + 1);
	return rate >> FIELD_GET(CMU_PLL_OD, ctl);
}

static unsigned long dvf99_source_rate(u32 sel, unsigned long main)
{
	switch (sel) {
	case 1:
		return DVF99_DECT_HZ;
	case 2:
		return DVF99_OSC_12M_HZ;
	default:
		return main;
	}
}

static unsigned long dvf99_pll_recalc_rate(struct clk_hw *hw,
					   unsigned long parent_rate)
{
	struct dvf99_fixed *clk = to_dvf99_fixed(hw);

	return dvf99_pll_rate(readl(clk->cmu->base + clk->reg), parent_rate);
}

static const struct clk_ops dvf99_pll_ops = {
	.recalc_rate = dvf99_pll_recalc_rate,
};

static unsigned long dvf99_audsrc_recalc_rate(struct clk_hw *hw,
					      unsigned long parent_rate)
{
	struct dvf99_cmu *cmu = to_dvf99_fixed(hw)->cmu;

	return dvf99_source_rate(FIELD_GET(CMU_CPUCLK_AUD_SRC,
			readl(cmu->base + CMU_CPUCLKCNTRL)), parent_rate);
}

static const struct clk_ops dvf99_audsrc_ops = {
	.recalc_rate = dvf99_audsrc_recalc_rate,
};

static unsigned long dvf99_sysclk_recalc_rate(struct clk_hw *hw,
					      unsigned long parent_rate)
{
	struct dvf99_cmu *cmu = to_dvf99_fixed(hw)->cmu;
	u32 pll1;

	if (!(readl(cmu->base + CMU_CLKSWCNTRL) & CMU_CLKSW_SYS_PLL1))
		return dvf99_source_rate(FIELD_GET(CMU_CPUCLK_ALT_SRC,
				readl(cmu->base + CMU_CPUCLKCNTRL)), parent_rate);

	pll1 = readl(cmu->base + CMU_PLL1);
	return dvf99_pll_rate(pll1, dvf99_source_rate(FIELD_GET(CMU_PLL1_SRC, pll1),
						      parent_rate));
}

static const struct clk_ops dvf99_sysclk_ops = {
	.recalc_rate = dvf99_sysclk_recalc_rate,
};

static struct clk_hw * __init dvf99_register_fixed(struct dvf99_cmu *cmu,
						   const char *name,
						   const char *parent,
						   const struct clk_ops *ops,
						   u8 reg)
{
	struct clk_init_data init = {
		.name = name,
		.ops = ops,
		.parent_names = &parent,
		.num_parents = 1,
	};
	struct dvf99_fixed *clk;
	int ret;

	clk = kzalloc_obj(*clk);
	if (!clk)
		return ERR_PTR(-ENOMEM);

	clk->cmu = cmu;
	clk->reg = reg;
	clk->hw.init = &init;
	ret = clk_hw_register(NULL, &clk->hw);
	if (ret) {
		kfree(clk);
		return ERR_PTR(ret);
	}
	return &clk->hw;
}

/* A divider behind an SWCLKENR gate, after an optional CLKSWCNTRL mux */
static struct clk_hw * __init
dvf99_register_div_gate(struct dvf99_cmu *cmu, unsigned int id,
			const char *name, const char * const *parents,
			int num_parents, int mux_shift, u8 div_reg,
			u8 div_shift, u8 div_width, u8 div_flags)
{
	struct clk_mux *mux = NULL;
	struct clk_divider *div;
	struct dvf99_gate *gate;
	struct clk_hw *hw;

	div = kzalloc_obj(*div);
	gate = kzalloc_obj(*gate);
	if (mux_shift >= 0)
		mux = kzalloc_obj(*mux);
	if (!div || !gate || (mux_shift >= 0 && !mux)) {
		hw = ERR_PTR(-ENOMEM);
		goto err_free;
	}

	if (mux) {
		mux->reg = cmu->base + CMU_CLKSWCNTRL;
		mux->shift = mux_shift;
		mux->mask = 1;
		mux->lock = &cmu->lock;
	}
	div->reg = cmu->base + div_reg;
	div->shift = div_shift;
	div->width = div_width;
	div->flags = div_flags;
	div->lock = &cmu->lock;
	gate->cmu = cmu;
	gate->id = id;

	hw = clk_hw_register_composite(NULL, name, parents, num_parents,
				       mux ? &mux->hw : NULL, &clk_mux_ops,
				       &div->hw, &clk_divider_ops,
				       &gate->hw, &dvf99_gate_ops,
				       CLK_IGNORE_UNUSED);
	if (!IS_ERR(hw))
		return hw;

err_free:
	kfree(mux);
	kfree(gate);
	kfree(div);
	return hw;
}

static const char * const dvf99_eth_ref_parents[] = { "sysclk", "pll2" };
static const char * const dvf99_eth_int_parents[] = { "eth_int_src" };
static const char * const dvf99_eth_int_src_parents[] = { "eth_ref", "eth_txc" };
static const char * const dvf99_aud_parents[] = { "audsrcclk", "pll3" };
static const char * const dvf99_apu_parents[] = { "audclkdiv16", "audclk" };
static const char * const dvf99_dclass_parents[] = { "audclk" };
static const char * const dvf99_spi2_parents[] = { "sysclk" };

/*
 * The TX clock pad's source can also be "eth_int", which would make a loop
 * through "eth_int_src", so that choice is left out.
 */
static const char * const dvf99_eth_txc_src_parents[] = {
	"eth_ref", "eth_ref_ph1", "eth_ref_ph2",
};
static const u32 dvf99_eth_txc_src_table[] = { 0, 2, 3 };

static const char * const dvf99_eth_txc_parents[] = { "eth_txc_src", "eth_txc_in" };
static const char * const dvf99_eth_rxc_parents[] = { "eth_int", "eth_rxc_in" };
static const char * const dvf99_eth_mac_tx_parents[] = { "eth_txc", "eth_int" };
static const char * const dvf99_eth_mac_rx_parents[] = { "eth_rxc", "eth_int" };

struct dvf99_mux_desc {
	unsigned int id;
	const char *name;
	const char * const *parents;
	u8 num_parents;
	u8 reg;
	u8 shift;
	u8 mask;
	const u32 *table;
	unsigned long flags;
};

static const struct dvf99_mux_desc dvf99_muxes[] = {
	{ DVF99_CLK_ETH_INT_SRC, "eth_int_src", dvf99_eth_int_src_parents,
	  ARRAY_SIZE(dvf99_eth_int_src_parents), CMU_CLKDIVCNTRL1, 23, 1 },
	{ DVF99_CLK_ETH_TXC_SRC, "eth_txc_src", dvf99_eth_txc_src_parents,
	  ARRAY_SIZE(dvf99_eth_txc_src_parents), CMU_CLKSWCNTRL, 30, 3,
	  dvf99_eth_txc_src_table },
	{ DVF99_CLK_ETH_TXC, "eth_txc", dvf99_eth_txc_parents,
	  ARRAY_SIZE(dvf99_eth_txc_parents), CMU_CLKSWCNTRL, 29, 1 },
	{ DVF99_CLK_ETH_RXC, "eth_rxc", dvf99_eth_rxc_parents,
	  ARRAY_SIZE(dvf99_eth_rxc_parents), CMU_CLKSWCNTRL, 28, 1 },
	{ DVF99_CLK_ETH_MAC_TX, "eth_mac_tx", dvf99_eth_mac_tx_parents,
	  ARRAY_SIZE(dvf99_eth_mac_tx_parents), CMU_CLKSWCNTRL, 23, 1, NULL,
	  CLK_SET_RATE_PARENT },
	{ DVF99_CLK_ETH_MAC_RX, "eth_mac_rx", dvf99_eth_mac_rx_parents,
	  ARRAY_SIZE(dvf99_eth_mac_rx_parents), CMU_CLKSWCNTRL, 24, 1, NULL,
	  CLK_SET_RATE_PARENT },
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
	struct clk_hw *hw;
	unsigned int i;

	dvf99_cmu_add(cmu, np, DVF99_CLK_MAIN, "mainclk",
		      clk_hw_register_fixed_rate(NULL, "mainclk", NULL, 0,
						 dvf99_main_rate(cmu)));
	dvf99_cmu_add(cmu, np, DVF99_CLK_SYS, "sysclk",
		      dvf99_register_fixed(cmu, "sysclk", "mainclk",
					   &dvf99_sysclk_ops, 0));
	dvf99_cmu_add(cmu, np, DVF99_CLK_PLL2, "pll2",
		      dvf99_register_fixed(cmu, "pll2", "mainclk",
					   &dvf99_pll_ops, CMU_PLL2));

	dvf99_register_fixed(cmu, "audsrcclk", "mainclk", &dvf99_audsrc_ops, 0);
	dvf99_register_fixed(cmu, "pll3", "audsrcclk", &dvf99_pll_ops, CMU_PLL3);
	clk_hw_register_mux(NULL, "audclk", dvf99_aud_parents,
			    ARRAY_SIZE(dvf99_aud_parents), 0, clksw,
			    CMU_CLKSW_AUD_SHIFT, 1, CLK_MUX_READ_ONLY,
			    &cmu->lock);
	clk_hw_register_fixed_factor(NULL, "audclkdiv16", "audclk", 0, 1, 16);
	/* No divider of PLL3 gives the audio rates exactly; take the nearest. */
	dvf99_cmu_add(cmu, np, DVF99_CLK_APU, "apu",
		      dvf99_register_div_gate(cmu, DVF99_CLK_APU, "apu",
					      dvf99_apu_parents,
					      ARRAY_SIZE(dvf99_apu_parents),
					      CMU_CLKSW_APU_SHIFT,
					      CMU_CLKDIVCNTRL5, 24, 8,
					      CLK_DIVIDER_ROUND_CLOSEST));
	dvf99_cmu_add(cmu, np, DVF99_CLK_DCLASS, "dclass",
		      dvf99_register_div_gate(cmu, DVF99_CLK_DCLASS, "dclass",
					      dvf99_dclass_parents, 1, -1,
					      CMU_CLKDIVCNTRL3, 16, 10,
					      CLK_DIVIDER_ROUND_CLOSEST));
	/*
	 * Bits 25:24 belong to both this divider and the D-class divider in
	 * the vendor's description; a divider with them clear suits both.
	 */
	dvf99_cmu_add(cmu, np, DVF99_CLK_SPI2, "spi2",
		      dvf99_register_div_gate(cmu, DVF99_CLK_SPI2, "spi2",
					      dvf99_spi2_parents, 1, -1,
					      CMU_CLKDIVCNTRL3, 24, 8, 0));

	/* The watchdog and the RTC count the slow clock. */
	clk_hw_register_divider(NULL, "slowclk_div", "mainclk", 0, clksw, 4, 11,
				CLK_DIVIDER_ROUND_CLOSEST, &cmu->lock);
	dvf99_cmu_add(cmu, np, DVF99_CLK_SLOW, "slowclk",
		      clk_hw_register_gate(NULL, "slowclk", "slowclk_div",
					   CLK_SET_RATE_PARENT |
					   CLK_IGNORE_UNUSED,
					   clksw, 3, 0, &cmu->lock));

	/* Clocks that come in on the pads, at rates the other end sets */
	dvf99_cmu_add(cmu, np, DVF99_CLK_ETH_TXC_IN, "eth_txc_in",
		      clk_hw_register_fixed_rate(NULL, "eth_txc_in", NULL, 0, 0));
	dvf99_cmu_add(cmu, np, DVF99_CLK_ETH_RXC_IN, "eth_rxc_in",
		      clk_hw_register_fixed_rate(NULL, "eth_rxc_in", NULL, 0, 0));

	dvf99_cmu_add(cmu, np, DVF99_CLK_ETH_REF, "eth_ref",
		      dvf99_register_div_gate(cmu, DVF99_CLK_ETH_REF, "eth_ref",
					      dvf99_eth_ref_parents,
					      ARRAY_SIZE(dvf99_eth_ref_parents),
					      25, CMU_CLKDIVCNTRL2, 20, 8, 0));
	dvf99_cmu_add(cmu, np, DVF99_CLK_ETH_INT, "eth_int",
		      dvf99_register_div_gate(cmu, DVF99_CLK_ETH_INT, "eth_int",
					      dvf99_eth_int_parents, 1, -1,
					      CMU_CLKDIVCNTRL2, 0, 6, 0));

	/* Delayed by one and by half a period of PLL2 */
	dvf99_cmu_add(cmu, np, DVF99_CLK_ETH_REF_PH1, "eth_ref_ph1",
		      clk_hw_register_fixed_factor(NULL, "eth_ref_ph1", "eth_ref",
						   CLK_SET_RATE_PARENT, 1, 1));
	dvf99_cmu_add(cmu, np, DVF99_CLK_ETH_REF_PH2, "eth_ref_ph2",
		      clk_hw_register_fixed_factor(NULL, "eth_ref_ph2", "eth_ref",
						   CLK_SET_RATE_PARENT, 1, 1));

	for (i = 0; i < ARRAY_SIZE(dvf99_muxes); i++) {
		const struct dvf99_mux_desc *desc = &dvf99_muxes[i];

		hw = clk_hw_register_mux_table(NULL, desc->name, desc->parents,
					       desc->num_parents,
					       desc->flags |
					       CLK_SET_RATE_NO_REPARENT,
					       cmu->base + desc->reg,
					       desc->shift, desc->mask, 0,
					       desc->table, &cmu->lock);
		dvf99_cmu_add(cmu, np, desc->id, desc->name, hw);
	}
}

static void __init dvf99_cmu_init(struct device_node *np)
{
	struct dvf99_gate *gates = NULL;
	struct dvf99_cmu *cmu;
	const char *hclk;
	unsigned int i;
	int ret;

	hclk = of_clk_get_parent_name(np, 0);
	if (!hclk) {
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
		const char *parent = desc->parent ?: hclk;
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
