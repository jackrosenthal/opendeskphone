// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 pin controller, GPIO controller, and external interrupt
 * controller.
 *
 * Each of the 160 pins is either a GPIO or belongs to its one peripheral
 * function.  Peripheral pad groups additionally need a pad-select bit in the
 * system configuration block.
 */

#include <linux/bitops.h>
#include <linux/gpio/driver.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/irq.h>
#include <linux/irqdomain.h>
#include <linux/mfd/syscon.h>
#include <linux/of.h>
#include <linux/of_irq.h>
#include <linux/platform_device.h>
#include <linux/regmap.h>
#include <linux/seq_file.h>
#include <linux/slab.h>
#include <linux/spinlock.h>

#include <linux/pinctrl/pinconf-generic.h>
#include <linux/pinctrl/pinconf.h>
#include <linux/pinctrl/pinctrl.h>
#include <linux/pinctrl/pinmux.h>

#include "core.h"
#include "pinconf.h"
#include "pinctrl-utils.h"

#define DVF99_NR_BANKS		5
#define DVF99_NR_PINS		(DVF99_NR_BANKS * 32)
#define DVF99_PADS_GROUP	DVF99_NR_PINS
#define DVF99_NR_PADS		64
#define DVF99_NR_EXTINTS	16

#define GPIO_BANK(n)		((n) / 32 * 0x60)
#define GPIO_DATA		0x00
#define GPIO_DATA_SET		0x04
#define GPIO_DATA_CLR		0x08
#define GPIO_DIR		0x0c
#define GPIO_DIR_OUT		0x10
#define GPIO_DIR_IN		0x14
#define GPIO_EN			0x18
#define GPIO_EN_SET		0x1c
#define GPIO_EN_CLR		0x20
#define GPIO_PULL_CTRL		0x24
#define GPIO_PULL_EN		0x28
#define GPIO_PULL_DIS		0x2c
#define GPIO_PULL_TYPE		0x30
#define GPIO_PULL_UP		0x34
#define GPIO_PULL_DOWN		0x38
#define GPIO_KEEP		0x3c
#define GPIO_OD			0x48
#define GPIO_OD_SET		0x4c
#define GPIO_OD_CLR		0x50

#define EXTINT_CFG		0x2a0
#define  EXTINT_POL_HIGH(n)	BIT(2 * (n))
#define  EXTINT_EDGE(n)		BIT(2 * (n) + 1)
#define EXTINT_EDGE_CLR		0x2ac

#define SYSCFG_SPCR(n)		(0x54 + 4 * (n))

#define DVF99_PIN_CONFIG_PAD	(PIN_CONFIG_END + 1)

#define DVF99_NO_PIN		0xff

/* Pin wired to each external interrupt; extint 8 is unknown. */
static const u8 dvf99_extint_pins[DVF99_NR_EXTINTS] = {
	16, 17, 18, 19,			/* A16..A19 */
	32 + 26,			/* B26 */
	64 + 28,			/* C28 */
	96 + 8, 96 + 9,			/* D8, D9 */
	DVF99_NO_PIN,
	96 + 24, 96 + 25,		/* D24, D25 */
	32 + 31,			/* B31 */
	128 + 6,			/* E6 */
	96 + 30, 96 + 31,		/* D30, D31 */
	32 + 11,			/* B11 */
};

static const char * const dvf99_functions[] = { "gpio", "periph" };

struct dvf99_pinctrl {
	struct device *dev;
	void __iomem *base;
	struct regmap *syscfg;
	struct pinctrl_dev *pctldev;
	struct pinctrl_desc desc;
	struct pinctrl_pin_desc pins[DVF99_NR_PINS];
	const char *groups[DVF99_NR_PINS];
	struct gpio_chip gc;
	struct irq_domain *domain;
	u32 parent_hwirq[DVF99_NR_EXTINTS];
	u16 both_edges;
	raw_spinlock_t lock;
};

static void dvf99_write_pin(struct dvf99_pinctrl *pctl, unsigned int reg,
			    unsigned int pin)
{
	writel(BIT(pin % 32), pctl->base + GPIO_BANK(pin) + reg);
}

static bool dvf99_read_pin(struct dvf99_pinctrl *pctl, unsigned int reg,
			   unsigned int pin)
{
	return readl(pctl->base + GPIO_BANK(pin) + reg) & BIT(pin % 32);
}

static int dvf99_get_groups_count(struct pinctrl_dev *pctldev)
{
	return DVF99_NR_PINS + 1;
}

static const char *dvf99_get_group_name(struct pinctrl_dev *pctldev,
					unsigned int group)
{
	struct dvf99_pinctrl *pctl = pinctrl_dev_get_drvdata(pctldev);

	return group == DVF99_PADS_GROUP ? "pads" : pctl->groups[group];
}

static int dvf99_get_group_pins(struct pinctrl_dev *pctldev,
				unsigned int group, const unsigned int **pins,
				unsigned int *npins)
{
	struct dvf99_pinctrl *pctl = pinctrl_dev_get_drvdata(pctldev);

	if (group == DVF99_PADS_GROUP) {
		*pins = NULL;
		*npins = 0;
	} else {
		*pins = &pctl->pins[group].number;
		*npins = 1;
	}

	return 0;
}

static int dvf99_dt_subnode_to_map(struct pinctrl_dev *pctldev,
				   struct device_node *np,
				   struct pinctrl_map **map,
				   unsigned int *reserved, unsigned int *num)
{
	unsigned long *configs = NULL, *pad_configs = NULL;
	unsigned int nconfigs = 0, i;
	const char *function = NULL, *pin;
	struct property *prop;
	int npins, npads, ret;
	u32 bit, val;

	npins = of_property_count_strings(np, "pins");
	if (npins < 0)
		npins = 0;
	npads = of_property_count_u32_elems(np, "dspg,pad-select");
	if (npads < 0)
		npads = 0;
	if (npads % 2) {
		dev_err(pctldev->dev, "%pOF: odd dspg,pad-select length\n", np);
		return -EINVAL;
	}
	npads /= 2;

	of_property_read_string(np, "function", &function);
	ret = pinconf_generic_parse_dt_config(np, pctldev, &configs, &nconfigs);
	if (ret)
		return ret;

	ret = pinctrl_utils_reserve_map(pctldev, map, reserved, num,
					npins * (!!function + !!nconfigs) +
					!!npads);
	if (ret)
		goto out;

	of_property_for_each_string(np, "pins", prop, pin) {
		if (function) {
			ret = pinctrl_utils_add_map_mux(pctldev, map, reserved,
							num, pin, function);
			if (ret)
				goto out;
		}
		if (nconfigs) {
			ret = pinctrl_utils_add_map_configs(pctldev, map,
					reserved, num, pin, configs, nconfigs,
					PIN_MAP_TYPE_CONFIGS_PIN);
			if (ret)
				goto out;
		}
	}

	if (npads) {
		pad_configs = kcalloc(npads, sizeof(*pad_configs), GFP_KERNEL);
		if (!pad_configs) {
			ret = -ENOMEM;
			goto out;
		}
		for (i = 0; i < npads; i++) {
			of_property_read_u32_index(np, "dspg,pad-select", 2 * i,
						   &bit);
			of_property_read_u32_index(np, "dspg,pad-select",
						   2 * i + 1, &val);
			if (bit >= DVF99_NR_PADS || val > 1) {
				dev_err(pctldev->dev,
					"%pOF: invalid pad select <%u %u>\n",
					np, bit, val);
				ret = -EINVAL;
				goto out;
			}
			pad_configs[i] = pinconf_to_config_packed(
				DVF99_PIN_CONFIG_PAD, bit << 1 | val);
		}
		ret = pinctrl_utils_add_map_configs(pctldev, map, reserved, num,
				"pads", pad_configs, npads,
				PIN_MAP_TYPE_CONFIGS_GROUP);
	}

out:
	kfree(pad_configs);
	kfree(configs);
	return ret;
}

static int dvf99_dt_node_to_map(struct pinctrl_dev *pctldev,
				struct device_node *np,
				struct pinctrl_map **map,
				unsigned int *num_maps)
{
	unsigned int reserved = 0;
	int ret;

	*map = NULL;
	*num_maps = 0;

	ret = dvf99_dt_subnode_to_map(pctldev, np, map, &reserved, num_maps);
	if (ret)
		goto err;

	for_each_available_child_of_node_scoped(np, child) {
		ret = dvf99_dt_subnode_to_map(pctldev, child, map, &reserved,
					      num_maps);
		if (ret)
			goto err;
	}

	return 0;

err:
	pinctrl_utils_free_map(pctldev, *map, *num_maps);
	return ret;
}

static const struct pinctrl_ops dvf99_pctl_ops = {
	.get_groups_count	= dvf99_get_groups_count,
	.get_group_name		= dvf99_get_group_name,
	.get_group_pins		= dvf99_get_group_pins,
	.dt_node_to_map		= dvf99_dt_node_to_map,
	.dt_free_map		= pinctrl_utils_free_map,
};

static int dvf99_get_functions_count(struct pinctrl_dev *pctldev)
{
	return ARRAY_SIZE(dvf99_functions);
}

static const char *dvf99_get_function_name(struct pinctrl_dev *pctldev,
					   unsigned int func)
{
	return dvf99_functions[func];
}

static int dvf99_get_function_groups(struct pinctrl_dev *pctldev,
				     unsigned int func,
				     const char * const **groups,
				     unsigned int *ngroups)
{
	struct dvf99_pinctrl *pctl = pinctrl_dev_get_drvdata(pctldev);

	*groups = pctl->groups;
	*ngroups = DVF99_NR_PINS;
	return 0;
}

static int dvf99_set_mux(struct pinctrl_dev *pctldev, unsigned int func,
			 unsigned int group)
{
	struct dvf99_pinctrl *pctl = pinctrl_dev_get_drvdata(pctldev);

	dvf99_write_pin(pctl, func ? GPIO_EN_CLR : GPIO_EN_SET, group);
	return 0;
}

static int dvf99_gpio_request_enable(struct pinctrl_dev *pctldev,
				     struct pinctrl_gpio_range *range,
				     unsigned int pin)
{
	struct dvf99_pinctrl *pctl = pinctrl_dev_get_drvdata(pctldev);

	dvf99_write_pin(pctl, GPIO_EN_SET, pin);
	return 0;
}

static const struct pinmux_ops dvf99_pmx_ops = {
	.get_functions_count	= dvf99_get_functions_count,
	.get_function_name	= dvf99_get_function_name,
	.get_function_groups	= dvf99_get_function_groups,
	.set_mux		= dvf99_set_mux,
	.gpio_request_enable	= dvf99_gpio_request_enable,
};

static int dvf99_pin_config_get(struct pinctrl_dev *pctldev, unsigned int pin,
				unsigned long *config)
{
	struct dvf99_pinctrl *pctl = pinctrl_dev_get_drvdata(pctldev);
	enum pin_config_param param = pinconf_to_config_param(*config);
	bool pull = dvf99_read_pin(pctl, GPIO_PULL_CTRL, pin);
	bool up = dvf99_read_pin(pctl, GPIO_PULL_TYPE, pin);
	bool od = dvf99_read_pin(pctl, GPIO_OD, pin);
	bool match;

	switch (param) {
	case PIN_CONFIG_BIAS_DISABLE:
		match = !pull;
		break;
	case PIN_CONFIG_BIAS_PULL_UP:
		match = pull && up;
		break;
	case PIN_CONFIG_BIAS_PULL_DOWN:
		match = pull && !up;
		break;
	case PIN_CONFIG_DRIVE_OPEN_DRAIN:
		match = od;
		break;
	case PIN_CONFIG_DRIVE_PUSH_PULL:
		match = !od;
		break;
	default:
		return -ENOTSUPP;
	}

	if (!match)
		return -EINVAL;

	*config = pinconf_to_config_packed(param, 1);
	return 0;
}

static int dvf99_pin_config_set(struct pinctrl_dev *pctldev, unsigned int pin,
				unsigned long *configs, unsigned int nconfigs)
{
	struct dvf99_pinctrl *pctl = pinctrl_dev_get_drvdata(pctldev);
	unsigned int i;

	for (i = 0; i < nconfigs; i++) {
		switch (pinconf_to_config_param(configs[i])) {
		case PIN_CONFIG_BIAS_DISABLE:
			dvf99_write_pin(pctl, GPIO_PULL_DIS, pin);
			break;
		case PIN_CONFIG_BIAS_PULL_UP:
			dvf99_write_pin(pctl, GPIO_PULL_UP, pin);
			dvf99_write_pin(pctl, GPIO_PULL_EN, pin);
			break;
		case PIN_CONFIG_BIAS_PULL_DOWN:
			dvf99_write_pin(pctl, GPIO_PULL_DOWN, pin);
			dvf99_write_pin(pctl, GPIO_PULL_EN, pin);
			break;
		case PIN_CONFIG_DRIVE_OPEN_DRAIN:
			dvf99_write_pin(pctl, GPIO_OD_SET, pin);
			break;
		case PIN_CONFIG_DRIVE_PUSH_PULL:
			dvf99_write_pin(pctl, GPIO_OD_CLR, pin);
			break;
		default:
			return -ENOTSUPP;
		}
	}

	return 0;
}

static int dvf99_pin_config_group_set(struct pinctrl_dev *pctldev,
				      unsigned int group,
				      unsigned long *configs,
				      unsigned int nconfigs)
{
	struct dvf99_pinctrl *pctl = pinctrl_dev_get_drvdata(pctldev);
	unsigned int i, arg, bit;
	int ret;

	if (group != DVF99_PADS_GROUP)
		return dvf99_pin_config_set(pctldev, group, configs, nconfigs);

	for (i = 0; i < nconfigs; i++) {
		if (pinconf_to_config_param(configs[i]) != DVF99_PIN_CONFIG_PAD)
			return -ENOTSUPP;

		arg = pinconf_to_config_argument(configs[i]);
		bit = arg >> 1;
		ret = regmap_assign_bits(pctl->syscfg, SYSCFG_SPCR(bit / 32),
					 BIT(bit % 32), arg & 1);
		if (ret)
			return ret;
	}

	return 0;
}

static const struct pinconf_ops dvf99_pconf_ops = {
	.is_generic		= true,
	.pin_config_get		= dvf99_pin_config_get,
	.pin_config_set		= dvf99_pin_config_set,
	.pin_config_group_set	= dvf99_pin_config_group_set,
};

static int dvf99_gpio_get_direction(struct gpio_chip *gc, unsigned int offset)
{
	struct dvf99_pinctrl *pctl = gpiochip_get_data(gc);

	return dvf99_read_pin(pctl, GPIO_DIR, offset) ? GPIO_LINE_DIRECTION_IN :
							 GPIO_LINE_DIRECTION_OUT;
}

/* A pull or keeper fights a push-pull driver, so drop the pull. */
static int dvf99_gpio_direction_input(struct gpio_chip *gc,
				      unsigned int offset)
{
	struct dvf99_pinctrl *pctl = gpiochip_get_data(gc);

	if (dvf99_read_pin(pctl, GPIO_KEEP, offset))
		dvf99_write_pin(pctl, GPIO_PULL_DIS, offset);
	dvf99_write_pin(pctl, GPIO_DIR_IN, offset);
	return 0;
}

static int dvf99_gpio_direction_output(struct gpio_chip *gc,
				       unsigned int offset, int value)
{
	struct dvf99_pinctrl *pctl = gpiochip_get_data(gc);

	if (!dvf99_read_pin(pctl, GPIO_OD, offset))
		dvf99_write_pin(pctl, GPIO_PULL_DIS, offset);
	dvf99_write_pin(pctl, value ? GPIO_DATA_SET : GPIO_DATA_CLR, offset);
	dvf99_write_pin(pctl, GPIO_DIR_OUT, offset);
	return 0;
}

static int dvf99_gpio_get(struct gpio_chip *gc, unsigned int offset)
{
	struct dvf99_pinctrl *pctl = gpiochip_get_data(gc);

	return dvf99_read_pin(pctl, GPIO_DATA, offset);
}

static int dvf99_gpio_set(struct gpio_chip *gc, unsigned int offset, int value)
{
	struct dvf99_pinctrl *pctl = gpiochip_get_data(gc);

	dvf99_write_pin(pctl, value ? GPIO_DATA_SET : GPIO_DATA_CLR, offset);
	return 0;
}

static int dvf99_gpio_xlate(struct gpio_chip *gc,
			    const struct of_phandle_args *spec, u32 *flags)
{
	unsigned int bank = spec->args[0], pin = spec->args[1];

	if (bank >= DVF99_NR_BANKS || pin >= 32)
		return -EINVAL;

	if (flags)
		*flags = spec->args[2];

	return bank * 32 + pin;
}

static int dvf99_gpio_add_pin_ranges(struct gpio_chip *gc)
{
	struct dvf99_pinctrl *pctl = gpiochip_get_data(gc);

	return gpiochip_add_pin_range(gc, dev_name(pctl->dev), 0, 0,
				      DVF99_NR_PINS);
}

static int dvf99_gpio_to_irq(struct gpio_chip *gc, unsigned int offset)
{
	struct dvf99_pinctrl *pctl = gpiochip_get_data(gc);
	struct irq_fwspec fwspec;
	unsigned int i;

	for (i = 0; i < DVF99_NR_EXTINTS; i++) {
		if (dvf99_extint_pins[i] != offset)
			continue;
		fwspec.fwnode = pctl->domain->fwnode;
		fwspec.param_count = 2;
		fwspec.param[0] = i;
		fwspec.param[1] = IRQ_TYPE_NONE;
		return irq_create_fwspec_mapping(&fwspec);
	}

	return -ENXIO;
}

static void dvf99_extint_set_polarity(struct dvf99_pinctrl *pctl,
				      unsigned int n, bool high, bool edge)
{
	u32 cfg;

	cfg = readl(pctl->base + EXTINT_CFG);
	cfg &= ~(EXTINT_POL_HIGH(n) | EXTINT_EDGE(n));
	if (high)
		cfg |= EXTINT_POL_HIGH(n);
	if (edge)
		cfg |= EXTINT_EDGE(n);
	writel(cfg, pctl->base + EXTINT_CFG);
}

/*
 * Both-edge triggering is emulated with a level trigger at the inactive
 * level, flipped after each interrupt.
 */
static void dvf99_extint_ack(struct irq_data *d)
{
	struct dvf99_pinctrl *pctl = irq_data_get_irq_chip_data(d);
	unsigned int n = irqd_to_hwirq(d);
	unsigned long flags;

	raw_spin_lock_irqsave(&pctl->lock, flags);
	writel(BIT(n), pctl->base + EXTINT_EDGE_CLR);
	if (pctl->both_edges & BIT(n))
		dvf99_extint_set_polarity(pctl, n,
			!dvf99_read_pin(pctl, GPIO_DATA, dvf99_extint_pins[n]),
			false);
	raw_spin_unlock_irqrestore(&pctl->lock, flags);
}

static int dvf99_extint_set_type(struct irq_data *d, unsigned int type)
{
	struct dvf99_pinctrl *pctl = irq_data_get_irq_chip_data(d);
	unsigned int n = irqd_to_hwirq(d);
	bool high, edge, both = false;
	unsigned long flags;

	switch (type & IRQ_TYPE_SENSE_MASK) {
	case IRQ_TYPE_EDGE_RISING:
		high = true;
		edge = true;
		break;
	case IRQ_TYPE_EDGE_FALLING:
		high = false;
		edge = true;
		break;
	case IRQ_TYPE_LEVEL_HIGH:
		high = true;
		edge = false;
		break;
	case IRQ_TYPE_LEVEL_LOW:
		high = false;
		edge = false;
		break;
	case IRQ_TYPE_EDGE_BOTH:
		if (dvf99_extint_pins[n] == DVF99_NO_PIN)
			return -EINVAL;
		high = !dvf99_read_pin(pctl, GPIO_DATA, dvf99_extint_pins[n]);
		edge = false;
		both = true;
		break;
	default:
		return -EINVAL;
	}

	raw_spin_lock_irqsave(&pctl->lock, flags);
	if (both)
		pctl->both_edges |= BIT(n);
	else
		pctl->both_edges &= ~BIT(n);
	dvf99_extint_set_polarity(pctl, n, high, edge);
	writel(BIT(n), pctl->base + EXTINT_EDGE_CLR);
	raw_spin_unlock_irqrestore(&pctl->lock, flags);

	irq_set_handler_locked(d, edge ? handle_edge_irq : handle_level_irq);

	return irq_chip_set_type_parent(d, IRQ_TYPE_LEVEL_HIGH);
}

static struct irq_chip dvf99_extint_chip = {
	.name			= "EXTINT",
	.irq_ack		= dvf99_extint_ack,
	.irq_mask		= irq_chip_mask_parent,
	.irq_unmask		= irq_chip_unmask_parent,
	.irq_set_type		= dvf99_extint_set_type,
	.flags			= IRQCHIP_SKIP_SET_WAKE,
};

static int dvf99_extint_alloc(struct irq_domain *domain, unsigned int virq,
			      unsigned int nr_irqs, void *arg)
{
	struct dvf99_pinctrl *pctl = domain->host_data;
	struct irq_fwspec *fwspec = arg;
	struct irq_fwspec parent_fwspec;
	irq_hw_number_t hwirq;
	unsigned int type;
	int ret;

	if (nr_irqs != 1)
		return -EINVAL;

	ret = irq_domain_translate_twocell(domain, fwspec, &hwirq, &type);
	if (ret)
		return ret;
	if (hwirq >= DVF99_NR_EXTINTS)
		return -EINVAL;

	parent_fwspec.fwnode = domain->parent->fwnode;
	parent_fwspec.param_count = 2;
	parent_fwspec.param[0] = pctl->parent_hwirq[hwirq];
	parent_fwspec.param[1] = IRQ_TYPE_LEVEL_HIGH;
	ret = irq_domain_alloc_irqs_parent(domain, virq, 1, &parent_fwspec);
	if (ret)
		return ret;

	return irq_domain_set_hwirq_and_chip(domain, virq, hwirq,
					     &dvf99_extint_chip, pctl);
}

static const struct irq_domain_ops dvf99_extint_domain_ops = {
	.translate	= irq_domain_translate_twocell,
	.alloc		= dvf99_extint_alloc,
	.free		= irq_domain_free_irqs_common,
};

static int dvf99_extint_init(struct dvf99_pinctrl *pctl)
{
	struct device_node *np = pctl->dev->of_node;
	struct irq_domain *parent_domain;
	struct device_node *parent;
	struct of_phandle_args args;
	unsigned int i;
	int ret;

	parent = of_irq_find_parent(np);
	if (!parent)
		return -ENXIO;
	parent_domain = irq_find_host(parent);
	of_node_put(parent);
	if (!parent_domain)
		return -EPROBE_DEFER;

	for (i = 0; i < DVF99_NR_EXTINTS; i++) {
		ret = of_irq_parse_one(np, i, &args);
		if (ret)
			return dev_err_probe(pctl->dev, ret,
					     "missing interrupt %u\n", i);
		of_node_put(args.np);
		pctl->parent_hwirq[i] = args.args[0];
	}

	writel(0, pctl->base + EXTINT_CFG);
	writel(GENMASK(DVF99_NR_EXTINTS - 1, 0), pctl->base + EXTINT_EDGE_CLR);

	pctl->domain = irq_domain_create_hierarchy(parent_domain, 0,
						   DVF99_NR_EXTINTS,
						   of_fwnode_handle(np),
						   &dvf99_extint_domain_ops,
						   pctl);
	if (!pctl->domain)
		return -ENOMEM;

	return 0;
}

static int dvf99_pinctrl_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct dvf99_pinctrl *pctl;
	unsigned int i;
	int ret;

	pctl = devm_kzalloc(dev, sizeof(*pctl), GFP_KERNEL);
	if (!pctl)
		return -ENOMEM;

	pctl->dev = dev;
	raw_spin_lock_init(&pctl->lock);
	platform_set_drvdata(pdev, pctl);

	pctl->base = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(pctl->base))
		return PTR_ERR(pctl->base);

	pctl->syscfg = syscon_regmap_lookup_by_phandle(dev->of_node,
						       "dspg,syscfg");
	if (IS_ERR(pctl->syscfg))
		return dev_err_probe(dev, PTR_ERR(pctl->syscfg),
				     "no syscfg\n");

	for (i = 0; i < DVF99_NR_PINS; i++) {
		pctl->groups[i] = devm_kasprintf(dev, GFP_KERNEL, "%c%u",
						 'A' + i / 32, i % 32);
		if (!pctl->groups[i])
			return -ENOMEM;
		pctl->pins[i].number = i;
		pctl->pins[i].name = pctl->groups[i];
	}

	pctl->desc.name = dev_name(dev);
	pctl->desc.owner = THIS_MODULE;
	pctl->desc.pins = pctl->pins;
	pctl->desc.npins = DVF99_NR_PINS;
	pctl->desc.pctlops = &dvf99_pctl_ops;
	pctl->desc.pmxops = &dvf99_pmx_ops;
	pctl->desc.confops = &dvf99_pconf_ops;

	ret = dvf99_extint_init(pctl);
	if (ret)
		return ret;

	ret = devm_pinctrl_register_and_init(dev, &pctl->desc, pctl,
					     &pctl->pctldev);
	if (ret)
		goto err_domain;

	ret = pinctrl_enable(pctl->pctldev);
	if (ret)
		goto err_domain;

	pctl->gc.label = dev_name(dev);
	pctl->gc.parent = dev;
	pctl->gc.owner = THIS_MODULE;
	pctl->gc.base = -1;
	pctl->gc.ngpio = DVF99_NR_PINS;
	pctl->gc.request = gpiochip_generic_request;
	pctl->gc.free = gpiochip_generic_free;
	pctl->gc.set_config = gpiochip_generic_config;
	pctl->gc.get_direction = dvf99_gpio_get_direction;
	pctl->gc.direction_input = dvf99_gpio_direction_input;
	pctl->gc.direction_output = dvf99_gpio_direction_output;
	pctl->gc.get = dvf99_gpio_get;
	pctl->gc.set = dvf99_gpio_set;
	pctl->gc.to_irq = dvf99_gpio_to_irq;
	pctl->gc.add_pin_ranges = dvf99_gpio_add_pin_ranges;
	pctl->gc.of_gpio_n_cells = 3;
	pctl->gc.of_xlate = dvf99_gpio_xlate;

	ret = devm_gpiochip_add_data(dev, &pctl->gc, pctl);
	if (ret)
		goto err_domain;

	return 0;

err_domain:
	irq_domain_remove(pctl->domain);
	return ret;
}

static const struct of_device_id dvf99_pinctrl_of_match[] = {
	{ .compatible = "dspg,pinctrl-dvf99" },
	{ }
};

static struct platform_driver dvf99_pinctrl_driver = {
	.probe	= dvf99_pinctrl_probe,
	.driver	= {
		.name			= "pinctrl-dvf99",
		.of_match_table		= dvf99_pinctrl_of_match,
		.suppress_bind_attrs	= true,
	},
};

static int __init dvf99_pinctrl_init(void)
{
	return platform_driver_register(&dvf99_pinctrl_driver);
}
arch_initcall(dvf99_pinctrl_init);
