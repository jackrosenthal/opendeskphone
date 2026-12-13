// SPDX-License-Identifier: GPL-2.0-only
/*
 * Backlight on a PWM output of the DSP Group DVF9A
 */

#include <linux/backlight.h>
#include <linux/bitfield.h>
#include <linux/bits.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/property.h>
#include <linux/regmap.h>

#define DVF9A_PWM_CLK_EN	0x1d
#define DVF9A_PWM_CLK_EN_MASK	GENMASK(3, 1)

#define DVF9A_PWM_PRESCALER_HI	GENMASK(1, 0)
#define DVF9A_PWM_MODULO	GENMASK(4, 2)
#define DVF9A_PWM_EN		BIT(5)
#define DVF9A_PWM_FORCE		BIT(6)

/* Period of 256 steps and the input clock divided by 256 */
#define DVF9A_BL_MODULO_256	7
#define DVF9A_BL_PRESCALER	255
#define DVF9A_BL_MAX		255
#define DVF9A_BL_DEFAULT	221

struct dvf9a_bl_regs {
	unsigned int ctrl;
	unsigned int duty;
	unsigned int cfg;
	unsigned int prescaler;
};

static const struct dvf9a_bl_regs dvf9a_bl_pwms[] = {
	{ .ctrl = 0x27, .duty = 0x47, .cfg = 0x49, .prescaler = 0x4a },
	{ .ctrl = 0x31, .duty = 0x48, .cfg = 0x4e, .prescaler = 0x4f },
};

struct dvf9a_bl {
	struct regmap *regmap;
	const struct dvf9a_bl_regs *regs;
};

static int dvf9a_bl_update_status(struct backlight_device *bd)
{
	struct dvf9a_bl *bl = bl_get_data(bd);
	int brightness = backlight_get_brightness(bd);
	int ret;

	ret = regmap_write(bl->regmap, bl->regs->duty, brightness);
	if (ret)
		return ret;

	return regmap_assign_bits(bl->regmap, bl->regs->ctrl, DVF9A_PWM_EN,
				  brightness);
}

static const struct backlight_ops dvf9a_bl_ops = {
	.options = BL_CORE_SUSPENDRESUME,
	.update_status = dvf9a_bl_update_status,
};

static int dvf9a_bl_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct backlight_properties props = {
		.type = BACKLIGHT_RAW,
		.max_brightness = DVF9A_BL_MAX,
	};
	struct backlight_device *bd;
	struct dvf9a_bl *bl;
	u32 brightness = DVF9A_BL_DEFAULT;
	u32 pwm = 0;
	int ret;

	bl = devm_kzalloc(dev, sizeof(*bl), GFP_KERNEL);
	if (!bl)
		return -ENOMEM;

	bl->regmap = dev_get_regmap(dev->parent, NULL);
	if (!bl->regmap)
		return -ENODEV;

	device_property_read_u32(dev, "dspg,pwm", &pwm);
	if (pwm >= ARRAY_SIZE(dvf9a_bl_pwms))
		return dev_err_probe(dev, -EINVAL, "invalid PWM %u\n", pwm);
	bl->regs = &dvf9a_bl_pwms[pwm];

	device_property_read_u32(dev, "default-brightness", &brightness);
	props.brightness = min(brightness, DVF9A_BL_MAX);

	ret = regmap_set_bits(bl->regmap, DVF9A_PWM_CLK_EN, DVF9A_PWM_CLK_EN_MASK);
	if (ret)
		return ret;

	ret = regmap_write(bl->regmap, bl->regs->cfg, 0);
	if (ret)
		return ret;

	ret = regmap_write(bl->regmap, bl->regs->ctrl,
			   FIELD_PREP(DVF9A_PWM_PRESCALER_HI, DVF9A_BL_PRESCALER >> 8) |
			   FIELD_PREP(DVF9A_PWM_MODULO, DVF9A_BL_MODULO_256));
	if (ret)
		return ret;

	ret = regmap_write(bl->regmap, bl->regs->prescaler,
			   DVF9A_BL_PRESCALER & 0xff);
	if (ret)
		return ret;

	bd = devm_backlight_device_register(dev, "dvf9a-bl", dev, bl,
					    &dvf9a_bl_ops, &props);
	if (IS_ERR(bd))
		return PTR_ERR(bd);

	platform_set_drvdata(pdev, bl);

	return backlight_update_status(bd);
}

static void dvf9a_bl_shutdown(struct platform_device *pdev)
{
	struct dvf9a_bl *bl = platform_get_drvdata(pdev);

	regmap_clear_bits(bl->regmap, bl->regs->ctrl,
			  DVF9A_PWM_EN | DVF9A_PWM_FORCE);
}

static const struct of_device_id dvf9a_bl_of_match[] = {
	{ .compatible = "dspg,dvf9a-backlight" },
	{ }
};
MODULE_DEVICE_TABLE(of, dvf9a_bl_of_match);

static struct platform_driver dvf9a_bl_driver = {
	.probe = dvf9a_bl_probe,
	.shutdown = dvf9a_bl_shutdown,
	.driver = {
		.name = "dvf9a-backlight",
		.of_match_table = dvf9a_bl_of_match,
	},
};
module_platform_driver(dvf9a_bl_driver);

MODULE_DESCRIPTION("DSP Group DVF9A backlight driver");
MODULE_LICENSE("GPL");
