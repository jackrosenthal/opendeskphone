// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group PLICU interrupt controller
 *
 * 64 sources split over two 32-bit register banks.  A source is either
 * active-high level or rising edge.  The "mask" registers of the hardware
 * are enable registers: a set bit lets the source through.
 */

#include <linux/bits.h>
#include <linux/init.h>
#include <linux/io.h>
#include <linux/irq.h>
#include <linux/irqchip.h>
#include <linux/irqdomain.h>
#include <linux/of.h>
#include <linux/of_address.h>
#include <linux/spinlock.h>

#include <asm/exception.h>

#define PLICU_NR_IRQS		64

#define PLICU_CLR_INT(b)	(0x00 + 4 * (b))
#define PLICU_EDGE(b)		(0x08 + 4 * (b))
#define PLICU_CAUSE(b)		(0x2c + 4 * (b))
#define PLICU_SET_MASK(b)	(0x3c + 4 * (b))
#define PLICU_CLR_MASK(b)	(0x44 + 4 * (b))

static void __iomem *plicu_base;
static struct irq_domain *plicu_domain;
static DEFINE_RAW_SPINLOCK(plicu_lock);

static inline unsigned int plicu_bank(struct irq_data *d)
{
	return d->hwirq / 32;
}

static inline u32 plicu_bit(struct irq_data *d)
{
	return BIT(d->hwirq % 32);
}

static void plicu_ack(struct irq_data *d)
{
	writel_relaxed(plicu_bit(d), plicu_base + PLICU_CLR_INT(plicu_bank(d)));
}

static void plicu_mask(struct irq_data *d)
{
	writel_relaxed(plicu_bit(d), plicu_base + PLICU_CLR_MASK(plicu_bank(d)));
}

static void plicu_unmask(struct irq_data *d)
{
	writel_relaxed(plicu_bit(d), plicu_base + PLICU_SET_MASK(plicu_bank(d)));
}

static int plicu_set_type(struct irq_data *d, unsigned int type)
{
	void __iomem *reg = plicu_base + PLICU_EDGE(plicu_bank(d));
	unsigned long flags;
	u32 val;

	switch (type & IRQ_TYPE_SENSE_MASK) {
	case IRQ_TYPE_EDGE_RISING:
	case IRQ_TYPE_LEVEL_HIGH:
		break;
	default:
		return -EINVAL;
	}

	raw_spin_lock_irqsave(&plicu_lock, flags);
	val = readl_relaxed(reg);
	if (type & IRQ_TYPE_EDGE_RISING)
		val |= plicu_bit(d);
	else
		val &= ~plicu_bit(d);
	writel_relaxed(val, reg);
	raw_spin_unlock_irqrestore(&plicu_lock, flags);

	if (type & IRQ_TYPE_EDGE_RISING)
		irq_set_handler_locked(d, handle_edge_irq);
	else
		irq_set_handler_locked(d, handle_level_irq);

	return IRQ_SET_MASK_OK;
}

static struct irq_chip plicu_chip = {
	.name		= "PLICU",
	.irq_ack	= plicu_ack,
	.irq_mask	= plicu_mask,
	.irq_unmask	= plicu_unmask,
	.irq_set_type	= plicu_set_type,
	.flags		= IRQCHIP_SKIP_SET_WAKE,
};

static int plicu_translate(struct irq_domain *d, struct irq_fwspec *fwspec,
			   unsigned long *hwirq, unsigned int *type)
{
	if (fwspec->param_count < 1 || fwspec->param[0] >= PLICU_NR_IRQS)
		return -EINVAL;

	*hwirq = fwspec->param[0];
	*type = fwspec->param_count > 1 ?
		fwspec->param[1] & IRQ_TYPE_SENSE_MASK : IRQ_TYPE_NONE;
	return 0;
}

static int plicu_alloc(struct irq_domain *d, unsigned int virq,
		       unsigned int nr_irqs, void *arg)
{
	struct irq_fwspec *fwspec = arg;
	irq_hw_number_t hwirq;
	unsigned int i, type;
	int ret;

	ret = plicu_translate(d, fwspec, &hwirq, &type);
	if (ret)
		return ret;

	for (i = 0; i < nr_irqs; i++) {
		irq_domain_set_info(d, virq + i, hwirq + i, &plicu_chip, NULL,
				    handle_level_irq, NULL, NULL);
		irq_set_probe(virq + i);
	}

	return 0;
}

static const struct irq_domain_ops plicu_domain_ops = {
	.translate	= plicu_translate,
	.alloc		= plicu_alloc,
	.free		= irq_domain_free_irqs_top,
};

static void __exception_irq_entry plicu_handle_irq(struct pt_regs *regs)
{
	unsigned int bank;
	u32 cause;

	do {
		for (bank = 0; bank < 2; bank++) {
			cause = readl_relaxed(plicu_base + PLICU_CAUSE(bank));
			if (cause)
				break;
		}
		if (!cause)
			break;
		generic_handle_domain_irq(plicu_domain, bank * 32 + __ffs(cause));
	} while (1);
}

static int __init plicu_of_init(struct device_node *node, struct device_node *parent)
{
	plicu_base = of_iomap(node, 0);
	if (!plicu_base)
		return -ENOMEM;

	writel_relaxed(~0U, plicu_base + PLICU_CLR_MASK(0));
	writel_relaxed(~0U, plicu_base + PLICU_CLR_MASK(1));
	writel_relaxed(0, plicu_base + PLICU_EDGE(0));
	writel_relaxed(0, plicu_base + PLICU_EDGE(1));
	writel_relaxed(~0U, plicu_base + PLICU_CLR_INT(0));
	writel_relaxed(~0U, plicu_base + PLICU_CLR_INT(1));

	plicu_domain = irq_domain_create_linear(of_fwnode_handle(node), PLICU_NR_IRQS,
						&plicu_domain_ops, NULL);
	if (!plicu_domain) {
		iounmap(plicu_base);
		return -ENOMEM;
	}

	set_handle_irq(plicu_handle_irq);
	return 0;
}
IRQCHIP_DECLARE(dspg_plicu, "dspg,plicu", plicu_of_init);
