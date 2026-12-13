// SPDX-License-Identifier: GPL-2.0-only
/*
 * Realtek RTL8304MB Ethernet switch
 *
 * The RTL8304MB belongs to the RTL8309N family: 10/100 PHYs on MDIO
 * addresses 0 to 7 and an MII/RMII MAC as port 8.  The port PHYs sit on the
 * host MDIO bus at their port number.  The strapped configuration forwards
 * between all ports and adds no CPU tag, so the driver leaves the switch
 * registers at their reset values.
 */

#include <linux/delay.h>
#include <linux/gpio/consumer.h>
#include <linux/mdio.h>
#include <linux/module.h>
#include <linux/of.h>
#include <linux/phylink.h>
#include <net/dsa.h>

#define RTL8304MB_NUM_PORTS	9
#define RTL8304MB_EXT_PORT	8

/* PHY 8 register 31 selects the register page of all ports */
#define RTL8304MB_PAGE_REG	31

#define RTL8304MB_RESET_ASSERT_MS	15
#define RTL8304MB_RESET_SETTLE_MS	150

static enum dsa_tag_protocol
rtl8304mb_get_tag_protocol(struct dsa_switch *ds, int port,
			   enum dsa_tag_protocol mp)
{
	return DSA_TAG_PROTO_NONE;
}

static int rtl8304mb_setup(struct dsa_switch *ds)
{
	return 0;
}

static void rtl8304mb_phylink_get_caps(struct dsa_switch *ds, int port,
				       struct phylink_config *config)
{
	unsigned long *interfaces = config->supported_interfaces;

	config->mac_capabilities = MAC_ASYM_PAUSE | MAC_SYM_PAUSE |
				   MAC_10 | MAC_100;

	if (port == RTL8304MB_EXT_PORT) {
		__set_bit(PHY_INTERFACE_MODE_MII, interfaces);
		__set_bit(PHY_INTERFACE_MODE_REVMII, interfaces);
		__set_bit(PHY_INTERFACE_MODE_RMII, interfaces);
		__set_bit(PHY_INTERFACE_MODE_REVRMII, interfaces);
	} else {
		__set_bit(PHY_INTERFACE_MODE_INTERNAL, interfaces);
	}
}

static const struct dsa_switch_ops rtl8304mb_switch_ops = {
	.get_tag_protocol	= rtl8304mb_get_tag_protocol,
	.setup			= rtl8304mb_setup,
	.phylink_get_caps	= rtl8304mb_phylink_get_caps,
};

static int rtl8304mb_probe(struct mdio_device *mdiodev)
{
	struct device *dev = &mdiodev->dev;
	struct gpio_desc *reset;
	struct dsa_switch *ds;
	int val;

	reset = devm_gpiod_get_optional(dev, "reset", GPIOD_OUT_HIGH);
	if (IS_ERR(reset))
		return dev_err_probe(dev, PTR_ERR(reset),
				     "failed to get reset GPIO\n");
	if (reset) {
		msleep(RTL8304MB_RESET_ASSERT_MS);
		gpiod_set_value_cansleep(reset, 0);
		msleep(RTL8304MB_RESET_SETTLE_MS);
	}

	val = mdiobus_read(mdiodev->bus, mdiodev->addr, RTL8304MB_PAGE_REG);
	if (val < 0)
		return dev_err_probe(dev, val, "MDIO read failed\n");
	if (val == 0xffff)
		return dev_err_probe(dev, -ENODEV,
				     "no switch at MDIO address %d\n",
				     mdiodev->addr);

	ds = devm_kzalloc(dev, sizeof(*ds), GFP_KERNEL);
	if (!ds)
		return -ENOMEM;

	ds->dev = dev;
	ds->num_ports = RTL8304MB_NUM_PORTS;
	ds->ops = &rtl8304mb_switch_ops;
	dev_set_drvdata(dev, ds);

	return dsa_register_switch(ds);
}

static void rtl8304mb_remove(struct mdio_device *mdiodev)
{
	struct dsa_switch *ds = dev_get_drvdata(&mdiodev->dev);

	if (!ds)
		return;

	dsa_unregister_switch(ds);
}

static void rtl8304mb_shutdown(struct mdio_device *mdiodev)
{
	struct dsa_switch *ds = dev_get_drvdata(&mdiodev->dev);

	if (!ds)
		return;

	dsa_switch_shutdown(ds);
	dev_set_drvdata(&mdiodev->dev, NULL);
}

static const struct of_device_id rtl8304mb_of_match[] = {
	{ .compatible = "realtek,rtl8304mb" },
	{ /* sentinel */ }
};
MODULE_DEVICE_TABLE(of, rtl8304mb_of_match);

static struct mdio_driver rtl8304mb_driver = {
	.probe = rtl8304mb_probe,
	.remove = rtl8304mb_remove,
	.shutdown = rtl8304mb_shutdown,
	.mdiodrv.driver = {
		.name = "rtl8304mb",
		.of_match_table = rtl8304mb_of_match,
	},
};

mdio_module_driver(rtl8304mb_driver);

MODULE_DESCRIPTION("Realtek RTL8304MB Ethernet switch driver");
MODULE_LICENSE("GPL");
