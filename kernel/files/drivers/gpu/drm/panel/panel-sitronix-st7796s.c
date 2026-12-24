// SPDX-License-Identifier: GPL-2.0-only
/*
 * Sitronix ST7796S controller with pixels on the RGB interface and commands on
 * 3-wire SPI
 */

#include <linux/array_size.h>
#include <linux/delay.h>
#include <linux/gpio/consumer.h>
#include <linux/iio/consumer.h>
#include <linux/media-bus-format.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/spi/spi.h>

#include <video/mipi_display.h>

#include <drm/drm_connector.h>
#include <drm/drm_mipi_dbi.h>
#include <drm/drm_modes.h>
#include <drm/drm_of.h>
#include <drm/drm_panel.h>
#include <drm/drm_probe_helper.h>

struct st7796s;

struct st7796s_glass {
	/* The first reading of the panel ID channel that is not this glass */
	int id_end;
	struct drm_display_mode mode;
	/* Reset pulse: high, low, and high again */
	unsigned int reset_ms[3];
	int (*init)(struct mipi_dbi *dbi);
};

struct st7796s {
	struct drm_panel panel;
	struct mipi_dbi dbi;
	struct gpio_desc *reset;
	const struct st7796s_glass *glass;
	enum drm_panel_orientation orientation;
};

/* Runs a command unless an earlier one failed. */
#define st7796s_cmd(dbi, ret, cmd, seq...) \
	((ret) = (ret) ?: mipi_dbi_command(dbi, cmd, ##seq))

/* The order and the values are those of Yealink's boot loader. */
static int t53c_init_low(struct mipi_dbi *dbi)
{
	int ret = 0;

	st7796s_cmd(dbi, ret, MIPI_DCS_EXIT_SLEEP_MODE);
	msleep(120);
	st7796s_cmd(dbi, ret, MIPI_DCS_SET_ADDRESS_MODE, 0x4c);
	st7796s_cmd(dbi, ret, MIPI_DCS_SET_PIXEL_FORMAT, 0x55);
	st7796s_cmd(dbi, ret, 0xf0, 0xc3);
	st7796s_cmd(dbi, ret, 0xf0, 0x96);
	st7796s_cmd(dbi, ret, 0xb0, 0x82);
	st7796s_cmd(dbi, ret, 0xb4, 0x01);
	st7796s_cmd(dbi, ret, 0xb5, 0x02, 0x02, 0x00, 0x04);
	st7796s_cmd(dbi, ret, 0xb6, 0xa0, 0x02, 0x3b);
	st7796s_cmd(dbi, ret, 0xe8, 0x40, 0x8a, 0x00, 0x00, 0x29, 0x0f, 0x32, 0x33);
	st7796s_cmd(dbi, ret, 0xc0, 0x80, 0x31);
	st7796s_cmd(dbi, ret, 0xc1, 0x18);
	st7796s_cmd(dbi, ret, 0xc2, 0xa7);
	st7796s_cmd(dbi, ret, 0xc5, 0x10);
	st7796s_cmd(dbi, ret, 0xe0, 0x78, 0x0c, 0x17, 0x11, 0x11, 0x1b, 0x3d,
		    0x44, 0x4c, 0x38, 0x12, 0x10, 0x1c, 0x1f);
	st7796s_cmd(dbi, ret, 0xe1, 0xf0, 0x06, 0x11, 0x0c, 0x0e, 0x19, 0x3b,
		    0x44, 0x4e, 0x3b, 0x16, 0x16, 0x22, 0x26);
	st7796s_cmd(dbi, ret, 0xf0, 0x3c);
	st7796s_cmd(dbi, ret, 0xf0, 0x69);
	st7796s_cmd(dbi, ret, MIPI_DCS_SET_DISPLAY_ON);
	msleep(120);

	return ret;
}

static int t53c_init_mid(struct mipi_dbi *dbi)
{
	int ret = 0;

	st7796s_cmd(dbi, ret, MIPI_DCS_EXIT_SLEEP_MODE);
	msleep(120);
	st7796s_cmd(dbi, ret, 0xf0, 0xc3);
	st7796s_cmd(dbi, ret, 0xf0, 0x96);
	st7796s_cmd(dbi, ret, 0xb0, 0x82);
	st7796s_cmd(dbi, ret, 0xb4, 0x01);
	st7796s_cmd(dbi, ret, 0xb6, 0xa0, 0x02, 0x3b);
	st7796s_cmd(dbi, ret, 0xb7, 0xc6);
	st7796s_cmd(dbi, ret, 0xe8, 0x40, 0x8a, 0x00, 0x00, 0x29, 0x19, 0xa5, 0x33);
	st7796s_cmd(dbi, ret, 0xc2, 0xa7);
	st7796s_cmd(dbi, ret, 0xc5, 0x3c);
	st7796s_cmd(dbi, ret, 0xe0, 0xf0, 0x00, 0x02, 0x0a, 0x0d, 0x1d, 0x35,
		    0x55, 0x45, 0x3c, 0x17, 0x17, 0x18, 0x1b);
	st7796s_cmd(dbi, ret, 0xe1, 0xf0, 0x00, 0x02, 0x07, 0x06, 0x04, 0x2e,
		    0x44, 0x45, 0x0b, 0x17, 0x16, 0x18, 0x1b);
	st7796s_cmd(dbi, ret, 0xf0, 0x3c);
	st7796s_cmd(dbi, ret, 0xf0, 0x69);
	st7796s_cmd(dbi, ret, MIPI_DCS_SET_ADDRESS_MODE, 0x4c);
	st7796s_cmd(dbi, ret, MIPI_DCS_SET_PIXEL_FORMAT, 0x55);
	st7796s_cmd(dbi, ret, MIPI_DCS_SET_DISPLAY_ON);

	return ret;
}

static int t53c_init_high(struct mipi_dbi *dbi)
{
	int ret = 0;

	st7796s_cmd(dbi, ret, MIPI_DCS_SOFT_RESET);
	msleep(120);
	st7796s_cmd(dbi, ret, MIPI_DCS_EXIT_SLEEP_MODE);
	msleep(120);
	st7796s_cmd(dbi, ret, 0xf0, 0xc3);
	st7796s_cmd(dbi, ret, 0xf0, 0x96);
	st7796s_cmd(dbi, ret, MIPI_DCS_SET_ADDRESS_MODE, 0x4c);
	st7796s_cmd(dbi, ret, MIPI_DCS_SET_PIXEL_FORMAT, 0x55);
	st7796s_cmd(dbi, ret, 0xb0, 0x82);
	st7796s_cmd(dbi, ret, 0xb4, 0x02);
	st7796s_cmd(dbi, ret, 0xb5, 0x04, 0x02, 0x00, 0x10);
	st7796s_cmd(dbi, ret, 0xb6, 0xb0, 0x22, 0x3b);
	st7796s_cmd(dbi, ret, 0xe8, 0x40, 0x82, 0x07, 0x18, 0x27, 0x0a, 0xb6, 0x33);
	st7796s_cmd(dbi, ret, 0xc0, 0x80, 0x25);
	st7796s_cmd(dbi, ret, 0xc2, 0xa7);
	st7796s_cmd(dbi, ret, 0xc5, 0x30);
	st7796s_cmd(dbi, ret, 0xc6, 0x00);
	st7796s_cmd(dbi, ret, 0xe0, 0xf0, 0x03, 0x08, 0x0c, 0x0d, 0x19, 0x37,
		    0x44, 0x49, 0x2b, 0x16, 0x16, 0x1c, 0x20);
	st7796s_cmd(dbi, ret, 0xe1, 0xf0, 0x03, 0x08, 0x0c, 0x0d, 0x19, 0x37,
		    0x44, 0x49, 0x2b, 0x16, 0x16, 0x1c, 0x20);
	st7796s_cmd(dbi, ret, 0xf0, 0x3c);
	st7796s_cmd(dbi, ret, 0xf0, 0x69);
	msleep(120);
	st7796s_cmd(dbi, ret, MIPI_DCS_SET_DISPLAY_ON);

	return ret;
}

#define T53C_MODE(_clock, _hfp, _hsync, _hbp)				\
	.clock = (_clock),						\
	.hdisplay = 320,						\
	.hsync_start = 320 + (_hfp),					\
	.hsync_end = 320 + (_hfp) + (_hsync),				\
	.htotal = 320 + (_hfp) + (_hsync) + (_hbp),			\
	.vdisplay = 480,						\
	.vsync_start = 480 + 8,						\
	.vsync_end = 480 + 8 + 4,					\
	.vtotal = 480 + 8 + 4 + 4,					\
	.width_mm = 49,							\
	.height_mm = 73,						\
	.type = DRM_MODE_TYPE_DRIVER | DRM_MODE_TYPE_PREFERRED,		\
	.flags = DRM_MODE_FLAG_NVSYNC | DRM_MODE_FLAG_NHSYNC

/* In rising order of id_end; the last one takes every other reading. */
static const struct st7796s_glass t53c_glasses[] = {
	{
		.id_end = 340,
		.mode = { T53C_MODE(11000, 28, 10, 20) },
		.reset_ms = { 10, 10, 200 },
		.init = t53c_init_low,
	}, {
		.id_end = 850,
		.mode = { T53C_MODE(14000, 70, 50, 70) },
		.reset_ms = { 20, 40, 50 },
		.init = t53c_init_mid,
	}, {
		.mode = { T53C_MODE(14000, 70, 50, 70) },
		.reset_ms = { 10, 10, 200 },
		.init = t53c_init_high,
	},
};

static struct st7796s *to_st7796s(struct drm_panel *panel)
{
	return container_of(panel, struct st7796s, panel);
}

static int st7796s_prepare(struct drm_panel *panel)
{
	struct st7796s *st = to_st7796s(panel);
	const unsigned int *reset_ms = st->glass->reset_ms;

	gpiod_set_value_cansleep(st->reset, 0);
	msleep(reset_ms[0]);
	gpiod_set_value_cansleep(st->reset, 1);
	msleep(reset_ms[1]);
	gpiod_set_value_cansleep(st->reset, 0);
	msleep(reset_ms[2]);

	return st->glass->init(&st->dbi);
}

static int st7796s_unprepare(struct drm_panel *panel)
{
	struct st7796s *st = to_st7796s(panel);

	mipi_dbi_command(&st->dbi, MIPI_DCS_SET_DISPLAY_OFF);
	mipi_dbi_command(&st->dbi, MIPI_DCS_ENTER_SLEEP_MODE);
	msleep(120);

	return 0;
}

static int st7796s_get_modes(struct drm_panel *panel,
			     struct drm_connector *connector)
{
	static const u32 bus_format = MEDIA_BUS_FMT_RGB565_1X16;
	struct st7796s *st = to_st7796s(panel);

	connector->display_info.bpc = 6;
	connector->display_info.bus_flags = DRM_BUS_FLAG_DE_HIGH |
					    DRM_BUS_FLAG_PIXDATA_DRIVE_POSEDGE;
	drm_display_info_set_bus_formats(&connector->display_info, &bus_format, 1);
	drm_connector_set_panel_orientation(connector, st->orientation);

	return drm_connector_helper_get_modes_fixed(connector, &st->glass->mode);
}

static enum drm_panel_orientation st7796s_get_orientation(struct drm_panel *panel)
{
	return to_st7796s(panel)->orientation;
}

static const struct drm_panel_funcs st7796s_funcs = {
	.prepare = st7796s_prepare,
	.unprepare = st7796s_unprepare,
	.get_modes = st7796s_get_modes,
	.get_orientation = st7796s_get_orientation,
};

static int st7796s_probe(struct spi_device *spi)
{
	struct device *dev = &spi->dev;
	struct iio_channel *id_chan;
	struct st7796s *st;
	unsigned int i;
	int ret, id;

	st = devm_drm_panel_alloc(dev, struct st7796s, panel, &st7796s_funcs,
				  DRM_MODE_CONNECTOR_DPI);
	if (IS_ERR(st))
		return PTR_ERR(st);
	spi_set_drvdata(spi, st);

	/* The boot loader's picture stays until the first prepare. */
	st->reset = devm_gpiod_get(dev, "reset", GPIOD_OUT_LOW);
	if (IS_ERR(st->reset))
		return dev_err_probe(dev, PTR_ERR(st->reset), "no reset GPIO\n");

	id_chan = devm_iio_channel_get(dev, "panel-id");
	if (IS_ERR(id_chan))
		return dev_err_probe(dev, PTR_ERR(id_chan), "no panel ID channel\n");
	ret = iio_read_channel_raw(id_chan, &id);
	if (ret < 0)
		return dev_err_probe(dev, ret, "cannot read the panel ID\n");

	for (i = 0; i < ARRAY_SIZE(t53c_glasses) - 1; i++)
		if (id < t53c_glasses[i].id_end)
			break;
	st->glass = &t53c_glasses[i];
	dev_info(dev, "panel ID %d, variant %u\n", id, i);

	ret = drm_of_get_panel_orientation(dev->of_node, &st->orientation);
	if (ret)
		return dev_err_probe(dev, ret, "bad rotation\n");

	ret = mipi_dbi_spi_init(spi, &st->dbi, NULL);
	if (ret)
		return ret;

	ret = drm_panel_of_backlight(&st->panel);
	if (ret)
		return ret;

	drm_panel_add(&st->panel);

	return 0;
}

static void st7796s_remove(struct spi_device *spi)
{
	struct st7796s *st = spi_get_drvdata(spi);

	drm_panel_remove(&st->panel);
}

static const struct of_device_id st7796s_of_match[] = {
	{ .compatible = "yealink,t53c-lcd" },
	{ }
};
MODULE_DEVICE_TABLE(of, st7796s_of_match);

static const struct spi_device_id st7796s_ids[] = {
	{ "t53c-lcd" },
	{ }
};
MODULE_DEVICE_TABLE(spi, st7796s_ids);

static struct spi_driver st7796s_driver = {
	.probe = st7796s_probe,
	.remove = st7796s_remove,
	.id_table = st7796s_ids,
	.driver = {
		.name = "panel-sitronix-st7796s",
		.of_match_table = st7796s_of_match,
	},
};
module_spi_driver(st7796s_driver);

MODULE_DESCRIPTION("Sitronix ST7796S panel driver");
MODULE_LICENSE("GPL");
