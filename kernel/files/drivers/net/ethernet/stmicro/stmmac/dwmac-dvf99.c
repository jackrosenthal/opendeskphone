// SPDX-License-Identifier: GPL-2.0-only
/*
 * DWMAC glue for the DSP Group DVF99 Ethernet MAC
 */

#include <linux/bitfield.h>
#include <linux/bits.h>
#include <linux/clk.h>
#include <linux/mfd/syscon.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/phy.h>
#include <linux/platform_device.h>
#include <linux/regmap.h>
#include <linux/stmmac.h>

#include "stmmac_platform.h"

#define SYSCFG_GCR1		0x04
#define SYSCFG_GCR1_PHY_INTF	GENMASK(7, 5)

/* Ethernet pad controls that the vendor's setup clears, for every mode */
#define SYSCFG_ETH_PADS		0x130
#define SYSCFG_ETH_PADS_CLEAR	(GENMASK(19, 18) | GENMASK(7, 6) | GENMASK(4, 2))

#define DVF99_RMII_REF_HZ	50000000
#define DVF99_RGMII_REF_HZ	125000000

static int dvf99_dwmac_set_phy_intf_sel(void *bsp_priv, u8 phy_intf_sel)
{
	struct regmap *syscfg = bsp_priv;

	if (phy_intf_sel != PHY_INTF_SEL_RMII &&
	    phy_intf_sel != PHY_INTF_SEL_RGMII)
		return -EINVAL;

	return regmap_update_bits(syscfg, SYSCFG_GCR1, SYSCFG_GCR1_PHY_INTF,
				  FIELD_PREP(SYSCFG_GCR1_PHY_INTF, phy_intf_sel));
}

static int dvf99_dwmac_probe(struct platform_device *pdev)
{
	struct plat_stmmacenet_data *plat_dat;
	struct stmmac_resources stmmac_res;
	struct device *dev = &pdev->dev;
	unsigned long ref_rate;
	struct regmap *syscfg;
	struct clk *clk;
	int ret;

	ret = stmmac_get_platform_resources(pdev, &stmmac_res);
	if (ret)
		return ret;

	plat_dat = devm_stmmac_probe_config_dt(pdev, stmmac_res.mac);
	if (IS_ERR(plat_dat))
		return PTR_ERR(plat_dat);

	syscfg = syscon_regmap_lookup_by_phandle(dev->of_node, "dspg,syscfg");
	if (IS_ERR(syscfg))
		return dev_err_probe(dev, PTR_ERR(syscfg),
				     "failed to get the syscfg regmap\n");

	if (plat_dat->phy_interface == PHY_INTERFACE_MODE_RMII)
		ref_rate = DVF99_RMII_REF_HZ;
	else if (phy_interface_mode_is_rgmii(plat_dat->phy_interface))
		ref_rate = DVF99_RGMII_REF_HZ;
	else
		return dev_err_probe(dev, -EINVAL, "unsupported phy-mode %s\n",
				     phy_modes(plat_dat->phy_interface));

	clk = devm_clk_get_enabled(dev, "ref");
	if (IS_ERR(clk))
		return dev_err_probe(dev, PTR_ERR(clk),
				     "failed to get the reference clock\n");

	ret = clk_set_rate(clk, ref_rate);
	if (ret)
		return dev_err_probe(dev, ret, "failed to set the reference clock\n");
	if (clk_get_rate(clk) != ref_rate)
		return dev_err_probe(dev, -EINVAL,
				     "reference clock is %lu Hz, not %lu Hz\n",
				     clk_get_rate(clk), ref_rate);

	if (plat_dat->phy_interface == PHY_INTERFACE_MODE_RMII) {
		clk = devm_clk_get_enabled(dev, "rmii");
		if (IS_ERR(clk))
			return dev_err_probe(dev, PTR_ERR(clk),
					     "failed to get the RMII clock\n");
	}

	plat_dat->clk_tx_i = devm_clk_get_enabled(dev, "tx");
	if (IS_ERR(plat_dat->clk_tx_i))
		return dev_err_probe(dev, PTR_ERR(plat_dat->clk_tx_i),
				     "failed to get the transmit clock\n");

	ret = regmap_clear_bits(syscfg, SYSCFG_ETH_PADS, SYSCFG_ETH_PADS_CLEAR);
	if (ret)
		return ret;

	/* The MAC has no multicast hash filter; with no bins, stmmac passes
	 * all multicast instead.
	 */
	plat_dat->multicast_filter_bins = 0;

	plat_dat->bsp_priv = syscfg;
	plat_dat->set_phy_intf_sel = dvf99_dwmac_set_phy_intf_sel;
	plat_dat->set_clk_tx_rate = stmmac_set_clk_tx_rate;

	return devm_stmmac_pltfr_probe(pdev, plat_dat, &stmmac_res);
}

static const struct of_device_id dvf99_dwmac_match[] = {
	{ .compatible = "dspg,dvf99-dwmac" },
	{ }
};
MODULE_DEVICE_TABLE(of, dvf99_dwmac_match);

static struct platform_driver dvf99_dwmac_driver = {
	.probe = dvf99_dwmac_probe,
	.driver = {
		.name = "dvf99-dwmac",
		.pm = &stmmac_pltfr_pm_ops,
		.of_match_table = dvf99_dwmac_match,
	},
};
module_platform_driver(dvf99_dwmac_driver);

MODULE_DESCRIPTION("DSP Group DVF99 DWMAC glue layer");
MODULE_LICENSE("GPL");
