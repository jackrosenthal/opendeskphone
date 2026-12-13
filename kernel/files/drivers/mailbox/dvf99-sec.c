// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 SEC: the mailbox between the application core and the
 * CSS, with 64 one-word slots each way.  Channel n sends in slot n and
 * receives from slot n.
 */

#include <linux/bitops.h>
#include <linux/clk.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/mailbox_controller.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/reset.h>
#include <linux/spinlock.h>

#define SEC_TX_DATA(n)		(0x000 + 4 * (n))
#define SEC_RX_DATA(n)		(0x100 + 4 * (n))
/* Set while the CSS has yet to read the slot */
#define SEC_TX_PENDING(n)	(0x600 + 4 * ((n) / 32))
/* Set while the application core has yet to clear the slot; write 1 to clear */
#define SEC_RX_PENDING(n)	(0x640 + 4 * ((n) / 32))
#define SEC_RX_MASK(n)		(0x648 + 4 * ((n) / 32))
#define SEC_RX_CAUSE(n)		(0x658 + 4 * ((n) / 32))

#define SEC_SLOTS		64

struct dvf99_sec {
	struct mbox_controller mbox;
	struct mbox_chan chans[SEC_SLOTS];
	void __iomem *base;
	/* Serializes updates of the mask registers */
	spinlock_t lock;
};

static struct dvf99_sec *to_dvf99_sec(struct mbox_chan *chan)
{
	return container_of(chan->mbox, struct dvf99_sec, mbox);
}

static unsigned int dvf99_sec_slot(struct mbox_chan *chan)
{
	return chan - to_dvf99_sec(chan)->chans;
}

static int dvf99_sec_send_data(struct mbox_chan *chan, void *data)
{
	struct dvf99_sec *sec = to_dvf99_sec(chan);

	writel(*(u32 *)data, sec->base + SEC_TX_DATA(dvf99_sec_slot(chan)));
	return 0;
}

static bool dvf99_sec_last_tx_done(struct mbox_chan *chan)
{
	struct dvf99_sec *sec = to_dvf99_sec(chan);
	unsigned int n = dvf99_sec_slot(chan);

	return !(readl(sec->base + SEC_TX_PENDING(n)) & BIT(n % 32));
}

static void dvf99_sec_set_mask(struct mbox_chan *chan, bool enable)
{
	struct dvf99_sec *sec = to_dvf99_sec(chan);
	unsigned int n = dvf99_sec_slot(chan);
	unsigned long flags;
	u32 mask;

	spin_lock_irqsave(&sec->lock, flags);
	mask = readl(sec->base + SEC_RX_MASK(n));
	if (enable)
		mask |= BIT(n % 32);
	else
		mask &= ~BIT(n % 32);
	writel(mask, sec->base + SEC_RX_MASK(n));
	spin_unlock_irqrestore(&sec->lock, flags);
}

static int dvf99_sec_startup(struct mbox_chan *chan)
{
	dvf99_sec_set_mask(chan, true);
	return 0;
}

static void dvf99_sec_shutdown(struct mbox_chan *chan)
{
	dvf99_sec_set_mask(chan, false);
}

static const struct mbox_chan_ops dvf99_sec_ops = {
	.send_data = dvf99_sec_send_data,
	.last_tx_done = dvf99_sec_last_tx_done,
	.startup = dvf99_sec_startup,
	.shutdown = dvf99_sec_shutdown,
};

static irqreturn_t dvf99_sec_irq(int irq, void *dev_id)
{
	struct dvf99_sec *sec = dev_id;
	irqreturn_t ret = IRQ_NONE;
	unsigned int word, bit, n;
	unsigned long cause;
	u32 data;

	for (word = 0; word < SEC_SLOTS; word += 32) {
		cause = readl(sec->base + SEC_RX_CAUSE(word));
		for_each_set_bit(bit, &cause, 32) {
			n = word + bit;
			data = readl(sec->base + SEC_RX_DATA(n));
			writel(BIT(bit), sec->base + SEC_RX_PENDING(n));
			mbox_chan_received_data(&sec->chans[n], &data);
			ret = IRQ_HANDLED;
		}
	}

	return ret;
}

static int dvf99_sec_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct reset_control *rst;
	struct dvf99_sec *sec;
	struct clk *clk;
	int irq, ret;

	sec = devm_kzalloc(dev, sizeof(*sec), GFP_KERNEL);
	if (!sec)
		return -ENOMEM;
	spin_lock_init(&sec->lock);

	sec->base = devm_platform_ioremap_resource(pdev, 0);
	if (IS_ERR(sec->base))
		return PTR_ERR(sec->base);

	irq = platform_get_irq(pdev, 0);
	if (irq < 0)
		return irq;

	clk = devm_clk_get_enabled(dev, NULL);
	if (IS_ERR(clk))
		return dev_err_probe(dev, PTR_ERR(clk), "no clock\n");

	rst = devm_reset_control_get_exclusive_deasserted(dev, NULL);
	if (IS_ERR(rst))
		return dev_err_probe(dev, PTR_ERR(rst), "no reset\n");

	writel(0, sec->base + SEC_RX_MASK(0));
	writel(0, sec->base + SEC_RX_MASK(32));

	ret = devm_request_irq(dev, irq, dvf99_sec_irq, 0, dev_name(dev), sec);
	if (ret)
		return ret;

	sec->mbox.dev = dev;
	sec->mbox.chans = sec->chans;
	sec->mbox.num_chans = SEC_SLOTS;
	sec->mbox.ops = &dvf99_sec_ops;
	sec->mbox.txdone_poll = true;
	sec->mbox.txpoll_period = 1;

	return devm_mbox_controller_register(dev, &sec->mbox);
}

static const struct of_device_id dvf99_sec_of_match[] = {
	{ .compatible = "dspg,dvf99-sec" },
	{ }
};
MODULE_DEVICE_TABLE(of, dvf99_sec_of_match);

static struct platform_driver dvf99_sec_driver = {
	.probe = dvf99_sec_probe,
	.driver = {
		.name = "dvf99-sec",
		.of_match_table = dvf99_sec_of_match,
	},
};
module_platform_driver(dvf99_sec_driver);

MODULE_DESCRIPTION("DSP Group DVF99 SEC mailbox driver");
MODULE_LICENSE("GPL");
