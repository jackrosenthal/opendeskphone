// SPDX-License-Identifier: GPL-2.0-only
/*
 * LEDs, backlight level, and watchdog of the Yealink SIP-T54W microcontroller
 *
 * The microcontroller takes a 4-bit command followed by 8 to 64 data bits, MSB
 * first, over chip select, clock, and one bidirectional data line.  The clock
 * idles high, and read data is valid at the end of the low phase.
 */

#include <linux/bitfield.h>
#include <linux/bits.h>
#include <linux/delay.h>
#include <linux/gpio/consumer.h>
#include <linux/leds.h>
#include <linux/lockdep.h>
#include <linux/minmax.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/of_platform.h>
#include <linux/platform_device.h>
#include <linux/property.h>
#include <linux/watchdog.h>

#include "leds-yealink-t54w.h"

#define T54W_MCU_CMD_BITS		4
#define T54W_MCU_CMD_SET_BACKLIGHT	0x2
#define T54W_MCU_CMD_SET_WATCHDOG	0x3
#define T54W_MCU_CMD_SET_LEDS		0x4
#define T54W_MCU_CMD_GET_VERSION	0xe

#define T54W_MCU_HALF_CLOCK_US		125
#define T54W_MCU_CS_DELAY_US		500

#define T54W_MCU_NUM_LEDS		21
#define T54W_MCU_MAX_BACKLIGHT		100

#define T54W_MCU_VERSION_HW_ID		GENMASK_ULL(47, 40)
#define T54W_MCU_VERSION_PROTOCOL	GENMASK_ULL(49, 48)
#define T54W_MCU_PROTOCOL		2

/* Values above 200 reset the phone at once or select unknown timeouts. */
#define T54W_MCU_WDT_MAX_TIMEOUT	200
#define T54W_MCU_WDT_DEFAULT_TIMEOUT	60

struct t54w_mcu {
	struct gpio_desc *cs;
	struct gpio_desc *clk;
	struct gpio_desc *data;
	struct mutex lock;	/* serializes messages and protects leds */
	u32 leds;
	u64 version;
	struct led_classdev backlight;
	struct watchdog_device wdd;
};

struct t54w_mcu_led {
	struct led_classdev cdev;
	struct t54w_mcu *mcu;
	u32 bit;
};

static void t54w_mcu_half_clock(void)
{
	usleep_range(T54W_MCU_HALF_CLOCK_US, T54W_MCU_HALF_CLOCK_US + 25);
}

static void t54w_mcu_select(struct t54w_mcu *mcu, bool select)
{
	gpiod_set_value_cansleep(mcu->cs, select);
	usleep_range(T54W_MCU_CS_DELAY_US, T54W_MCU_CS_DELAY_US + 100);
}

static void t54w_mcu_shift_out(struct t54w_mcu *mcu, u32 val, int bits)
{
	while (bits--) {
		gpiod_set_value_cansleep(mcu->data, !!(val & BIT(bits)));
		t54w_mcu_half_clock();
		gpiod_set_value_cansleep(mcu->clk, 0);
		t54w_mcu_half_clock();
		gpiod_set_value_cansleep(mcu->clk, 1);
	}
}

static u64 t54w_mcu_shift_in(struct t54w_mcu *mcu, int bits)
{
	u64 val = 0;

	while (bits--) {
		gpiod_set_value_cansleep(mcu->clk, 0);
		t54w_mcu_half_clock();
		val = val << 1 | (gpiod_get_value_cansleep(mcu->data) > 0);
		gpiod_set_value_cansleep(mcu->clk, 1);
		t54w_mcu_half_clock();
	}

	return val;
}

static void t54w_mcu_write_locked(struct t54w_mcu *mcu, u8 cmd, u32 val,
				  int bits)
{
	lockdep_assert_held(&mcu->lock);

	gpiod_direction_output(mcu->data, 0);
	t54w_mcu_select(mcu, true);
	t54w_mcu_shift_out(mcu, cmd, T54W_MCU_CMD_BITS);
	t54w_mcu_shift_out(mcu, val, bits);
	t54w_mcu_half_clock();
	gpiod_set_value_cansleep(mcu->data, 1);
	t54w_mcu_select(mcu, false);
}

static void t54w_mcu_write(struct t54w_mcu *mcu, u8 cmd, u32 val, int bits)
{
	guard(mutex)(&mcu->lock);
	t54w_mcu_write_locked(mcu, cmd, val, bits);
}

static u64 t54w_mcu_read(struct t54w_mcu *mcu, u8 cmd, int bits)
{
	u64 val;

	guard(mutex)(&mcu->lock);

	gpiod_direction_output(mcu->data, 0);
	t54w_mcu_select(mcu, true);
	t54w_mcu_shift_out(mcu, cmd, T54W_MCU_CMD_BITS);
	gpiod_direction_input(mcu->data);
	t54w_mcu_half_clock();
	val = t54w_mcu_shift_in(mcu, bits);
	t54w_mcu_half_clock();
	t54w_mcu_select(mcu, false);

	return val;
}

static int t54w_mcu_led_set(struct led_classdev *cdev,
			    enum led_brightness brightness)
{
	struct t54w_mcu_led *led = container_of(cdev, struct t54w_mcu_led, cdev);
	struct t54w_mcu *mcu = led->mcu;

	guard(mutex)(&mcu->lock);

	/* A message takes about 10 ms, so skip one that changes no LED. */
	if (!(mcu->leds & led->bit) == !brightness)
		return 0;

	mcu->leds ^= led->bit;
	t54w_mcu_write_locked(mcu, T54W_MCU_CMD_SET_LEDS, mcu->leds, 32);

	return 0;
}

static int t54w_mcu_backlight_set(struct led_classdev *cdev,
				  enum led_brightness brightness)
{
	struct t54w_mcu *mcu = container_of(cdev, struct t54w_mcu, backlight);
	u32 level = min_t(u32, brightness, T54W_MCU_MAX_BACKLIGHT);

	t54w_mcu_write(mcu, T54W_MCU_CMD_SET_BACKLIGHT,
		       level << 8 | (T54W_MCU_MAX_BACKLIGHT - level),
		       16);

	return 0;
}

static int t54w_mcu_wdt_start(struct watchdog_device *wdd)
{
	t54w_mcu_write(watchdog_get_drvdata(wdd), T54W_MCU_CMD_SET_WATCHDOG,
		       wdd->timeout, 8);

	return 0;
}

static int t54w_mcu_wdt_stop(struct watchdog_device *wdd)
{
	t54w_mcu_write(watchdog_get_drvdata(wdd), T54W_MCU_CMD_SET_WATCHDOG,
		       0, 8);

	return 0;
}

/* Writing the timeout again restarts the countdown, so .ping is not needed. */
static const struct watchdog_ops t54w_mcu_wdt_ops = {
	.owner = THIS_MODULE,
	.start = t54w_mcu_wdt_start,
	.stop = t54w_mcu_wdt_stop,
};

static const struct watchdog_info t54w_mcu_wdt_info = {
	.options = WDIOF_KEEPALIVEPING | WDIOF_SETTIMEOUT | WDIOF_MAGICCLOSE,
	.identity = "Yealink T54W MCU watchdog",
};

static int t54w_mcu_add_led(struct device *dev, struct t54w_mcu *mcu,
			    struct fwnode_handle *fwnode)
{
	struct led_init_data init_data = { .fwnode = fwnode };
	struct t54w_mcu_led *led;
	u32 reg;
	int ret;

	ret = fwnode_property_read_u32(fwnode, "reg", &reg);
	if (ret || reg >= T54W_MCU_NUM_LEDS)
		return dev_err_probe(dev, -EINVAL, "%pfw: invalid reg\n",
				     fwnode);

	led = devm_kzalloc(dev, sizeof(*led), GFP_KERNEL);
	if (!led)
		return -ENOMEM;

	led->mcu = mcu;
	led->bit = BIT(reg);
	led->cdev.max_brightness = 1;
	led->cdev.brightness_set_blocking = t54w_mcu_led_set;
	if (led_init_default_state_get(fwnode) == LEDS_DEFSTATE_ON) {
		led->cdev.brightness = 1;
		mcu->leds |= led->bit;
	}

	return devm_led_classdev_register_ext(dev, &led->cdev, &init_data);
}

static int t54w_mcu_add_backlight(struct device *dev, struct t54w_mcu *mcu,
				  struct fwnode_handle *fwnode)
{
	struct led_init_data init_data = { .fwnode = fwnode };

	mcu->backlight.max_brightness = T54W_MCU_MAX_BACKLIGHT;
	mcu->backlight.brightness_set_blocking = t54w_mcu_backlight_set;

	return devm_led_classdev_register_ext(dev, &mcu->backlight, &init_data);
}

int t54w_mcu_get_version(struct device_node *np, u64 *version)
{
	struct platform_device *pdev = of_find_device_by_node(np);
	struct t54w_mcu *mcu;

	if (!pdev)
		return -EPROBE_DEFER;

	mcu = platform_get_drvdata(pdev);
	if (mcu)
		*version = mcu->version;
	put_device(&pdev->dev);

	return mcu ? 0 : -EPROBE_DEFER;
}
EXPORT_SYMBOL_GPL(t54w_mcu_get_version);

static int t54w_mcu_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct t54w_mcu *mcu;
	u64 version;
	int ret;

	mcu = devm_kzalloc(dev, sizeof(*mcu), GFP_KERNEL);
	if (!mcu)
		return -ENOMEM;

	ret = devm_mutex_init(dev, &mcu->lock);
	if (ret)
		return ret;

	mcu->cs = devm_gpiod_get(dev, "cs", GPIOD_OUT_LOW);
	if (IS_ERR(mcu->cs))
		return dev_err_probe(dev, PTR_ERR(mcu->cs), "no cs GPIO\n");

	mcu->data = devm_gpiod_get(dev, "data", GPIOD_OUT_HIGH);
	if (IS_ERR(mcu->data))
		return dev_err_probe(dev, PTR_ERR(mcu->data), "no data GPIO\n");

	mcu->clk = devm_gpiod_get(dev, "clk", GPIOD_OUT_HIGH);
	if (IS_ERR(mcu->clk))
		return dev_err_probe(dev, PTR_ERR(mcu->clk), "no clk GPIO\n");

	/* An empty message ends one that the previous kernel left unfinished. */
	t54w_mcu_select(mcu, true);
	t54w_mcu_select(mcu, false);

	version = t54w_mcu_read(mcu, T54W_MCU_CMD_GET_VERSION, 64);
	if (FIELD_GET(T54W_MCU_VERSION_PROTOCOL, version) != T54W_MCU_PROTOCOL)
		return dev_err_probe(dev, -ENODEV,
				     "unexpected version %016llx\n", version);
	dev_info(dev, "hardware ID %llu, version %016llx\n",
		 FIELD_GET(T54W_MCU_VERSION_HW_ID, version), version);
	mcu->version = version;
	platform_set_drvdata(pdev, mcu);

	mcu->wdd.parent = dev;
	mcu->wdd.info = &t54w_mcu_wdt_info;
	mcu->wdd.ops = &t54w_mcu_wdt_ops;
	mcu->wdd.min_timeout = 1;
	mcu->wdd.max_timeout = T54W_MCU_WDT_MAX_TIMEOUT;
	mcu->wdd.timeout = T54W_MCU_WDT_DEFAULT_TIMEOUT;
	watchdog_set_drvdata(&mcu->wdd, mcu);
	watchdog_init_timeout(&mcu->wdd, 0, dev);
	watchdog_set_nowayout(&mcu->wdd, WATCHDOG_NOWAYOUT);
	watchdog_stop_on_unregister(&mcu->wdd);

	/* The state is not readable, so make it match the watchdog core's. */
	t54w_mcu_wdt_stop(&mcu->wdd);

	device_for_each_child_node_scoped(dev, child) {
		if (fwnode_name_eq(child, "backlight"))
			ret = t54w_mcu_add_backlight(dev, mcu, child);
		else
			ret = t54w_mcu_add_led(dev, mcu, child);
		if (ret)
			return ret;
	}

	scoped_guard(mutex, &mcu->lock)
		t54w_mcu_write_locked(mcu, T54W_MCU_CMD_SET_LEDS, mcu->leds, 32);

	return devm_watchdog_register_device(dev, &mcu->wdd);
}

static const struct of_device_id t54w_mcu_of_match[] = {
	{ .compatible = "yealink,t54w-mcu" },
	{ }
};
MODULE_DEVICE_TABLE(of, t54w_mcu_of_match);

static struct platform_driver t54w_mcu_driver = {
	.probe = t54w_mcu_probe,
	.driver = {
		.name = "leds-yealink-t54w",
		.of_match_table = t54w_mcu_of_match,
	},
};
module_platform_driver(t54w_mcu_driver);

MODULE_DESCRIPTION("Yealink SIP-T54W microcontroller LED and watchdog driver");
MODULE_LICENSE("GPL");
