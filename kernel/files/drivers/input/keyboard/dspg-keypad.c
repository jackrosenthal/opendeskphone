// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 keypad controller
 *
 * The controller drives the column lines and latches the row lines; software
 * does the scan.  While idle every column is driven, so any pressed key
 * raises the interrupt.
 */

#include <linux/bitfield.h>
#include <linux/bitops.h>
#include <linux/delay.h>
#include <linux/input.h>
#include <linux/input/matrix_keypad.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/property.h>

#define DSPG_KPD_CTRL		0x00
#define DSPG_KPD_CTRL_COLS	GENMASK(7, 0)
#define DSPG_KPD_CTRL_ROWS	GENMASK(15, 8)
#define DSPG_KPD_ROWS		0x04
#define DSPG_KPD_COLS		0x08

#define DSPG_KPD_MAX_ROWS	8
#define DSPG_KPD_MAX_COLS	8

struct dspg_keypad {
	void __iomem *base;
	struct input_dev *input;
	int irq;
	unsigned int rows;
	unsigned int cols;
	unsigned int debounce_ms;
	unsigned int settle_us;
	unsigned long state[DSPG_KPD_MAX_COLS];
};

static irqreturn_t dspg_keypad_irq(int irq, void *data)
{
	struct dspg_keypad *kp = data;
	const unsigned short *keycodes = kp->input->keycode;
	unsigned int row_shift = get_count_order(kp->cols);
	unsigned long rows, changed;
	unsigned int col, row, code;

	msleep(kp->debounce_ms);

	for (col = 0; col < kp->cols; col++) {
		writel(BIT(col), kp->base + DSPG_KPD_COLS);
		fsleep(kp->settle_us);
		rows = readl(kp->base + DSPG_KPD_ROWS) & GENMASK(kp->rows - 1, 0);

		changed = rows ^ kp->state[col];
		for_each_set_bit(row, &changed, kp->rows) {
			code = MATRIX_SCAN_CODE(row, col, row_shift);
			input_event(kp->input, EV_MSC, MSC_SCAN, code);
			input_report_key(kp->input, keycodes[code], rows & BIT(row));
		}
		kp->state[col] = rows;
	}
	input_sync(kp->input);

	/* Let the rows settle before the line is unmasked. */
	writel(GENMASK(kp->cols - 1, 0), kp->base + DSPG_KPD_COLS);
	fsleep(kp->settle_us);

	return IRQ_HANDLED;
}

static int dspg_keypad_open(struct input_dev *input)
{
	struct dspg_keypad *kp = input_get_drvdata(input);

	writel(FIELD_PREP(DSPG_KPD_CTRL_ROWS, GENMASK(kp->rows - 1, 0)) |
	       FIELD_PREP(DSPG_KPD_CTRL_COLS, GENMASK(kp->cols - 1, 0)),
	       kp->base + DSPG_KPD_CTRL);
	writel(GENMASK(kp->cols - 1, 0), kp->base + DSPG_KPD_COLS);
	enable_irq(kp->irq);

	return 0;
}

static void dspg_keypad_close(struct input_dev *input)
{
	struct dspg_keypad *kp = input_get_drvdata(input);

	disable_irq(kp->irq);
	writel(0, kp->base + DSPG_KPD_CTRL);
}

static int dspg_keypad_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct dspg_keypad *kp;
	int ret;

	kp = devm_kzalloc(dev, sizeof(*kp), GFP_KERNEL);
	if (!kp)
		return -ENOMEM;

	kp->base = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(kp->base))
		return PTR_ERR(kp->base);

	kp->irq = platform_get_irq(pdev, 0);
	if (kp->irq < 0)
		return kp->irq;

	ret = matrix_keypad_parse_properties(dev, &kp->rows, &kp->cols);
	if (ret)
		return ret;

	if (kp->rows > DSPG_KPD_MAX_ROWS || kp->cols > DSPG_KPD_MAX_COLS)
		return dev_err_probe(dev, -EINVAL, "keypad is larger than %ux%u\n",
				     DSPG_KPD_MAX_ROWS, DSPG_KPD_MAX_COLS);

	kp->debounce_ms = 50;
	device_property_read_u32(dev, "debounce-delay-ms", &kp->debounce_ms);
	kp->settle_us = 20;
	device_property_read_u32(dev, "settling-time-us", &kp->settle_us);

	kp->input = devm_input_allocate_device(dev);
	if (!kp->input)
		return -ENOMEM;

	kp->input->name = "DSPG keypad";
	kp->input->id.bustype = BUS_HOST;
	kp->input->open = dspg_keypad_open;
	kp->input->close = dspg_keypad_close;
	input_set_drvdata(kp->input, kp);

	ret = matrix_keypad_build_keymap(NULL, NULL, kp->rows, kp->cols, NULL,
					 kp->input);
	if (ret)
		return dev_err_probe(dev, ret, "failed to build keymap\n");

	input_set_capability(kp->input, EV_MSC, MSC_SCAN);

	writel(0, kp->base + DSPG_KPD_CTRL);

	ret = devm_request_threaded_irq(dev, kp->irq, NULL, dspg_keypad_irq,
					IRQF_ONESHOT | IRQF_NO_AUTOEN,
					dev_name(dev), kp);
	if (ret)
		return ret;

	return input_register_device(kp->input);
}

static const struct of_device_id dspg_keypad_of_match[] = {
	{ .compatible = "dspg,dvf99-keypad" },
	{ }
};
MODULE_DEVICE_TABLE(of, dspg_keypad_of_match);

static struct platform_driver dspg_keypad_driver = {
	.probe = dspg_keypad_probe,
	.driver = {
		.name = "dspg-keypad",
		.of_match_table = dspg_keypad_of_match,
	},
};
module_platform_driver(dspg_keypad_driver);

MODULE_DESCRIPTION("DSP Group DVF99 keypad driver");
MODULE_LICENSE("GPL");
