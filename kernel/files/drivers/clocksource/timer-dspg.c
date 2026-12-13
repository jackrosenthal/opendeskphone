// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 timers
 *
 * Each timer is a 32-bit down counter in front of a /16 prescaler.  One
 * timer runs free as the clock source and sched_clock, another one
 * provides the clock event.
 */

#include <linux/bits.h>
#include <linux/clk.h>
#include <linux/clockchips.h>
#include <linux/clocksource.h>
#include <linux/init.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/of.h>
#include <linux/of_address.h>
#include <linux/of_irq.h>
#include <linux/reset.h>
#include <linux/sched_clock.h>
#include <linux/slab.h>

#define TMR_LOAD		0x00
#define TMR_VALUE		0x04
#define TMR_CTRL		0x08
#define TMR_INTCLR		0x0c

#define TMR_CTRL_ONESHOT	BIT(0)
#define TMR_CTRL_32BIT		BIT(1)
#define TMR_CTRL_DIV16		BIT(2)
#define TMR_CTRL_IE		BIT(5)
#define TMR_CTRL_PERIODIC	BIT(6)
#define TMR_CTRL_ENABLE		BIT(7)

#define TMR_CTRL_FREE		(TMR_CTRL_ENABLE | TMR_CTRL_PERIODIC | \
				 TMR_CTRL_DIV16 | TMR_CTRL_32BIT)
#define TMR_CTRL_TICK		(TMR_CTRL_ENABLE | TMR_CTRL_PERIODIC | TMR_CTRL_IE | \
				 TMR_CTRL_DIV16 | TMR_CTRL_32BIT)
#define TMR_CTRL_NEXT		(TMR_CTRL_ENABLE | TMR_CTRL_IE | TMR_CTRL_DIV16 | \
				 TMR_CTRL_32BIT | TMR_CTRL_ONESHOT)

struct dspg_clkevt {
	struct clock_event_device ced;
	void __iomem *base;
	unsigned long rate;
};

static void __iomem *dspg_cs_value;

static inline struct dspg_clkevt *to_dspg_clkevt(struct clock_event_device *ced)
{
	return container_of(ced, struct dspg_clkevt, ced);
}

static u64 notrace dspg_sched_read(void)
{
	return ~readl_relaxed(dspg_cs_value);
}

static int dspg_timer_shutdown(struct clock_event_device *ced)
{
	writel_relaxed(0, to_dspg_clkevt(ced)->base + TMR_CTRL);
	return 0;
}

static int dspg_timer_set_oneshot(struct clock_event_device *ced)
{
	void __iomem *base = to_dspg_clkevt(ced)->base;

	writel_relaxed(0, base + TMR_CTRL);
	writel_relaxed(~0U, base + TMR_LOAD);
	writel_relaxed(TMR_CTRL_NEXT, base + TMR_CTRL);
	return 0;
}

static int dspg_timer_set_periodic(struct clock_event_device *ced)
{
	struct dspg_clkevt *evt = to_dspg_clkevt(ced);

	writel_relaxed(0, evt->base + TMR_CTRL);
	writel_relaxed(DIV_ROUND_UP(evt->rate, HZ), evt->base + TMR_LOAD);
	writel_relaxed(TMR_CTRL_TICK, evt->base + TMR_CTRL);
	return 0;
}

static int dspg_timer_set_next_event(unsigned long delta, struct clock_event_device *ced)
{
	void __iomem *base = to_dspg_clkevt(ced)->base;

	writel_relaxed(delta, base + TMR_LOAD);
	writel_relaxed(TMR_CTRL_NEXT, base + TMR_CTRL);
	return 0;
}

static irqreturn_t dspg_timer_interrupt(int irq, void *dev_id)
{
	struct dspg_clkevt *evt = dev_id;

	writel_relaxed(0, evt->base + TMR_INTCLR);
	evt->ced.event_handler(&evt->ced);
	return IRQ_HANDLED;
}

static int __init dspg_timer_setup(struct device_node *np, void __iomem **base,
				   unsigned long *rate)
{
	struct reset_control *rst;
	struct clk *clk;
	int ret;

	rst = __fwnode_reset_control_get(of_fwnode_handle(np), NULL, 0,
					 RESET_CONTROL_OPTIONAL_SHARED);
	if (IS_ERR(rst))
		return PTR_ERR(rst);
	ret = reset_control_deassert(rst);
	if (ret)
		return ret;

	clk = of_clk_get(np, 0);
	if (IS_ERR(clk))
		return PTR_ERR(clk);
	ret = clk_prepare_enable(clk);
	if (ret) {
		clk_put(clk);
		return ret;
	}
	*rate = clk_get_rate(clk) / 16;

	*base = of_iomap(np, 0);
	if (!*base) {
		clk_disable_unprepare(clk);
		clk_put(clk);
		return -ENXIO;
	}
	return 0;
}

static int __init dspg_clocksource_init(struct device_node *np)
{
	unsigned long rate;
	void __iomem *base;
	int ret;

	ret = dspg_timer_setup(np, &base, &rate);
	if (ret)
		return ret;

	writel_relaxed(0, base + TMR_CTRL);
	writel_relaxed(~0U, base + TMR_LOAD);
	writel_relaxed(TMR_CTRL_FREE, base + TMR_CTRL);

	dspg_cs_value = base + TMR_VALUE;
	sched_clock_register(dspg_sched_read, 32, rate);
	return clocksource_mmio_init(base + TMR_VALUE, "dspg-tmr", rate, 300, 32,
				     clocksource_mmio_readl_down);
}
TIMER_OF_DECLARE(dspg_clocksource, "dspg,clocksource", dspg_clocksource_init);

static int __init dspg_clockevent_init(struct device_node *np)
{
	struct dspg_clkevt *evt;
	int irq, ret;

	evt = kzalloc(sizeof(*evt), GFP_KERNEL);
	if (!evt)
		return -ENOMEM;

	ret = dspg_timer_setup(np, &evt->base, &evt->rate);
	if (ret)
		goto err_free;

	writel_relaxed(0, evt->base + TMR_CTRL);
	writel_relaxed(0, evt->base + TMR_INTCLR);

	irq = irq_of_parse_and_map(np, 0);
	if (!irq) {
		ret = -EINVAL;
		goto err_free;
	}

	evt->ced.name = "dspg-tmr";
	evt->ced.features = CLOCK_EVT_FEAT_PERIODIC | CLOCK_EVT_FEAT_ONESHOT;
	evt->ced.rating = 300;
	evt->ced.irq = irq;
	evt->ced.cpumask = cpu_possible_mask;
	evt->ced.set_state_shutdown = dspg_timer_shutdown;
	evt->ced.set_state_oneshot = dspg_timer_set_oneshot;
	evt->ced.set_state_periodic = dspg_timer_set_periodic;
	evt->ced.tick_resume = dspg_timer_shutdown;
	evt->ced.set_next_event = dspg_timer_set_next_event;

	ret = request_irq(irq, dspg_timer_interrupt, IRQF_TIMER, "dspg-tmr", evt);
	if (ret)
		goto err_free;

	clockevents_config_and_register(&evt->ced, evt->rate, 3, 0xfffffff0);
	return 0;

err_free:
	kfree(evt);
	return ret;
}
TIMER_OF_DECLARE(dspg_clockevent, "dspg,clockevent", dspg_clockevent_init);
