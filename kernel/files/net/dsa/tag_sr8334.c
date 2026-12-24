// SPDX-License-Identifier: GPL-2.0
/*
 * Tag format of the SR8334, the Ethernet switch of some Yealink T5x phones
 *
 * The tag is the last four bytes of the frame, before the FCS:
 *
 *	0x99 0xaa 0x04 ports
 *
 * To the switch, `ports` is a mask of the ports that send the frame.  From
 * the switch, `ports` is taken as the number of the port that received the
 * frame.  No datasheet is public, and the stock driver does not say what the
 * switch really sends, so the tagger logs a tag with any other port.
 */

#include <linux/etherdevice.h>

#include "tag.h"

#define SR8334_NAME		"sr8334"

#define SR8334_TAG_LEN		4

static struct sk_buff *sr8334_xmit(struct sk_buff *skb, struct net_device *dev)
{
	u8 *tag;

	/* The conduit would include the tag in the checksum */
	if (skb->ip_summed == CHECKSUM_PARTIAL && skb_checksum_help(skb))
		return NULL;

	tag = skb_put(skb, SR8334_TAG_LEN);
	tag[0] = 0x99;
	tag[1] = 0xaa;
	tag[2] = 0x04;
	tag[3] = dsa_xmit_port_mask(skb, dev);

	return skb;
}

static struct sk_buff *sr8334_rcv(struct sk_buff *skb, struct net_device *dev)
{
	struct net_device *user;
	u8 *tag;

	if (skb_linearize(skb) || skb->len < SR8334_TAG_LEN)
		goto drop;

	tag = skb_tail_pointer(skb) - SR8334_TAG_LEN;
	user = dsa_conduit_find_user(dev, 0, tag[3]);
	if (!user) {
		if (net_ratelimit())
			netdev_warn(dev, "SR8334 tag with unknown port: %*ph\n",
				    SR8334_TAG_LEN, tag);
		goto drop;
	}

	if (pskb_trim_rcsum(skb, skb->len - SR8334_TAG_LEN))
		goto drop;

	skb->dev = user;

	return skb;

drop:
	kfree_skb(skb);
	return NULL;
}

static const struct dsa_device_ops sr8334_netdev_ops = {
	.name	= SR8334_NAME,
	.proto	= DSA_TAG_PROTO_SR8334,
	.xmit	= sr8334_xmit,
	.rcv	= sr8334_rcv,
	.needed_tailroom = SR8334_TAG_LEN,
};

MODULE_DESCRIPTION("DSA tag driver for SR8334 switches");
MODULE_LICENSE("GPL");
MODULE_ALIAS_DSA_TAG_DRIVER(DSA_TAG_PROTO_SR8334, SR8334_NAME);

module_dsa_tag_driver(sr8334_netdev_ops);
