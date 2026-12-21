// SPDX-License-Identifier: GPL-2.0-only
/*
 * Leadis LDS7000 single-touch I2C controller, as in the Polycom VVX 500 and
 * 600.
 *
 * Written from the behavior of the phones' stock driver.  Commands and
 * reports are 8 bytes.  The interrupt line doubles as a handshake: before
 * each command, the host drives the line low and then high, and the
 * controller answers by pulling the line low.  The controller reports its
 * firmware version and its panel size, 3.5" or 4.3", and takes a
 * configuration for the panel, which it may ask for again.
 */

#include <linux/delay.h>
#include <linux/gpio/consumer.h>
#include <linux/i2c.h>
#include <linux/input.h>
#include <linux/input/touchscreen.h>
#include <linux/interrupt.h>
#include <linux/irq.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/unaligned.h>
#include <linux/workqueue.h>

#define LDS7000_MSG_LEN			8

#define LDS7000_REPLY_INFO		0x86
#define LDS7000_INFO_VERSION_HIGH	1
#define LDS7000_INFO_VERSION_LOW	2
#define LDS7000_INFO_PANEL		3
#define LDS7000_PANEL_4IN3		0x0e

#define LDS7000_REPORT_CONFIG		0x80
#define LDS7000_REPORT_TOUCH		0x8a
#define LDS7000_TOUCH_DOWN		GENMASK(1, 0)
#define LDS7000_TOUCH_UP		BIT(2)

#define LDS7000_HANDSHAKE_TRIES		25
#define LDS7000_HANDSHAKE_POLL_MS	8
#define LDS7000_IDENTIFY_TRIES		20
#define LDS7000_KEEPALIVE		(300 * HZ)

struct lds7000_panel {
	const char *name;
	unsigned int max_x, max_y;
	/* Subtracted from the reported coordinates */
	unsigned int offset_x, offset_y;
	const u8 (*config)[LDS7000_MSG_LEN];
	unsigned int config_len;
};

struct lds7000 {
	struct i2c_client *client;
	struct input_dev *input;
	struct touchscreen_properties prop;
	struct gpio_desc *reset_gpio;
	struct gpio_desc *irq_gpio;
	const struct lds7000_panel *panel;
	/* Serializes commands, which use the interrupt line */
	struct mutex lock;
	struct work_struct reconfigure;
	struct delayed_work keepalive;
	/* The controller's first report after a configuration asks for one. */
	bool configured;
};

static const u8 lds7000_info_cmds[][LDS7000_MSG_LEN] = {
	{ 0x06, 0x03 }, { 0x06, 0x02 }, { 0x06, 0x01 },
};

static const u8 lds7000_keepalive_cmd[LDS7000_MSG_LEN] = { 0x05, 0x01 };

static const u8 lds7000_3in5_config[][LDS7000_MSG_LEN] = {
	{ 0x03, 0x83, 0x00, 0x00, 0x2e, 0x01, 0x00, 0x00 },
	{ 0x03, 0x83, 0x01, 0x00, 0x90, 0x01, 0x00, 0x00 },
	{ 0x03, 0x83, 0x03, 0x00, 0x07, 0x00, 0x27, 0x01 },
	{ 0x03, 0x83, 0x04, 0x00, 0x0e, 0x00, 0x8e, 0x01 },
	{ 0x03, 0x80, 0x0e, 0x00, 0x06, 0x00, 0x00, 0x00 },
	{ 0x03, 0x80, 0x0c, 0x00, 0x01, 0x00, 0x00, 0x00 },
	{ 0x03, 0x80, 0x12, 0x00, 0x0a, 0x00, 0x00, 0x00 },
	{ 0x03, 0x80, 0x02, 0x00, 0xdf, 0x00, 0x00, 0x00 },
	{ 0x03, 0x82, 0x23, 0x00, 0x36, 0x00, 0x00, 0x00 },
};

static const u8 lds7000_4in3_config[][LDS7000_MSG_LEN] = {
	{ 0x03, 0x83, 0x00, 0x00, 0x49, 0x01, 0x00, 0x00 },
	{ 0x03, 0x83, 0x01, 0x00, 0x4b, 0x02, 0x00, 0x00 },
	{ 0x03, 0x83, 0x03, 0x00, 0x0a, 0x00, 0x49, 0x01 },
	{ 0x03, 0x83, 0x04, 0x00, 0x0c, 0x00, 0x4b, 0x02 },
	{ 0x03, 0x80, 0x0e, 0x00, 0x06, 0x00, 0x00, 0x00 },
	{ 0x03, 0x80, 0x0c, 0x00, 0x01, 0x00, 0x00, 0x00 },
	{ 0x03, 0x80, 0x12, 0x00, 0x0a, 0x00, 0x00, 0x00 },
	{ 0x03, 0x80, 0x02, 0x00, 0xdf, 0x00, 0x00, 0x00 },
	{ 0x03, 0x82, 0x23, 0x00, 0x36, 0x00, 0x00, 0x00 },
};

static const struct lds7000_panel lds7000_3in5 = {
	.name = "3.5\"",
	.max_x = 384,
	.max_y = 288,
	.offset_x = 14,
	.offset_y = 7,
	.config = lds7000_3in5_config,
	.config_len = ARRAY_SIZE(lds7000_3in5_config),
};

static const struct lds7000_panel lds7000_4in3 = {
	.name = "4.3\"",
	.max_x = 576,
	.max_y = 320,
	.offset_x = 12,
	.offset_y = 10,
	.config = lds7000_4in3_config,
	.config_len = ARRAY_SIZE(lds7000_4in3_config),
};

/* Waits for the controller to pull the interrupt line low. */
static int lds7000_wait_low(struct lds7000 *ts)
{
	unsigned int i;

	for (i = 0; i < LDS7000_HANDSHAKE_TRIES; i++) {
		msleep(LDS7000_HANDSHAKE_POLL_MS);
		if (!gpiod_get_raw_value_cansleep(ts->irq_gpio))
			return 0;
	}

	return -ETIMEDOUT;
}

/* With the interrupt disabled */
static int lds7000_handshake(struct lds7000 *ts)
{
	int error;

	error = gpiod_direction_output_raw(ts->irq_gpio, 0);
	if (error)
		return error;
	usleep_range(1000, 2000);
	gpiod_set_raw_value_cansleep(ts->irq_gpio, 1);
	error = gpiod_direction_input(ts->irq_gpio);
	if (error)
		return error;

	return lds7000_wait_low(ts);
}

static int lds7000_send(struct lds7000 *ts, const u8 *cmd)
{
	int ret;

	ret = i2c_master_send(ts->client, cmd, LDS7000_MSG_LEN);
	if (ret != LDS7000_MSG_LEN)
		return ret < 0 ? ret : -EIO;

	return 0;
}

static int lds7000_command(struct lds7000 *ts, const u8 *cmd)
{
	int error;

	error = lds7000_handshake(ts);
	if (error)
		return error;

	return lds7000_send(ts, cmd);
}

/* After a reset, with the interrupt disabled: the firmware version */
static int lds7000_identify(struct lds7000 *ts)
{
	u8 reply[LDS7000_MSG_LEN];
	unsigned int version = 0;
	unsigned int i;
	int error, ret;

	for (i = 0; i < LDS7000_IDENTIFY_TRIES; i++) {
		error = lds7000_handshake(ts);
		if (!error)
			break;
	}
	if (error)
		return error;

	ts->panel = &lds7000_3in5;
	for (i = 0; i < ARRAY_SIZE(lds7000_info_cmds); i++) {
		error = i ? lds7000_command(ts, lds7000_info_cmds[i]) :
			    lds7000_send(ts, lds7000_info_cmds[i]);
		if (error)
			return error;

		error = lds7000_wait_low(ts);
		if (error)
			continue;
		msleep(LDS7000_HANDSHAKE_POLL_MS);
		ret = i2c_master_recv(ts->client, reply, sizeof(reply));
		if (ret != sizeof(reply) || reply[0] != LDS7000_REPLY_INFO)
			continue;

		switch (reply[1]) {
		case LDS7000_INFO_VERSION_HIGH:
			version |= reply[4] << 8;
			break;
		case LDS7000_INFO_VERSION_LOW:
			version |= reply[4];
			break;
		case LDS7000_INFO_PANEL:
			if (reply[4] == LDS7000_PANEL_4IN3)
				ts->panel = &lds7000_4in3;
			break;
		}
	}

	return version;
}

static int lds7000_configure(struct lds7000 *ts)
{
	unsigned int i;
	int error;

	for (i = 0; i < ts->panel->config_len; i++) {
		error = lds7000_command(ts, ts->panel->config[i]);
		if (error)
			return error;
	}
	ts->configured = true;

	return 0;
}

static void lds7000_reconfigure(struct work_struct *work)
{
	struct lds7000 *ts = container_of(work, struct lds7000, reconfigure);
	int error;

	guard(mutex)(&ts->lock);
	disable_irq(ts->client->irq);
	error = lds7000_configure(ts);
	enable_irq(ts->client->irq);
	if (error)
		dev_err(&ts->client->dev, "failed to configure: %d\n", error);
}

static void lds7000_keepalive(struct work_struct *work)
{
	struct lds7000 *ts = container_of(to_delayed_work(work), struct lds7000,
					  keepalive);
	int error;

	scoped_guard(mutex, &ts->lock) {
		disable_irq(ts->client->irq);
		error = lds7000_command(ts, lds7000_keepalive_cmd);
		enable_irq(ts->client->irq);
	}
	if (error)
		dev_warn(&ts->client->dev, "failed to send a keep-alive: %d\n",
			 error);

	schedule_delayed_work(&ts->keepalive, LDS7000_KEEPALIVE);
}

static irqreturn_t lds7000_irq(int irq, void *dev_id)
{
	struct lds7000 *ts = dev_id;
	const struct lds7000_panel *panel = ts->panel;
	u8 r[LDS7000_MSG_LEN];
	bool configured;
	int x, y;
	int ret;

	ret = i2c_master_recv(ts->client, r, sizeof(r));
	if (ret != sizeof(r)) {
		dev_err_ratelimited(&ts->client->dev,
				    "failed to read a report: %d\n", ret);
		return IRQ_HANDLED;
	}

	configured = ts->configured;
	ts->configured = false;

	switch (r[0]) {
	case LDS7000_REPORT_CONFIG:
		if (!configured)
			schedule_work(&ts->reconfigure);
		break;

	case LDS7000_REPORT_TOUCH:
		if (r[1] & LDS7000_TOUCH_UP) {
			input_report_key(ts->input, BTN_TOUCH, 0);
			input_report_abs(ts->input, ABS_PRESSURE, 0);
			input_sync(ts->input);
		} else if (r[1] & LDS7000_TOUCH_DOWN) {
			y = get_unaligned_le16(&r[2]) - panel->offset_y;
			x = get_unaligned_le16(&r[4]) - panel->offset_x;
			touchscreen_report_pos(ts->input, &ts->prop,
					       max(x, 0), max(y, 0), false);
			input_report_abs(ts->input, ABS_PRESSURE, r[6]);
			input_report_key(ts->input, BTN_TOUCH, 1);
			input_sync(ts->input);
		}
		break;
	}

	return IRQ_HANDLED;
}

static int lds7000_probe(struct i2c_client *client)
{
	struct device *dev = &client->dev;
	struct lds7000 *ts;
	int version;
	int error;

	ts = devm_kzalloc(dev, sizeof(*ts), GFP_KERNEL);
	if (!ts)
		return -ENOMEM;

	ts->client = client;
	i2c_set_clientdata(client, ts);
	error = devm_mutex_init(dev, &ts->lock);
	if (error)
		return error;
	INIT_WORK(&ts->reconfigure, lds7000_reconfigure);
	INIT_DELAYED_WORK(&ts->keepalive, lds7000_keepalive);

	ts->reset_gpio = devm_gpiod_get(dev, "reset", GPIOD_OUT_HIGH);
	if (IS_ERR(ts->reset_gpio))
		return dev_err_probe(dev, PTR_ERR(ts->reset_gpio),
				     "failed to get reset GPIO\n");

	ts->irq_gpio = devm_gpiod_get(dev, "irq", GPIOD_IN);
	if (IS_ERR(ts->irq_gpio))
		return dev_err_probe(dev, PTR_ERR(ts->irq_gpio),
				     "failed to get interrupt GPIO\n");

	msleep(100);
	gpiod_set_value_cansleep(ts->reset_gpio, 0);
	msleep(300);

	version = lds7000_identify(ts);
	if (version <= 0) {
		dev_dbg(dev, "no controller: %d\n", version);
		return -ENODEV;
	}
	dev_info(dev, "%s panel, firmware version %#06x\n", ts->panel->name,
		 version);

	error = lds7000_configure(ts);
	if (error)
		return dev_err_probe(dev, error, "failed to configure\n");

	ts->input = devm_input_allocate_device(dev);
	if (!ts->input)
		return -ENOMEM;

	ts->input->name = "Leadis LDS7000";
	ts->input->id.bustype = BUS_I2C;
	input_set_capability(ts->input, EV_KEY, BTN_TOUCH);
	input_set_abs_params(ts->input, ABS_X, 0, ts->panel->max_x - 1, 0, 0);
	input_set_abs_params(ts->input, ABS_Y, 0, ts->panel->max_y - 1, 0, 0);
	input_set_abs_params(ts->input, ABS_PRESSURE, 0, 255, 0, 0);
	touchscreen_parse_properties(ts->input, false, &ts->prop);

	error = input_register_device(ts->input);
	if (error)
		return dev_err_probe(dev, error,
				     "failed to register input device\n");

	/* Lets disable_irq() mask the line, which then may be an output. */
	irq_set_status_flags(client->irq, IRQ_DISABLE_UNLAZY);
	error = devm_request_threaded_irq(dev, client->irq, NULL, lds7000_irq,
					  IRQF_ONESHOT, client->name, ts);
	if (error) {
		irq_clear_status_flags(client->irq, IRQ_DISABLE_UNLAZY);
		return dev_err_probe(dev, error, "failed to request IRQ\n");
	}

	schedule_delayed_work(&ts->keepalive, LDS7000_KEEPALIVE);

	return 0;
}

static void lds7000_remove(struct i2c_client *client)
{
	struct lds7000 *ts = i2c_get_clientdata(client);

	cancel_delayed_work_sync(&ts->keepalive);
	devm_free_irq(&client->dev, client->irq, ts);
	irq_clear_status_flags(client->irq, IRQ_DISABLE_UNLAZY);
	cancel_work_sync(&ts->reconfigure);
}

static const struct of_device_id lds7000_of_match[] = {
	{ .compatible = "leadis,lds7000" },
	{ }
};
MODULE_DEVICE_TABLE(of, lds7000_of_match);

static const struct i2c_device_id lds7000_ids[] = {
	{ "lds7000" },
	{ }
};
MODULE_DEVICE_TABLE(i2c, lds7000_ids);

static struct i2c_driver lds7000_driver = {
	.driver = {
		.name = "lds7000",
		.of_match_table = lds7000_of_match,
	},
	.probe = lds7000_probe,
	.remove = lds7000_remove,
	.id_table = lds7000_ids,
};
module_i2c_driver(lds7000_driver);

MODULE_DESCRIPTION("Leadis LDS7000 touchscreen driver");
MODULE_LICENSE("GPL");
