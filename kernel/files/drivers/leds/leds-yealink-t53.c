// SPDX-License-Identifier: GPL-2.0-only
/*
 * Line key LEDs of the Yealink SIP-T53 and T53W
 *
 * Each LED is between a row and a column GPIO.  One row is on at a time, for
 * 1 ms, so an LED is lit a quarter of the time.
 */

#include <linux/bits.h>
#include <linux/cleanup.h>
#include <linux/gpio/consumer.h>
#include <linux/hrtimer.h>
#include <linux/leds.h>
#include <linux/mod_devicetable.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/property.h>
#include <linux/spinlock.h>

#include "leds-yealink-t54w.h"

#define T53_LEDS_ROWS		4
#define T53_LEDS_COLS		4
#define T53_LEDS_STEP_NS	(1 * NSEC_PER_MSEC)

/* The board wires the last row to another pin. */
#define T53_LEDS_VERSION_ALT_ROW	BIT(1)

struct t53_leds {
	struct gpio_desc *rows[T53_LEDS_ROWS];
	struct gpio_descs *cols;
	struct hrtimer timer;
	unsigned int row;

	raw_spinlock_t lock;	/* protects lit and scanning */
	u16 lit;
	bool scanning;
};

struct t53_led {
	struct led_classdev cdev;
	struct t53_leds *leds;
	u16 bit;
};

static enum hrtimer_restart t53_leds_scan(struct hrtimer *timer)
{
	struct t53_leds *leds = container_of(timer, struct t53_leds, timer);
	unsigned int col;
	u16 lit;

	gpiod_set_value(leds->rows[leds->row], 0);

	scoped_guard(raw_spinlock_irqsave, &leds->lock) {
		lit = leds->lit;
		if (!lit) {
			leds->scanning = false;
			return HRTIMER_NORESTART;
		}
	}

	leds->row = (leds->row + 1) % T53_LEDS_ROWS;
	lit >>= leds->row * T53_LEDS_COLS;
	for (col = 0; col < T53_LEDS_COLS; col++)
		gpiod_set_value(leds->cols->desc[col], !!(lit & BIT(col)));
	gpiod_set_value(leds->rows[leds->row], 1);

	hrtimer_forward_now(timer, ns_to_ktime(T53_LEDS_STEP_NS));

	return HRTIMER_RESTART;
}

static void t53_led_set(struct led_classdev *cdev, enum led_brightness brightness)
{
	struct t53_led *led = container_of(cdev, struct t53_led, cdev);
	struct t53_leds *leds = led->leds;

	guard(raw_spinlock_irqsave)(&leds->lock);

	if (brightness)
		leds->lit |= led->bit;
	else
		leds->lit &= ~led->bit;

	if (leds->lit && !leds->scanning) {
		leds->scanning = true;
		hrtimer_start(&leds->timer, 0, HRTIMER_MODE_REL);
	}
}

static void t53_leds_stop(void *data)
{
	struct t53_leds *leds = data;

	hrtimer_cancel(&leds->timer);
	gpiod_set_value(leds->rows[leds->row], 0);
}

static int t53_leds_get_gpios(struct device *dev, struct t53_leds *leds)
{
	struct device_node *mcu __free(device_node) =
		of_parse_phandle(dev->of_node, "yealink,mcu", 0);
	struct gpio_desc *gpio;
	unsigned int i;
	u64 version;
	int ret;

	if (!mcu)
		return dev_err_probe(dev, -EINVAL, "no microcontroller\n");
	ret = t54w_mcu_get_version(mcu, &version);
	if (ret)
		return dev_err_probe(dev, ret, "no board revision\n");

	for (i = 0; i < T53_LEDS_ROWS; i++) {
		if (i == T53_LEDS_ROWS - 1 && (version & T53_LEDS_VERSION_ALT_ROW))
			gpio = devm_gpiod_get(dev, "alt-row", GPIOD_OUT_LOW);
		else
			gpio = devm_gpiod_get_index(dev, "row", i, GPIOD_OUT_LOW);
		if (IS_ERR(gpio))
			return dev_err_probe(dev, PTR_ERR(gpio), "no GPIO for row %u\n", i);
		if (gpiod_cansleep(gpio))
			return dev_err_probe(dev, -EINVAL, "the GPIO of row %u sleeps\n", i);
		leds->rows[i] = gpio;
	}

	leds->cols = devm_gpiod_get_array(dev, "col", GPIOD_OUT_LOW);
	if (IS_ERR(leds->cols))
		return dev_err_probe(dev, PTR_ERR(leds->cols), "no column GPIOs\n");
	if (leds->cols->ndescs != T53_LEDS_COLS)
		return dev_err_probe(dev, -EINVAL, "need %u column GPIOs\n", T53_LEDS_COLS);
	for (i = 0; i < T53_LEDS_COLS; i++)
		if (gpiod_cansleep(leds->cols->desc[i]))
			return dev_err_probe(dev, -EINVAL, "the GPIO of column %u sleeps\n", i);

	return 0;
}

static int t53_leds_add_led(struct device *dev, struct t53_leds *leds,
			    struct fwnode_handle *fwnode)
{
	struct led_init_data init_data = { .fwnode = fwnode };
	struct t53_led *led;
	u32 reg;
	int ret;

	ret = fwnode_property_read_u32(fwnode, "reg", &reg);
	if (ret || reg >= T53_LEDS_ROWS * T53_LEDS_COLS)
		return dev_err_probe(dev, -EINVAL, "%pfw: invalid reg\n", fwnode);

	led = devm_kzalloc(dev, sizeof(*led), GFP_KERNEL);
	if (!led)
		return -ENOMEM;

	led->leds = leds;
	led->bit = BIT(reg);
	led->cdev.max_brightness = 1;
	led->cdev.brightness_set = t53_led_set;

	return devm_led_classdev_register_ext(dev, &led->cdev, &init_data);
}

static int t53_leds_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct t53_leds *leds;
	int ret;

	leds = devm_kzalloc(dev, sizeof(*leds), GFP_KERNEL);
	if (!leds)
		return -ENOMEM;

	raw_spin_lock_init(&leds->lock);
	hrtimer_setup(&leds->timer, t53_leds_scan, CLOCK_MONOTONIC, HRTIMER_MODE_REL);

	ret = t53_leds_get_gpios(dev, leds);
	if (ret)
		return ret;

	ret = devm_add_action_or_reset(dev, t53_leds_stop, leds);
	if (ret)
		return ret;

	device_for_each_child_node_scoped(dev, child) {
		ret = t53_leds_add_led(dev, leds, child);
		if (ret)
			return ret;
	}

	return 0;
}

static const struct of_device_id t53_leds_of_match[] = {
	{ .compatible = "yealink,t53-line-leds" },
	{ }
};

static struct platform_driver t53_leds_driver = {
	.probe = t53_leds_probe,
	.driver = {
		.name = "leds-yealink-t53",
		.of_match_table = t53_leds_of_match,
	},
};
builtin_platform_driver(t53_leds_driver);
