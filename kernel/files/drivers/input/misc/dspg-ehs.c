// SPDX-License-Identifier: GPL-2.0-only
/*
 * Electronic hook switch (EHS) input of DSP Group DVF99 phones
 *
 * A headset adapter asks for a hook change with a high pulse on a GPIO: a
 * pulse of 51 ms up to 101 ms asks for off hook, and a longer one asks for
 * on hook.  Each request is reported as a press and release of a key.
 */

#include <linux/gpio/consumer.h>
#include <linux/input.h>
#include <linux/interrupt.h>
#include <linux/ktime.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/property.h>

#define DSPG_EHS_MIN_US		51000
#define DSPG_EHS_ONHOOK_US	101000

struct dspg_ehs {
	struct input_dev *input;
	struct gpio_desc *gpio;
	u32 keycodes[2];	/* off hook, on hook */
	ktime_t rise;
};

static irqreturn_t dspg_ehs_irq(int irq, void *data)
{
	struct dspg_ehs *ehs = data;
	ktime_t now = ktime_get();
	unsigned int code;
	s64 width;

	if (gpiod_get_value(ehs->gpio)) {
		ehs->rise = now;
		return IRQ_HANDLED;
	}

	if (!ehs->rise)
		return IRQ_HANDLED;

	width = ktime_us_delta(now, ehs->rise);
	ehs->rise = 0;
	if (width < DSPG_EHS_MIN_US)
		return IRQ_HANDLED;

	code = ehs->keycodes[width >= DSPG_EHS_ONHOOK_US];
	input_report_key(ehs->input, code, 1);
	input_sync(ehs->input);
	input_report_key(ehs->input, code, 0);
	input_sync(ehs->input);

	return IRQ_HANDLED;
}

static int dspg_ehs_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct dspg_ehs *ehs;
	int irq, ret;

	ehs = devm_kzalloc(dev, sizeof(*ehs), GFP_KERNEL);
	if (!ehs)
		return -ENOMEM;

	ret = device_property_read_u32_array(dev, "linux,keycodes",
					     ehs->keycodes,
					     ARRAY_SIZE(ehs->keycodes));
	if (ret)
		return dev_err_probe(dev, ret, "invalid linux,keycodes\n");

	ehs->gpio = devm_gpiod_get(dev, NULL, GPIOD_IN);
	if (IS_ERR(ehs->gpio))
		return dev_err_probe(dev, PTR_ERR(ehs->gpio), "no GPIO\n");

	irq = gpiod_to_irq(ehs->gpio);
	if (irq < 0)
		return dev_err_probe(dev, irq, "GPIO has no interrupt\n");

	ehs->input = devm_input_allocate_device(dev);
	if (!ehs->input)
		return -ENOMEM;

	ehs->input->name = "DSPG EHS";
	ehs->input->id.bustype = BUS_HOST;
	input_set_capability(ehs->input, EV_KEY, ehs->keycodes[0]);
	input_set_capability(ehs->input, EV_KEY, ehs->keycodes[1]);

	ret = input_register_device(ehs->input);
	if (ret)
		return ret;

	return devm_request_irq(dev, irq, dspg_ehs_irq,
				IRQF_TRIGGER_RISING | IRQF_TRIGGER_FALLING,
				dev_name(dev), ehs);
}

static const struct of_device_id dspg_ehs_of_match[] = {
	{ .compatible = "dspg,ehs" },
	{ }
};
MODULE_DEVICE_TABLE(of, dspg_ehs_of_match);

static struct platform_driver dspg_ehs_driver = {
	.probe = dspg_ehs_probe,
	.driver = {
		.name = "dspg-ehs",
		.of_match_table = dspg_ehs_of_match,
	},
};
module_platform_driver(dspg_ehs_driver);

MODULE_DESCRIPTION("DSP Group electronic hook switch driver");
MODULE_LICENSE("GPL");
