// SPDX-License-Identifier: GPL-2.0-only
/*
 * Novatek NT11x single-touch I2C controller, as in the Polycom VVX 500.
 *
 * Written from the behavior of the phone's stock driver.  The controller
 * reports one contact in a 6-byte read.  Firmware version 'S' reports Y
 * upright and every other version flipped.  Version 'u' sends no release
 * report, so the driver releases the contact 30 ms after the last report.
 */

#include <linux/delay.h>
#include <linux/gpio/consumer.h>
#include <linux/i2c.h>
#include <linux/input.h>
#include <linux/input/touchscreen.h>
#include <linux/interrupt.h>
#include <linux/module.h>
#include <linux/timer.h>
#include <linux/unaligned.h>

#define NT11003_REG_INFO	0x00
#define NT11003_INFO_LEN	16
#define NT11003_INFO_VERSION	15
#define NT11003_REPORT_LEN	6

#define NT11003_RELEASED	0x00
#define NT11003_TOUCH		0x10

#define NT11003_VERSION_UPRIGHT	'S'
#define NT11003_VERSION_NO_RELEASE	'u'
#define NT11003_RELEASE_MS	30
#define NT11003_IDENTIFY_TRIES	5

struct nt11003 {
	struct i2c_client *client;
	struct input_dev *input;
	struct touchscreen_properties prop;
	struct gpio_desc *reset_gpio;
	struct timer_list release;
	bool release_timer;
};

static int nt11003_send(struct i2c_client *client, const u8 *buf, int len)
{
	int ret = i2c_master_send(client, buf, len);

	if (ret != len)
		return ret < 0 ? ret : -EIO;

	return 0;
}

static int nt11003_recv(struct i2c_client *client, u8 *buf, int len)
{
	int ret = i2c_master_recv(client, buf, len);

	if (ret != len)
		return ret < 0 ? ret : -EIO;

	return 0;
}

static void nt11003_report_release(struct nt11003 *ts)
{
	input_report_key(ts->input, BTN_TOUCH, 0);
	input_report_abs(ts->input, ABS_PRESSURE, 0);
	input_sync(ts->input);
}

static void nt11003_release_timer(struct timer_list *t)
{
	struct nt11003 *ts = timer_container_of(ts, t, release);

	nt11003_report_release(ts);
}

static irqreturn_t nt11003_irq(int irq, void *dev_id)
{
	struct nt11003 *ts = dev_id;
	u8 r[NT11003_REPORT_LEN];
	unsigned int x, y, pressure;
	int error;

	error = nt11003_recv(ts->client, r, sizeof(r));
	if (error) {
		dev_err_ratelimited(&ts->client->dev,
				    "failed to read a report: %d\n", error);
		return IRQ_HANDLED;
	}

	/* The stock driver ignores the others, 0x11 to 0x13 and gestures. */
	if (r[0] == NT11003_RELEASED) {
		timer_delete_sync(&ts->release);
		nt11003_report_release(ts);
		return IRQ_HANDLED;
	}
	if (r[0] != NT11003_TOUCH)
		return IRQ_HANDLED;

	x = get_unaligned_be16(&r[1]);
	y = get_unaligned_be16(&r[3]);
	pressure = r[5];

	touchscreen_report_pos(ts->input, &ts->prop, x, y, false);
	input_report_abs(ts->input, ABS_PRESSURE, pressure);
	input_report_key(ts->input, BTN_TOUCH, 1);
	input_sync(ts->input);

	if (ts->release_timer)
		mod_timer(&ts->release,
			  jiffies + msecs_to_jiffies(NT11003_RELEASE_MS));

	return IRQ_HANDLED;
}

/* The firmware version, or a negative error code */
static int nt11003_identify(struct nt11003 *ts)
{
	static const u8 init[][2] = { { 0x0c, 0x82 }, { 0x0e, 0x01 } };
	static const u8 info_reg = NT11003_REG_INFO;
	struct i2c_client *client = ts->client;
	u8 info[NT11003_INFO_LEN];
	unsigned int i;
	int ret;

	gpiod_set_value_cansleep(ts->reset_gpio, 1);
	usleep_range(5, 10);
	gpiod_set_value_cansleep(ts->reset_gpio, 0);
	msleep(200);

	for (i = 0; i < ARRAY_SIZE(init); i++) {
		ret = nt11003_send(client, init[i], sizeof(init[i]));
		if (ret)
			return ret;
	}

	ret = nt11003_send(client, &info_reg, 1);
	if (ret)
		return ret;

	ret = nt11003_recv(client, info, sizeof(info));
	if (ret)
		return ret;

	return info[NT11003_INFO_VERSION];
}

static void nt11003_delete_timer(void *data)
{
	struct nt11003 *ts = data;

	timer_delete_sync(&ts->release);
}

static int nt11003_probe(struct i2c_client *client)
{
	struct device *dev = &client->dev;
	struct nt11003 *ts;
	unsigned int i;
	int version;
	int error;

	ts = devm_kzalloc(dev, sizeof(*ts), GFP_KERNEL);
	if (!ts)
		return -ENOMEM;

	ts->client = client;
	timer_setup(&ts->release, nt11003_release_timer, 0);
	error = devm_add_action(dev, nt11003_delete_timer, ts);
	if (error)
		return error;

	ts->reset_gpio = devm_gpiod_get_optional(dev, "reset", GPIOD_OUT_HIGH);
	if (IS_ERR(ts->reset_gpio))
		return dev_err_probe(dev, PTR_ERR(ts->reset_gpio),
				     "failed to get reset GPIO\n");

	for (i = 0; i < NT11003_IDENTIFY_TRIES; i++) {
		version = nt11003_identify(ts);
		if (version >= 0)
			break;
	}
	if (version < 0) {
		dev_dbg(dev, "no controller: %d\n", version);
		return -ENODEV;
	}
	dev_info(dev, "firmware version %#04x\n", version);

	ts->input = devm_input_allocate_device(dev);
	if (!ts->input)
		return -ENOMEM;

	ts->input->name = "Novatek NT11x";
	ts->input->id.bustype = BUS_I2C;
	input_set_capability(ts->input, EV_KEY, BTN_TOUCH);
	input_set_capability(ts->input, EV_ABS, ABS_X);
	input_set_capability(ts->input, EV_ABS, ABS_Y);
	input_set_abs_params(ts->input, ABS_PRESSURE, 0, 255, 0, 0);
	touchscreen_parse_properties(ts->input, false, &ts->prop);
	if (version != NT11003_VERSION_UPRIGHT)
		ts->prop.invert_y = !ts->prop.invert_y;
	ts->release_timer = version == NT11003_VERSION_NO_RELEASE;

	error = devm_request_threaded_irq(dev, client->irq, NULL, nt11003_irq,
					  IRQF_ONESHOT, client->name, ts);
	if (error)
		return dev_err_probe(dev, error, "failed to request IRQ\n");

	error = input_register_device(ts->input);
	if (error)
		return dev_err_probe(dev, error,
				     "failed to register input device\n");

	return 0;
}

static const struct of_device_id nt11003_of_match[] = {
	{ .compatible = "novatek,nt11003-ts" },
	{ }
};
MODULE_DEVICE_TABLE(of, nt11003_of_match);

static const struct i2c_device_id nt11003_ids[] = {
	{ "nt11003-ts" },
	{ }
};
MODULE_DEVICE_TABLE(i2c, nt11003_ids);

static struct i2c_driver nt11003_driver = {
	.driver = {
		.name = "novatek-nt11003",
		.of_match_table = nt11003_of_match,
	},
	.probe = nt11003_probe,
	.id_table = nt11003_ids,
};
module_i2c_driver(nt11003_driver);

MODULE_DESCRIPTION("Novatek NT11x touchscreen driver");
MODULE_LICENSE("GPL");
