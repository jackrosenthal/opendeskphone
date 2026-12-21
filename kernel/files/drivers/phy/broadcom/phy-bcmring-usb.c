// SPDX-License-Identifier: GPL-2.0-only
/*
 * The USB 2.0 PHY of the Broadcom BCMRING SoCs: two ports, one for each of
 * the two Synopsys host controllers, with the power-down and host mode bits
 * of the chip control block's MiscCtrl register.
 *
 * Written from the stock kernel of the Polycom VVX 401 (Linux 2.6.27.18,
 * bcmring_usb_init and its port operations).
 */

#include <linux/bits.h>
#include <linux/clk.h>
#include <linux/delay.h>
#include <linux/io.h>
#include <linux/iopoll.h>
#include <linux/mfd/syscon.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/phy/phy.h>
#include <linux/platform_device.h>
#include <linux/regmap.h>
#include <linux/regulator/consumer.h>

#define USB_PHY_BERT_STAT2		0x0c
#define USB_PHY_BERT_STAT2_PLL_LOCK	BIT(24)
#define USB_PHY_UTMI_CTRL		0x10
#define USB_PHY_UTMI_CHIRP_DETECT	BIT(19)
#define USB_PHY_UTMI_DISCONNECT(p)	BIT(21 + (p))
#define USB_PHY_UTMI_RESET_N(p)		BIT(26 + (p))
#define USB_PHY_UTMI_CLOCKS		GENMASK(29, 28)
#define USB_PHY_UTMI_AFE_POWER		GENMASK(31, 30)
#define USB_PHY_PLL_CTRL		0x18
#define USB_PHY_PLL_CTRL_RESET_N	BIT(3)
#define USB_PHY_PLL_CTRL_SUSPEND_ON	BIT(10)
#define USB_PHY_MDIO_TX			0x24
#define USB_PHY_MDIO_TX_START		BIT(6)
#define USB_PHY_MDIO_CFG		0x30

/* The stock kernel's MDIO write of PHY register 9, whose meaning is unknown */
#define USB_PHY_MDIO_ADDR		0x2a
#define USB_PHY_MDIO_CFG_VAL		5
#define USB_PHY_MDIO_REG9		(USB_PHY_MDIO_ADDR | 9 << 8 | 0x0200 << 13)

#define USB_PHY_PLL_TIMEOUT_US		10000

#define CHIPC_MISC_CTRL			0x90
#define CHIPC_MISC_USB_POWER_DOWN	BIT(0)
#define CHIPC_MISC_USB1_HOST		BIT(1)

#define USB_PHY_PORTS			2

struct bcmring_usb_phy;

struct bcmring_usb_phy_port {
	struct bcmring_usb_phy *priv;
	struct phy *phy;
	struct regulator *vbus;
	unsigned int index;
};

struct bcmring_usb_phy {
	void __iomem *base;
	struct regmap *chipc;
	struct clk_bulk_data *clks;
	int num_clks;
	struct bcmring_usb_phy_port ports[USB_PHY_PORTS];
	/* Serializes the shared registers and users */
	struct mutex lock;
	unsigned int users;
};

static void bcmring_usb_phy_rmw(struct bcmring_usb_phy *priv, u32 reg,
				u32 clr, u32 set)
{
	writel((readl(priv->base + reg) & ~clr) | set, priv->base + reg);
}

static int bcmring_usb_phy_start(struct bcmring_usb_phy *priv)
{
	u32 val;
	int ret;

	ret = clk_bulk_prepare_enable(priv->num_clks, priv->clks);
	if (ret)
		return ret;

	regmap_clear_bits(priv->chipc, CHIPC_MISC_CTRL, CHIPC_MISC_USB_POWER_DOWN);

	bcmring_usb_phy_rmw(priv, USB_PHY_UTMI_CTRL,
			    USB_PHY_UTMI_RESET_N(0) | USB_PHY_UTMI_RESET_N(1),
			    USB_PHY_UTMI_CLOCKS | USB_PHY_UTMI_AFE_POWER |
			    USB_PHY_UTMI_DISCONNECT(0) | USB_PHY_UTMI_DISCONNECT(1) |
			    USB_PHY_UTMI_CHIRP_DETECT);

	bcmring_usb_phy_rmw(priv, USB_PHY_PLL_CTRL, USB_PHY_PLL_CTRL_RESET_N, 0);
	udelay(1);
	bcmring_usb_phy_rmw(priv, USB_PHY_PLL_CTRL, 0, USB_PHY_PLL_CTRL_RESET_N);
	ret = readl_poll_timeout(priv->base + USB_PHY_BERT_STAT2, val,
				 val & USB_PHY_BERT_STAT2_PLL_LOCK, 10,
				 USB_PHY_PLL_TIMEOUT_US);
	if (ret) {
		regmap_set_bits(priv->chipc, CHIPC_MISC_CTRL,
				CHIPC_MISC_USB_POWER_DOWN);
		clk_bulk_disable_unprepare(priv->num_clks, priv->clks);
		return ret;
	}
	bcmring_usb_phy_rmw(priv, USB_PHY_PLL_CTRL, 0, USB_PHY_PLL_CTRL_SUSPEND_ON);

	writel(USB_PHY_MDIO_ADDR, priv->base + USB_PHY_MDIO_TX);
	writel(USB_PHY_MDIO_CFG_VAL, priv->base + USB_PHY_MDIO_CFG);
	writel(USB_PHY_MDIO_REG9 | USB_PHY_MDIO_TX_START,
	       priv->base + USB_PHY_MDIO_TX);
	udelay(2);
	writel(USB_PHY_MDIO_REG9, priv->base + USB_PHY_MDIO_TX);

	return 0;
}

static int bcmring_usb_phy_init(struct phy *phy)
{
	struct bcmring_usb_phy_port *port = phy_get_drvdata(phy);
	struct bcmring_usb_phy *priv = port->priv;
	int ret = 0;

	guard(mutex)(&priv->lock);
	if (!priv->users)
		ret = bcmring_usb_phy_start(priv);
	if (!ret)
		priv->users++;

	return ret;
}

static int bcmring_usb_phy_exit(struct phy *phy)
{
	struct bcmring_usb_phy_port *port = phy_get_drvdata(phy);
	struct bcmring_usb_phy *priv = port->priv;

	guard(mutex)(&priv->lock);
	if (!--priv->users) {
		regmap_set_bits(priv->chipc, CHIPC_MISC_CTRL,
				CHIPC_MISC_USB_POWER_DOWN);
		clk_bulk_disable_unprepare(priv->num_clks, priv->clks);
	}

	return 0;
}

static int bcmring_usb_phy_power_on(struct phy *phy)
{
	struct bcmring_usb_phy_port *port = phy_get_drvdata(phy);
	struct bcmring_usb_phy *priv = port->priv;
	int ret;

	if (port->vbus) {
		ret = regulator_enable(port->vbus);
		if (ret)
			return ret;
	}

	guard(mutex)(&priv->lock);
	/* Port 1 is dual role; port 0 is a host alone. */
	if (port->index == 1)
		regmap_set_bits(priv->chipc, CHIPC_MISC_CTRL, CHIPC_MISC_USB1_HOST);
	bcmring_usb_phy_rmw(priv, USB_PHY_UTMI_CTRL,
			    USB_PHY_UTMI_DISCONNECT(port->index),
			    USB_PHY_UTMI_RESET_N(port->index));

	return 0;
}

static int bcmring_usb_phy_power_off(struct phy *phy)
{
	struct bcmring_usb_phy_port *port = phy_get_drvdata(phy);
	struct bcmring_usb_phy *priv = port->priv;

	scoped_guard(mutex, &priv->lock)
		bcmring_usb_phy_rmw(priv, USB_PHY_UTMI_CTRL,
				    USB_PHY_UTMI_RESET_N(port->index),
				    USB_PHY_UTMI_DISCONNECT(port->index));

	if (port->vbus)
		return regulator_disable(port->vbus);

	return 0;
}

static const struct phy_ops bcmring_usb_phy_ops = {
	.init = bcmring_usb_phy_init,
	.exit = bcmring_usb_phy_exit,
	.power_on = bcmring_usb_phy_power_on,
	.power_off = bcmring_usb_phy_power_off,
	.owner = THIS_MODULE,
};

static struct phy *bcmring_usb_phy_xlate(struct device *dev,
					 const struct of_phandle_args *args)
{
	struct bcmring_usb_phy *priv = dev_get_drvdata(dev);

	if (args->args[0] >= USB_PHY_PORTS)
		return ERR_PTR(-ENODEV);

	return priv->ports[args->args[0]].phy;
}

static int bcmring_usb_phy_probe(struct platform_device *pdev)
{
	static const char * const supplies[USB_PHY_PORTS] = {
		"usb0-vbus", "usb1-vbus",
	};
	struct device *dev = &pdev->dev;
	struct phy_provider *provider;
	struct bcmring_usb_phy *priv;
	unsigned int i;
	int ret;

	priv = devm_kzalloc(dev, sizeof(*priv), GFP_KERNEL);
	if (!priv)
		return -ENOMEM;

	ret = devm_mutex_init(dev, &priv->lock);
	if (ret)
		return ret;

	priv->base = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(priv->base))
		return PTR_ERR(priv->base);

	priv->chipc = syscon_regmap_lookup_by_phandle(dev->of_node, "brcm,chipc");
	if (IS_ERR(priv->chipc))
		return dev_err_probe(dev, PTR_ERR(priv->chipc), "Failed to get chipc\n");

	priv->num_clks = devm_clk_bulk_get_all(dev, &priv->clks);
	if (priv->num_clks < 0)
		return dev_err_probe(dev, priv->num_clks, "Failed to get clocks\n");

	for (i = 0; i < USB_PHY_PORTS; i++) {
		struct bcmring_usb_phy_port *port = &priv->ports[i];

		port->priv = priv;
		port->index = i;

		port->vbus = devm_regulator_get_optional(dev, supplies[i]);
		if (IS_ERR(port->vbus)) {
			if (PTR_ERR(port->vbus) != -ENODEV)
				return dev_err_probe(dev, PTR_ERR(port->vbus),
						     "Failed to get %s supply\n",
						     supplies[i]);
			port->vbus = NULL;
		}

		port->phy = devm_phy_create(dev, NULL, &bcmring_usb_phy_ops);
		if (IS_ERR(port->phy))
			return dev_err_probe(dev, PTR_ERR(port->phy),
					     "Failed to create PHY %u\n", i);
		phy_set_drvdata(port->phy, port);
	}

	dev_set_drvdata(dev, priv);

	provider = devm_of_phy_provider_register(dev, bcmring_usb_phy_xlate);

	return PTR_ERR_OR_ZERO(provider);
}

static const struct of_device_id bcmring_usb_phy_of_match[] = {
	{ .compatible = "brcm,bcmring-usb-phy" },
	{ }
};
MODULE_DEVICE_TABLE(of, bcmring_usb_phy_of_match);

static struct platform_driver bcmring_usb_phy_driver = {
	.driver = {
		.name = "phy-bcmring-usb",
		.of_match_table = bcmring_usb_phy_of_match,
	},
	.probe = bcmring_usb_phy_probe,
};
module_platform_driver(bcmring_usb_phy_driver);

MODULE_DESCRIPTION("Broadcom BCMRING USB 2.0 PHY driver");
MODULE_LICENSE("GPL");
