/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The DVF99 CSS's shared region: a control block at offset 0, then the
 * sample rings.  The CSS firmware's documentation gives the protocol.
 */
#ifndef __LINUX_REMOTEPROC_DVF99_CSS_H
#define __LINUX_REMOTEPROC_DVF99_CSS_H

#include <linux/types.h>

#define DVF99_CSS_MAGIC			0x4150444f
#define DVF99_CSS_VERSION		1

#define DVF99_CSS_STATE_FAULT		3

#define DVF99_CSS_CAPTURE1		0
#define DVF99_CSS_CAPTURE2		1
#define DVF99_CSS_PLAYBACK1		2
#define DVF99_CSS_PLAYBACK2		3
#define DVF99_CSS_SPEAKER		4
#define DVF99_CSS_STREAMS		5

struct dvf99_css_stream {
	__le32 offset;
	__le32 size;
	__le32 period;
	__le32 position;
};

struct dvf99_css_control {
	__le32 magic;
	__le32 version;
	__le32 state;
	__le32 fault;
	__le32 fault_address;
	__le32 frames;
	__le32 active;
	__le32 error;
	__le32 rate;
	__le32 enable;
	__le32 reserved[2];
	struct dvf99_css_stream streams[DVF99_CSS_STREAMS];
};

struct dvf99_css;

struct dvf99_css_client {
	/* On each doorbell, in interrupt context */
	void (*doorbell)(struct dvf99_css_client *client);
	/* Before the CSS stops */
	void (*stop)(struct dvf99_css_client *client);
};

/* The CSS that made @dev, a child device of the CSS */
struct dvf99_css *dvf99_css_get(struct device *dev);

/*
 * The shared region, mapped write-combined; the control block is at the
 * returned address.
 */
void *dvf99_css_region(struct dvf99_css *css, phys_addr_t *phys, size_t *size);

/* Whether the CSS runs firmware that has published its control block */
bool dvf99_css_ready(struct dvf99_css *css);

/* Sets or, with NULL, clears the one client. */
void dvf99_css_set_client(struct dvf99_css *css,
			  struct dvf99_css_client *client);

#endif
