// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * Bluetooth of the Yealink T5x phones
 *
 * Units of one model carry different Wi-Fi and Bluetooth modules.  The UART
 * does not tell which, but the module's SDIO ID does.  The devicetree
 * describes every module's Bluetooth controller, all disabled, and this
 * driver enables the one that belongs to the SDIO function that appears.
 *
 * Copyright (C) 2026 Jack Rosenthal
 */

#include <linux/bitops.h>
#include <linux/device.h>
#include <linux/hex.h>
#include <linux/if_ether.h>
#include <linux/mmc/sdio_func.h>
#include <linux/module.h>
#include <linux/notifier.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/slab.h>
#include <linux/string.h>
#include <linux/workqueue.h>

#define RADIOS_PROP	"yealink,radios"
/* An entry: SDIO vendor, SDIO device, and phandle of the controller. */
#define RADIOS_CELLS	3

#define FOUND		0

static char *bdaddr;
module_param(bdaddr, charp, 0444);
MODULE_PARM_DESC(bdaddr, "Address for a controller without one, e.g., 00:11:22:33:44:55");

struct t5x_bt {
	struct device *dev;
	struct notifier_block nb;
	struct work_struct work;
	unsigned long flags;
	u32 phandle;
};

static int t5x_bt_set_address(struct t5x_bt *bt, struct of_changeset *ocs,
			      struct device_node *np)
{
	struct property *prop;
	u8 mac[ETH_ALEN];
	int i;

	if (!bdaddr)
		return 0;

	if (!mac_pton(bdaddr, mac)) {
		dev_warn(bt->dev, "invalid address %s\n", bdaddr);
		return 0;
	}

	/* Like the changeset, the property lives as long as the tree. */
	prop = kzalloc(sizeof(*prop) + ETH_ALEN, GFP_KERNEL);
	if (!prop)
		return -ENOMEM;

	prop->name = "local-bd-address";
	prop->length = ETH_ALEN;
	prop->value = prop + 1;
	for (i = 0; i < ETH_ALEN; i++)
		((u8 *)prop->value)[i] = mac[ETH_ALEN - 1 - i];

	return of_changeset_update_property(ocs, np, prop);
}

static int t5x_bt_enable(struct t5x_bt *bt, struct device_node *np)
{
	struct device_node *uart __free(device_node) = of_get_parent(np);
	struct of_changeset *ocs;
	int ret;

	ocs = kzalloc_obj(*ocs);
	if (!ocs)
		return -ENOMEM;

	of_changeset_init(ocs);

	ret = t5x_bt_set_address(bt, ocs, np);
	if (!ret)
		ret = of_changeset_update_prop_string(ocs, np, "status", "okay");
	/* The UART's driver looks for the controller, so the UART goes last. */
	if (!ret)
		ret = of_changeset_update_prop_string(ocs, uart, "status", "okay");
	if (!ret)
		ret = of_changeset_apply(ocs);
	if (ret) {
		of_changeset_destroy(ocs);
		kfree(ocs);
	}

	/* The changeset has to exist for as long as the change is applied. */
	return ret;
}

static void t5x_bt_work(struct work_struct *work)
{
	struct t5x_bt *bt = container_of(work, struct t5x_bt, work);
	struct device_node *np __free(device_node) =
		of_find_node_by_phandle(bt->phandle);
	int ret;

	if (!np) {
		dev_err(bt->dev, "no controller node\n");
		return;
	}

	ret = t5x_bt_enable(bt, np);
	if (ret)
		dev_err(bt->dev, "cannot enable %pOF: %d\n", np, ret);
	else
		dev_info(bt->dev, "enabled %pOF\n", np);
}

static int t5x_bt_check(struct device *dev, void *data)
{
	struct sdio_func *func = dev_to_sdio_func(dev);
	struct t5x_bt *bt = data;
	struct device_node *np = bt->dev->of_node;
	u32 entry[RADIOS_CELLS];
	int i, j;

	for (i = 0;; i += RADIOS_CELLS) {
		for (j = 0; j < RADIOS_CELLS; j++)
			if (of_property_read_u32_index(np, RADIOS_PROP, i + j,
						       &entry[j]))
				return 0;

		if (entry[0] == func->vendor && entry[1] == func->device)
			break;
	}

	if (!test_and_set_bit(FOUND, &bt->flags)) {
		bt->phandle = entry[2];
		schedule_work(&bt->work);
	}

	return 1;
}

static int t5x_bt_notify(struct notifier_block *nb, unsigned long action,
			 void *data)
{
	struct t5x_bt *bt = container_of(nb, struct t5x_bt, nb);

	if (action == BUS_NOTIFY_ADD_DEVICE)
		t5x_bt_check(data, bt);

	return NOTIFY_DONE;
}

static int t5x_bt_probe(struct platform_device *pdev)
{
	struct t5x_bt *bt;
	int ret;

	bt = devm_kzalloc(&pdev->dev, sizeof(*bt), GFP_KERNEL);
	if (!bt)
		return -ENOMEM;

	bt->dev = &pdev->dev;
	bt->nb.notifier_call = t5x_bt_notify;
	INIT_WORK(&bt->work, t5x_bt_work);
	platform_set_drvdata(pdev, bt);

	ret = bus_register_notifier(&sdio_bus_type, &bt->nb);
	if (ret)
		return ret;

	bus_for_each_dev(&sdio_bus_type, NULL, bt, t5x_bt_check);

	return 0;
}

static void t5x_bt_remove(struct platform_device *pdev)
{
	struct t5x_bt *bt = platform_get_drvdata(pdev);

	bus_unregister_notifier(&sdio_bus_type, &bt->nb);
	cancel_work_sync(&bt->work);
}

static const struct of_device_id t5x_bt_of_match[] = {
	{ .compatible = "yealink,t5x-bluetooth" },
	{ }
};
MODULE_DEVICE_TABLE(of, t5x_bt_of_match);

static struct platform_driver t5x_bt_driver = {
	.probe = t5x_bt_probe,
	.remove = t5x_bt_remove,
	.driver = {
		.name = "yealink-t5x-bluetooth",
		.of_match_table = t5x_bt_of_match,
		/* A second probe would enable a second controller. */
		.suppress_bind_attrs = true,
	},
};
module_platform_driver(t5x_bt_driver);

MODULE_AUTHOR("Jack Rosenthal <jack@rosenth.al>");
MODULE_DESCRIPTION("Yealink T5x Bluetooth controller selection");
MODULE_LICENSE("GPL");
