// SPDX-License-Identifier: GPL-2.0-only
/*
 * DRM driver for the UltraChip UC1698u on an 8080 8-bit bus, driving the
 * 208x104 grayscale glass of the Polycom VVX 300, 301, 310, and 311.  The
 * bus is bit-banged on GPIOs on the VVX 300 and 310, and is the BCMRING
 * parallel interface (PIF) with GPIO control lines on the VVX 301 and 311.
 *
 * Written from the behavior of the stock VVX 300 and 301 kernels (Linux
 * 2.6.27.18, uc1698_display_panel_init and its panel operations) and the
 * UC1698u data sheet.  The UC1698u is a 160x128 RGB controller; on this glass, each
 * segment drives one gray pixel, so one column address holds three pixels.
 */

#include <linux/backlight.h>
#include <linux/bcmring-pif.h>
#include <linux/bits.h>
#include <linux/delay.h>
#include <linux/gpio/consumer.h>
#include <linux/lcd.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/platform_device.h>
#include <linux/property.h>

#include <drm/clients/drm_client_setup.h>
#include <drm/drm_atomic.h>
#include <drm/drm_atomic_helper.h>
#include <drm/drm_connector.h>
#include <drm/drm_damage_helper.h>
#include <drm/drm_drv.h>
#include <drm/drm_fbdev_shmem.h>
#include <drm/drm_format_helper.h>
#include <drm/drm_fourcc.h>
#include <drm/drm_framebuffer.h>
#include <drm/drm_print.h>
#include <drm/drm_gem_atomic_helper.h>
#include <drm/drm_gem_framebuffer_helper.h>
#include <drm/drm_gem_shmem_helper.h>
#include <drm/drm_modes.h>
#include <drm/drm_probe_helper.h>
#include <drm/drm_rect.h>

#define UC1698_WIDTH		208
#define UC1698_HEIGHT		104
/* Three pixels per column address; the last one holds two past the edge. */
#define UC1698_STRIDE		210
#define UC1698_FIRST_CA		29
/* A gray of 31 is white: the init sequence turns inverse display on. */
#define UC1698_WHITE		31
#define UC1698_INVALID		0xff

#define UC1698_SET_CA_LSB(ca)	(0x00 | ((ca) & 0xf))
#define UC1698_SET_CA_MSB(ca)	(0x10 | ((ca) >> 4))
#define UC1698_SET_PM		0x81
#define UC1698_SET_RA_LSB(ra)	(0x60 | ((ra) & 0xf))
#define UC1698_SET_RA_MSB(ra)	(0x70 | ((ra) >> 4))
/* Set Display Enable with DC[2] clear: sleep */
#define UC1698_SLEEP		0xae

#define UC1698_DEFAULT_PM	0x3a
#define UC1698_MAX_PM		255

/* D0-D7, CD, and WR, in the order of the values written to them */
#define UC1698_BUS_LINES	10
#define UC1698_CD_BIT		8
#define UC1698_WR_BIT		9

/* The PIF address takes CD in bit 0. */
#define UC1698_PIF_MAX_ADDR	0x3e

struct uc1698;

struct uc1698_bus {
	/* Writes @len bytes with CD at @cd: 0 for commands, 1 for display data */
	int (*write)(struct uc1698 *uc, bool cd, const u8 *buf, size_t len);
};

struct uc1698 {
	struct drm_device drm;
	struct drm_plane plane;
	struct drm_crtc crtc;
	struct drm_encoder encoder;
	struct drm_connector connector;

	const struct uc1698_bus *bus;
	/* The GPIO bus */
	struct gpio_desc *lines[UC1698_BUS_LINES];
	/* The PIF bus, and its address for commands */
	struct bcmring_pif *pif;
	u8 addr;
	struct gpio_desc *dc;
	struct gpio_desc *wr;
	struct gpio_desc *cs;
	struct backlight_device *backlight;
	struct drm_display_mode mode;

	/* Serializes the bus, contrast, and enabled */
	struct mutex lock;
	bool enabled;
	unsigned int contrast;

	/* The frame in 8-bit gray, UC1698_WIDTH bytes a row */
	u8 *gray;
	/* The panel's pixels in 5-bit gray, UC1698_STRIDE bytes a row */
	u8 *shadow;
	/* One row in the controller's format */
	u8 *row;
};

static struct uc1698 *drm_to_uc1698(struct drm_device *drm)
{
	return container_of(drm, struct uc1698, drm);
}

/*
 * Each byte takes two writes of GPIO bank 0: D[7:0], CD, and WR low
 * together, since the controller latches the byte and CD on the rising edge
 * of WR, and then WR high.
 */
static int uc1698_gpio_write(struct uc1698 *uc, bool cd, const u8 *buf,
			     size_t len)
{
	unsigned long values;
	int ret = 0;
	size_t i;

	for (i = 0; i < len && !ret; i++) {
		values = buf[i] | BIT(UC1698_WR_BIT);
		if (cd)
			values |= BIT(UC1698_CD_BIT);
		ret = gpiod_set_array_value_cansleep(UC1698_BUS_LINES, uc->lines,
						     NULL, &values);
		if (!ret)
			ret = gpiod_set_value_cansleep(uc->wr, 0);
	}

	return ret;
}

static const struct uc1698_bus uc1698_gpio_bus = {
	.write = uc1698_gpio_write,
};

/*
 * As the stock kernel writes a byte: CD on its GPIO and on PIF address bit
 * 0, and WR raised while the PIF write runs.  The controller latches on
 * that edge of WR, and the PIF drives the data from the start of the write.
 */
static int uc1698_pif_write(struct uc1698 *uc, bool cd, const u8 *buf,
			    size_t len)
{
	int ret;
	size_t i;

	gpiod_set_value_cansleep(uc->dc, cd);
	for (i = 0; i < len; i++) {
		gpiod_set_value_cansleep(uc->wr, 1);
		ret = bcmring_pif_write_start(uc->pif, uc->addr | cd, buf[i]);
		gpiod_set_value_cansleep(uc->wr, 0);
		if (ret)
			return ret;
		ret = bcmring_pif_wait(uc->pif);
		if (ret)
			return ret;
	}

	return 0;
}

static const struct uc1698_bus uc1698_pif_bus = {
	.write = uc1698_pif_write,
};

/* CS stays low for the whole transfer. */
static int uc1698_write(struct uc1698 *uc, bool cd, const u8 *buf, size_t len)
{
	int ret;

	gpiod_set_value_cansleep(uc->cs, 1);
	ret = uc->bus->write(uc, cd, buf, len);
	gpiod_set_value_cansleep(uc->cs, 0);

	return ret;
}

static int uc1698_command(struct uc1698 *uc, const u8 *cmd, size_t len)
{
	return uc1698_write(uc, false, cmd, len);
}

/* Writes pixels x1 to x2 of row y from the shadow; x1 and x2 are multiples of 3. */
static int uc1698_write_span(struct uc1698 *uc, unsigned int y,
			     unsigned int x1, unsigned int x2)
{
	unsigned int ca = UC1698_FIRST_CA + x1 / 3;
	const u8 cmd[] = {
		UC1698_SET_RA_LSB(y),
		UC1698_SET_RA_MSB(y),
		UC1698_SET_CA_LSB(ca),
		UC1698_SET_CA_MSB(ca),
	};
	const u8 *g = uc->shadow + y * UC1698_STRIDE;
	u8 *d = uc->row;
	unsigned int x;
	int ret;

	/*
	 * 64K color mode, 5-6-5: the red and blue fields take a gray, and the
	 * green field takes 2 x gray, as stock writes them.
	 */
	for (x = x1; x < x2; x += 3) {
		*d++ = g[x] << 3 | g[x + 1] >> 2;
		*d++ = (g[x + 1] & 3) << 6 | g[x + 2];
	}

	ret = uc1698_command(uc, cmd, ARRAY_SIZE(cmd));
	if (ret)
		return ret;

	return uc1698_write(uc, true, uc->row, d - uc->row);
}

/* Writes the rows of @clip whose pixels differ from the panel's. */
static int uc1698_flush(struct uc1698 *uc, const struct drm_rect *clip)
{
	unsigned int x, y;
	int ret;

	for (y = clip->y1; y < clip->y2; y++) {
		const u8 *src = uc->gray + y * UC1698_WIDTH;
		u8 *dst = uc->shadow + y * UC1698_STRIDE;
		int first = -1, last = -1;

		for (x = clip->x1; x < clip->x2; x++) {
			u8 g = src[x] >> 3;

			if (dst[x] == g)
				continue;
			dst[x] = g;
			if (first < 0)
				first = x;
			last = x;
		}
		if (first < 0)
			continue;

		ret = uc1698_write_span(uc, y, rounddown(first, 3),
					roundup(last + 1, 3));
		if (ret)
			return ret;
	}

	return 0;
}

static void uc1698_invalidate(struct uc1698 *uc)
{
	unsigned int y;

	for (y = 0; y < UC1698_HEIGHT; y++)
		memset(uc->shadow + y * UC1698_STRIDE, UC1698_INVALID,
		       UC1698_WIDTH);
}

static int uc1698_power_on(struct uc1698 *uc)
{
	static const u8 reset[] = { 0xe2 };
	static const u8 setup[] = {
		0x24,		/* temperature compensation: TC = 0 */
		0x2b,		/* power control: internal VLCD, 13-22 nF */
		0x32, 0xd8,	/* not in the data sheet; stock sends both */
		0xc2,		/* LCD mapping: MX = 1 */
		0xc8, 0x10,	/* N-line inversion: 11 lines */
		0xa2,		/* line rate: 37.0 klps in 32-shade mode */
		0xd0,		/* color pattern: BGR */
		0x8d,		/* RAM address control: wrap, column first */
		0xd6,		/* color mode: 64K, 5-6-5 */
		0xe9,		/* bias ratio: 10 */
	};
	const u8 enable[] = {
		/* stock's PM is 0x30; this one is the contrast setting */
		UC1698_SET_PM, uc->contrast,
		0xf1, 0x67,	/* COM end: 104 rows */
		0xf4, 0x00,	/* window start column */
		0xf5, 0x00,	/* window start row */
		0xf6, 0x67,	/* window end column, as stock */
		0xf7, 0x46,	/* window end row, as stock */
		0xa7,		/* inverse display */
		0xaf,		/* display on, 32-shade mode, green enhance off */
	};
	int ret;

	ret = uc1698_command(uc, reset, ARRAY_SIZE(reset));
	if (ret)
		return ret;
	msleep(20);

	ret = uc1698_command(uc, setup, ARRAY_SIZE(setup));
	if (ret)
		return ret;
	msleep(20);

	ret = uc1698_command(uc, enable, ARRAY_SIZE(enable));
	if (ret)
		return ret;
	/* The data sheet asks for 5-10 ms of quiet after the charge pump starts. */
	fsleep(10000);

	return 0;
}

static int uc1698_lcd_get_contrast(struct lcd_device *lcd)
{
	struct uc1698 *uc = lcd_get_data(lcd);

	guard(mutex)(&uc->lock);
	return uc->contrast;
}

static int uc1698_lcd_set_contrast(struct lcd_device *lcd, int contrast)
{
	struct uc1698 *uc = lcd_get_data(lcd);
	u8 cmd[] = { UC1698_SET_PM, contrast };

	if (contrast < 0 || contrast > UC1698_MAX_PM)
		return -EINVAL;

	guard(mutex)(&uc->lock);
	uc->contrast = contrast;
	if (!uc->enabled)
		return 0;

	return uc1698_command(uc, cmd, ARRAY_SIZE(cmd));
}

static const struct lcd_ops uc1698_lcd_ops = {
	.get_contrast = uc1698_lcd_get_contrast,
	.set_contrast = uc1698_lcd_set_contrast,
};

static const u32 uc1698_formats[] = {
	DRM_FORMAT_XRGB8888,
	DRM_FORMAT_R8,
};

static int uc1698_plane_atomic_check(struct drm_plane *plane,
				     struct drm_atomic_commit *state)
{
	struct drm_plane_state *plane_state = drm_atomic_get_new_plane_state(state, plane);
	struct drm_crtc_state *crtc_state = NULL;

	if (plane_state->crtc)
		crtc_state = drm_atomic_get_new_crtc_state(state, plane_state->crtc);

	return drm_atomic_helper_check_plane_state(plane_state, crtc_state,
						   DRM_PLANE_NO_SCALING,
						   DRM_PLANE_NO_SCALING,
						   false, false);
}

static void uc1698_plane_atomic_update(struct drm_plane *plane,
				       struct drm_atomic_commit *state)
{
	struct uc1698 *uc = drm_to_uc1698(plane->dev);
	struct drm_plane_state *plane_state = drm_atomic_get_new_plane_state(state, plane);
	struct drm_plane_state *old_state = drm_atomic_get_old_plane_state(state, plane);
	struct drm_shadow_plane_state *shadow = to_drm_shadow_plane_state(plane_state);
	struct drm_framebuffer *fb = plane_state->fb;
	unsigned int pitch = UC1698_WIDTH;
	struct drm_rect src_clip, clip;
	struct iosys_map dst;
	int idx, ret = 0;

	if (!fb || !plane_state->crtc || !plane_state->crtc->state->active)
		return;

	if (!drm_atomic_helper_damage_merged(old_state, plane_state, &src_clip))
		return;

	/* Damage is in framebuffer coordinates; the gray frame is not. */
	clip = src_clip;
	drm_rect_translate(&clip, -(plane_state->src.x1 >> 16),
			   -(plane_state->src.y1 >> 16));

	if (!drm_dev_enter(&uc->drm, &idx))
		return;

	mutex_lock(&uc->lock);

	iosys_map_set_vaddr(&dst, uc->gray + clip.y1 * UC1698_WIDTH + clip.x1);
	if (fb->format->format == DRM_FORMAT_R8)
		drm_fb_memcpy(&dst, &pitch, shadow->data, fb, &src_clip);
	else
		drm_fb_xrgb8888_to_gray8(&dst, &pitch, shadow->data, fb,
					 &src_clip, &shadow->fmtcnv_state);

	if (uc->enabled)
		ret = uc1698_flush(uc, &clip);

	mutex_unlock(&uc->lock);

	if (ret)
		drm_err_once(&uc->drm, "Update failed: %d\n", ret);

	drm_dev_exit(idx);
}

static const struct drm_plane_helper_funcs uc1698_plane_helper_funcs = {
	DRM_GEM_SHADOW_PLANE_HELPER_FUNCS,
	.atomic_check = uc1698_plane_atomic_check,
	.atomic_update = uc1698_plane_atomic_update,
};

static const struct drm_plane_funcs uc1698_plane_funcs = {
	.update_plane = drm_atomic_helper_update_plane,
	.disable_plane = drm_atomic_helper_disable_plane,
	.destroy = drm_plane_cleanup,
	DRM_GEM_SHADOW_PLANE_FUNCS,
};

static enum drm_mode_status uc1698_crtc_mode_valid(struct drm_crtc *crtc,
						   const struct drm_display_mode *mode)
{
	struct uc1698 *uc = drm_to_uc1698(crtc->dev);

	return drm_crtc_helper_mode_valid_fixed(crtc, mode, &uc->mode);
}

static int uc1698_crtc_atomic_check(struct drm_crtc *crtc,
				    struct drm_atomic_commit *state)
{
	struct drm_crtc_state *crtc_state = drm_atomic_get_new_crtc_state(state, crtc);
	int ret;

	if (crtc_state->enable) {
		ret = drm_atomic_helper_check_crtc_primary_plane(crtc_state);
		if (ret)
			return ret;
	}

	return drm_atomic_add_affected_planes(state, crtc);
}

/*
 * Planes are updated before the CRTC is enabled, so the gray frame is up to
 * date here.
 */
static void uc1698_crtc_atomic_enable(struct drm_crtc *crtc,
				      struct drm_atomic_commit *state)
{
	struct uc1698 *uc = drm_to_uc1698(crtc->dev);
	struct drm_rect full = DRM_RECT_INIT(0, 0, UC1698_WIDTH, UC1698_HEIGHT);
	int idx, ret;

	if (!drm_dev_enter(&uc->drm, &idx))
		return;

	mutex_lock(&uc->lock);
	ret = uc1698_power_on(uc);
	if (!ret) {
		uc1698_invalidate(uc);
		ret = uc1698_flush(uc, &full);
	}
	uc->enabled = !ret;
	mutex_unlock(&uc->lock);

	if (ret)
		drm_err(&uc->drm, "Power-on failed: %d\n", ret);
	else
		backlight_enable(uc->backlight);

	drm_dev_exit(idx);
}

static void uc1698_crtc_atomic_disable(struct drm_crtc *crtc,
				       struct drm_atomic_commit *state)
{
	struct uc1698 *uc = drm_to_uc1698(crtc->dev);
	static const u8 cmd[] = { UC1698_SLEEP };

	/* Not guarded by drm_dev_enter(), so that unbinding turns the panel off */
	backlight_disable(uc->backlight);

	guard(mutex)(&uc->lock);
	uc->enabled = false;
	uc1698_command(uc, cmd, ARRAY_SIZE(cmd));
}

static const struct drm_crtc_helper_funcs uc1698_crtc_helper_funcs = {
	.mode_valid = uc1698_crtc_mode_valid,
	.atomic_check = uc1698_crtc_atomic_check,
	.atomic_enable = uc1698_crtc_atomic_enable,
	.atomic_disable = uc1698_crtc_atomic_disable,
};

static const struct drm_crtc_funcs uc1698_crtc_funcs = {
	.atomic_create_state = drm_atomic_helper_crtc_create_state,
	.destroy = drm_crtc_cleanup,
	.set_config = drm_atomic_helper_set_config,
	.page_flip = drm_atomic_helper_page_flip,
	.atomic_duplicate_state = drm_atomic_helper_crtc_duplicate_state,
	.atomic_destroy_state = drm_atomic_helper_crtc_destroy_state,
};

static const struct drm_encoder_funcs uc1698_encoder_funcs = {
	.destroy = drm_encoder_cleanup,
};

static int uc1698_connector_get_modes(struct drm_connector *connector)
{
	struct uc1698 *uc = drm_to_uc1698(connector->dev);

	return drm_connector_helper_get_modes_fixed(connector, &uc->mode);
}

static const struct drm_connector_helper_funcs uc1698_connector_helper_funcs = {
	.get_modes = uc1698_connector_get_modes,
};

static const struct drm_connector_funcs uc1698_connector_funcs = {
	.reset = drm_atomic_helper_connector_reset,
	.fill_modes = drm_helper_probe_single_connector_modes,
	.destroy = drm_connector_cleanup,
	.atomic_duplicate_state = drm_atomic_helper_connector_duplicate_state,
	.atomic_destroy_state = drm_atomic_helper_connector_destroy_state,
};

static const struct drm_mode_config_funcs uc1698_mode_config_funcs = {
	.fb_create = drm_gem_fb_create_with_dirty,
	.atomic_check = drm_atomic_helper_check,
	.atomic_commit = drm_atomic_helper_commit,
};

static int uc1698_pipe_init(struct uc1698 *uc)
{
	struct drm_device *drm = &uc->drm;
	int ret;

	ret = drmm_mode_config_init(drm);
	if (ret)
		return ret;

	drm->mode_config.funcs = &uc1698_mode_config_funcs;
	drm->mode_config.min_width = UC1698_WIDTH;
	drm->mode_config.max_width = UC1698_WIDTH;
	drm->mode_config.min_height = UC1698_HEIGHT;
	drm->mode_config.max_height = UC1698_HEIGHT;
	drm->mode_config.preferred_depth = 24;

	ret = drm_universal_plane_init(drm, &uc->plane, 0, &uc1698_plane_funcs,
				       uc1698_formats, ARRAY_SIZE(uc1698_formats),
				       NULL, DRM_PLANE_TYPE_PRIMARY, NULL);
	if (ret)
		return ret;
	drm_plane_helper_add(&uc->plane, &uc1698_plane_helper_funcs);
	drm_plane_enable_fb_damage_clips(&uc->plane);

	ret = drm_crtc_init_with_planes(drm, &uc->crtc, &uc->plane, NULL,
					&uc1698_crtc_funcs, NULL);
	if (ret)
		return ret;
	drm_crtc_helper_add(&uc->crtc, &uc1698_crtc_helper_funcs);

	ret = drm_encoder_init(drm, &uc->encoder, &uc1698_encoder_funcs,
			       DRM_MODE_ENCODER_NONE, NULL);
	if (ret)
		return ret;
	uc->encoder.possible_crtcs = drm_crtc_mask(&uc->crtc);

	ret = drm_connector_init(drm, &uc->connector, &uc1698_connector_funcs,
				 DRM_MODE_CONNECTOR_Unknown);
	if (ret)
		return ret;
	drm_connector_helper_add(&uc->connector, &uc1698_connector_helper_funcs);

	return drm_connector_attach_encoder(&uc->connector, &uc->encoder);
}

DEFINE_DRM_GEM_FOPS(uc1698_fops);

static const struct drm_driver uc1698_drm_driver = {
	.driver_features	= DRIVER_GEM | DRIVER_MODESET | DRIVER_ATOMIC,
	.fops			= &uc1698_fops,
	DRM_GEM_SHMEM_DRIVER_OPS,
	DRM_FBDEV_SHMEM_DRIVER_OPS,
	.name			= "uc1698",
	.desc			= "UltraChip UC1698",
	.major			= 1,
	.minor			= 0,
};

static int uc1698_get_gpio_bus(struct uc1698 *uc, struct device *dev)
{
	struct gpio_descs *db;
	unsigned int i;

	/* The stock driver's idle levels: the data lines high */
	db = devm_gpiod_get_array(dev, "db", GPIOD_OUT_HIGH);
	if (IS_ERR(db))
		return dev_err_probe(dev, PTR_ERR(db), "Failed to get data GPIOs\n");
	if (db->ndescs != 8)
		return dev_err_probe(dev, -EINVAL, "Need 8 data GPIOs, not %u\n",
				     db->ndescs);
	for (i = 0; i < 8; i++)
		uc->lines[i] = db->desc[i];
	uc->lines[UC1698_CD_BIT] = uc->dc;
	uc->lines[UC1698_WR_BIT] = uc->wr;
	uc->bus = &uc1698_gpio_bus;

	return 0;
}

static int uc1698_get_bus(struct uc1698 *uc, struct device *dev)
{
	struct gpio_desc *reset;
	u32 addr;
	int ret;

	/* The stock driver's idle levels: CD low, the rest high */
	uc->dc = devm_gpiod_get(dev, "dc", GPIOD_OUT_LOW);
	if (IS_ERR(uc->dc))
		return dev_err_probe(dev, PTR_ERR(uc->dc), "Failed to get D/C GPIO\n");

	uc->wr = devm_gpiod_get(dev, "wr", GPIOD_OUT_LOW);
	if (IS_ERR(uc->wr))
		return dev_err_probe(dev, PTR_ERR(uc->wr), "Failed to get WR GPIO\n");

	uc->cs = devm_gpiod_get(dev, "cs", GPIOD_OUT_LOW);
	if (IS_ERR(uc->cs))
		return dev_err_probe(dev, PTR_ERR(uc->cs), "Failed to get CS GPIO\n");

	/* The stock VVX 301 kernel's reset, at registration */
	reset = devm_gpiod_get_optional(dev, "reset", GPIOD_OUT_HIGH);
	if (IS_ERR(reset))
		return dev_err_probe(dev, PTR_ERR(reset), "Failed to get reset GPIO\n");
	if (reset) {
		msleep(10);
		gpiod_set_value_cansleep(reset, 0);
		msleep(100);
	}

	uc->pif = bcmring_pif_get(dev);
	if (IS_ERR(uc->pif))
		return uc1698_get_gpio_bus(uc, dev);

	ret = device_property_read_u32(dev, "reg", &addr);
	if (ret)
		return dev_err_probe(dev, ret, "Failed to get the PIF address\n");
	if (addr > UC1698_PIF_MAX_ADDR || addr & 1)
		return dev_err_probe(dev, -EINVAL, "Bad PIF address %#x\n", addr);
	uc->addr = addr;
	uc->bus = &uc1698_pif_bus;

	return 0;
}

static int uc1698_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct lcd_device *lcd;
	u32 width_mm, height_mm;
	const char *name;
	struct drm_device *drm;
	struct uc1698 *uc;
	int ret;

	uc = devm_drm_dev_alloc(dev, &uc1698_drm_driver, struct uc1698, drm);
	if (IS_ERR(uc))
		return PTR_ERR(uc);
	drm = &uc->drm;
	uc->contrast = UC1698_DEFAULT_PM;

	ret = devm_mutex_init(dev, &uc->lock);
	if (ret)
		return ret;

	ret = uc1698_get_bus(uc, dev);
	if (ret)
		return ret;

	ret = device_property_read_u32(dev, "width-mm", &width_mm);
	if (!ret)
		ret = device_property_read_u32(dev, "height-mm", &height_mm);
	if (ret)
		return dev_err_probe(dev, ret, "Failed to get the panel size\n");
	uc->mode = (struct drm_display_mode) {
		DRM_SIMPLE_MODE(UC1698_WIDTH, UC1698_HEIGHT, width_mm, height_mm),
	};

	uc->backlight = devm_of_find_backlight(dev);
	if (IS_ERR(uc->backlight))
		return dev_err_probe(dev, PTR_ERR(uc->backlight),
				     "Failed to get backlight\n");

	uc->gray = devm_kmalloc(dev, UC1698_WIDTH * UC1698_HEIGHT, GFP_KERNEL);
	uc->shadow = devm_kmalloc(dev, UC1698_STRIDE * UC1698_HEIGHT, GFP_KERNEL);
	uc->row = devm_kmalloc(dev, UC1698_STRIDE / 3 * 2, GFP_KERNEL);
	if (!uc->gray || !uc->shadow || !uc->row)
		return -ENOMEM;
	memset(uc->gray, 0xff, UC1698_WIDTH * UC1698_HEIGHT);
	/* The padding is never invalidated; stock writes it white too. */
	memset(uc->shadow, UC1698_WHITE, UC1698_STRIDE * UC1698_HEIGHT);

	/* The node's name, so that the name is the same on either bus */
	name = devm_kasprintf(dev, GFP_KERNEL, "%pOFn", dev->of_node);
	if (!name)
		return -ENOMEM;
	lcd = devm_lcd_device_register(dev, name, dev, uc, &uc1698_lcd_ops);
	if (IS_ERR(lcd))
		return dev_err_probe(dev, PTR_ERR(lcd),
				     "Failed to register LCD device\n");
	lcd->props.max_contrast = UC1698_MAX_PM;

	ret = uc1698_pipe_init(uc);
	if (ret)
		return ret;

	drm_mode_config_reset(drm);

	ret = drm_dev_register(drm, 0);
	if (ret)
		return ret;

	platform_set_drvdata(pdev, drm);

	drm_client_setup(drm, NULL);

	return 0;
}

static void uc1698_remove(struct platform_device *pdev)
{
	struct drm_device *drm = platform_get_drvdata(pdev);

	drm_dev_unplug(drm);
	drm_atomic_helper_shutdown(drm);
}

static void uc1698_shutdown(struct platform_device *pdev)
{
	drm_atomic_helper_shutdown(platform_get_drvdata(pdev));
}

static const struct of_device_id uc1698_of_match[] = {
	{ .compatible = "ultrachip,uc1698" },
	{ }
};
MODULE_DEVICE_TABLE(of, uc1698_of_match);

static struct platform_driver uc1698_driver = {
	.driver = {
		.name = "uc1698",
		.of_match_table = uc1698_of_match,
	},
	.probe = uc1698_probe,
	.remove = uc1698_remove,
	.shutdown = uc1698_shutdown,
};
module_platform_driver(uc1698_driver);

MODULE_DESCRIPTION("UltraChip UC1698 DRM driver");
MODULE_LICENSE("GPL");
