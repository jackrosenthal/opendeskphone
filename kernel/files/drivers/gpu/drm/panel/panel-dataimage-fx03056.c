// SPDX-License-Identifier: GPL-2.0-only
/*
 * Data Image FX03056NDSSWBG01: a 320x240 TFT module with a parallel RGB
 * interface and an SPI port for its controller's registers, as in the
 * Polycom VVX 400, 401, 410, and 411 desk phones.
 *
 * Written from the behavior of the phones' stock kernel.  The module needs
 * one register write: register 0x01 (driver output control, which sets the
 * scan direction) = 0x2100.  The start bytes 0x70 (index) and 0x72 (data)
 * are those of the Himax HX8238-A, which the timings also fit, but the
 * controller is not confirmed.  The stock kernel writes the register again
 * every 5 s, presumably to restore it after an electrostatic discharge
 * resets the controller.
 */

#include <linux/delay.h>
#include <linux/devm-helpers.h>
#include <linux/media-bus-format.h>
#include <linux/module.h>
#include <linux/regulator/consumer.h>
#include <linux/spi/spi.h>
#include <linux/workqueue.h>

#include <drm/drm_connector.h>
#include <drm/drm_modes.h>
#include <drm/drm_panel.h>

#define FX03056_START_INDEX	0x70
#define FX03056_START_DATA	0x72

#define FX03056_DRIVER_OUTPUT	0x01
#define FX03056_DRIVER_OUTPUT_VAL	0x2100

#define FX03056_REFRESH_PERIOD	(5 * HZ)

struct fx03056 {
	struct drm_panel panel;
	struct spi_device *spi;
	struct regulator *supply;
	struct delayed_work refresh;
};

static inline struct fx03056 *to_fx03056(struct drm_panel *panel)
{
	return container_of(panel, struct fx03056, panel);
}

/* The index and the data each need their own chip select cycle. */
static int fx03056_write(struct fx03056 *ctx, u8 reg, u16 val)
{
	const u8 index[] = { FX03056_START_INDEX, 0, reg };
	const u8 data[] = { FX03056_START_DATA, val >> 8, val & 0xff };
	int ret;

	ret = spi_write_then_read(ctx->spi, index, sizeof(index), NULL, 0);
	if (ret)
		return ret;

	return spi_write_then_read(ctx->spi, data, sizeof(data), NULL, 0);
}

static int fx03056_init(struct fx03056 *ctx)
{
	return fx03056_write(ctx, FX03056_DRIVER_OUTPUT,
			     FX03056_DRIVER_OUTPUT_VAL);
}

static void fx03056_refresh(struct work_struct *work)
{
	struct fx03056 *ctx = container_of(to_delayed_work(work),
					   struct fx03056, refresh);
	int ret;

	ret = fx03056_init(ctx);
	if (ret)
		dev_err_ratelimited(&ctx->spi->dev,
				    "failed to refresh registers: %d\n", ret);

	schedule_delayed_work(&ctx->refresh, FX03056_REFRESH_PERIOD);
}

static int fx03056_prepare(struct drm_panel *panel)
{
	struct fx03056 *ctx = to_fx03056(panel);

	return ctx->supply ? regulator_enable(ctx->supply) : 0;
}

static int fx03056_unprepare(struct drm_panel *panel)
{
	struct fx03056 *ctx = to_fx03056(panel);

	return ctx->supply ? regulator_disable(ctx->supply) : 0;
}

static int fx03056_enable(struct drm_panel *panel)
{
	struct fx03056 *ctx = to_fx03056(panel);
	int ret;

	ret = fx03056_init(ctx);
	if (ret) {
		dev_err(&ctx->spi->dev, "failed to initialize: %d\n", ret);
		return ret;
	}

	schedule_delayed_work(&ctx->refresh, FX03056_REFRESH_PERIOD);

	/* The stock kernel's delay before the backlight comes on */
	msleep(50);

	return 0;
}

static int fx03056_disable(struct drm_panel *panel)
{
	struct fx03056 *ctx = to_fx03056(panel);

	cancel_delayed_work_sync(&ctx->refresh);

	return 0;
}

/* The stock kernel's timings: 73.9 Hz */
static const struct drm_display_mode fx03056_mode = {
	.clock = 8037,
	.hdisplay = 320,
	.hsync_start = 320 + 20,
	.hsync_end = 320 + 20 + 1,
	.htotal = 320 + 20 + 1 + 68,
	.vdisplay = 240,
	.vsync_start = 240 + 4,
	.vsync_end = 240 + 4 + 4,
	.vtotal = 240 + 4 + 4 + 18,
	.flags = DRM_MODE_FLAG_NHSYNC | DRM_MODE_FLAG_NVSYNC,
};

static int fx03056_get_modes(struct drm_panel *panel,
			     struct drm_connector *connector)
{
	static const u32 bus_format = MEDIA_BUS_FMT_RGB565_1X16;
	struct drm_display_mode *mode;

	mode = drm_mode_duplicate(connector->dev, &fx03056_mode);
	if (!mode)
		return -ENOMEM;

	drm_mode_set_name(mode);
	mode->type = DRM_MODE_TYPE_DRIVER | DRM_MODE_TYPE_PREFERRED;
	drm_mode_probed_add(connector, mode);

	drm_display_info_set_bus_formats(&connector->display_info,
					 &bus_format, 1);
	connector->display_info.bus_flags = DRM_BUS_FLAG_DE_LOW |
					    DRM_BUS_FLAG_PIXDATA_DRIVE_NEGEDGE;

	return 1;
}

static const struct drm_panel_funcs fx03056_funcs = {
	.prepare = fx03056_prepare,
	.unprepare = fx03056_unprepare,
	.enable = fx03056_enable,
	.disable = fx03056_disable,
	.get_modes = fx03056_get_modes,
};

static int fx03056_probe(struct spi_device *spi)
{
	struct device *dev = &spi->dev;
	struct fx03056 *ctx;
	int ret;

	ctx = devm_drm_panel_alloc(dev, struct fx03056, panel, &fx03056_funcs,
				   DRM_MODE_CONNECTOR_DPI);
	if (IS_ERR(ctx))
		return PTR_ERR(ctx);

	ctx->spi = spi;
	spi_set_drvdata(spi, ctx);

	ctx->supply = devm_regulator_get_optional(dev, "power");
	if (IS_ERR(ctx->supply)) {
		if (PTR_ERR(ctx->supply) != -ENODEV)
			return dev_err_probe(dev, PTR_ERR(ctx->supply),
					     "failed to get power supply\n");
		ctx->supply = NULL;
	}

	spi->bits_per_word = 8;
	ret = spi_setup(spi);
	if (ret)
		return dev_err_probe(dev, ret, "failed to set up SPI\n");

	ret = devm_delayed_work_autocancel(dev, &ctx->refresh, fx03056_refresh);
	if (ret)
		return ret;

	ret = drm_panel_of_backlight(&ctx->panel);
	if (ret)
		return ret;

	drm_panel_add(&ctx->panel);

	return 0;
}

static void fx03056_remove(struct spi_device *spi)
{
	struct fx03056 *ctx = spi_get_drvdata(spi);

	drm_panel_remove(&ctx->panel);
}

static const struct of_device_id fx03056_of_match[] = {
	{ .compatible = "dataimage,fx03056ndsswbg01" },
	{ }
};
MODULE_DEVICE_TABLE(of, fx03056_of_match);

static const struct spi_device_id fx03056_ids[] = {
	{ "fx03056ndsswbg01" },
	{ }
};
MODULE_DEVICE_TABLE(spi, fx03056_ids);

static struct spi_driver fx03056_driver = {
	.driver = {
		.name = "panel-dataimage-fx03056",
		.of_match_table = fx03056_of_match,
	},
	.id_table = fx03056_ids,
	.probe = fx03056_probe,
	.remove = fx03056_remove,
};
module_spi_driver(fx03056_driver);

MODULE_DESCRIPTION("Data Image FX03056NDSSWBG01 panel driver");
MODULE_LICENSE("GPL");
