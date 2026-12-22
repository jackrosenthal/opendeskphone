/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The DVF99 CSS's shared region: a control block at offset 0, then the
 * sample rings.  The CSS firmware's documentation gives the protocol.
 */
#ifndef __LINUX_REMOTEPROC_DVF99_CSS_H
#define __LINUX_REMOTEPROC_DVF99_CSS_H

#include <linux/types.h>

#define DVF99_CSS_MAGIC			0x4150444f
#define DVF99_CSS_VERSION		2

#define DVF99_CSS_STATE_FAULT		3

#define DVF99_CSS_CAPTURE1		0
#define DVF99_CSS_CAPTURE2		1
#define DVF99_CSS_PLAYBACK1		2
#define DVF99_CSS_PLAYBACK2		3
#define DVF99_CSS_SPEAKER		4
#define DVF99_CSS_STREAMS		5

/* One canceller a capture stream, DVF99_CSS_CAPTURE1 first */
#define DVF99_CSS_CANCELLERS		2
#define DVF99_CSS_PARAMS_WORDS		103

/* struct dvf99_css_canceller's mode: stock's "On" and "Non-linear" */
#define DVF99_CSS_EC_OFF		0
#define DVF99_CSS_EC_ON			0x8f
#define DVF99_CSS_EC_NONLINEAR		0xaf

/* struct dvf99_css_canceller's profile */
#define DVF99_CSS_EC_HANDSET		0
#define DVF99_CSS_EC_HEADSET		1
#define DVF99_CSS_EC_SPEAKER		2

struct dvf99_css_stream {
	__le32 offset;
	__le32 size;
	__le32 period;
	__le32 position;
};

struct dvf99_css_canceller {
	__le32 mode;
	__le32 reference;
	__le32 profile;
	__le32 generation;
	/* All zero for the profile's */
	__le32 params[DVF99_CSS_PARAMS_WORDS];
	/* The firmware's, from here */
	__le32 applied;
	__le32 status;
	__le32 erle;
	__le32 mic_snr;
	__le32 gain_lsp;
	__le32 blocks;
	__le32 overruns;
	__le32 cycles;
	__le32 cycles_max;
	__le32 reserved[4];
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
	struct dvf99_css_canceller cancellers[DVF99_CSS_CANCELLERS];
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

/*
 * 0 once the CSS runs firmware that has published its control block,
 * -EPROTO if the firmware's version is not DVF99_CSS_VERSION, or -EAGAIN.
 */
int dvf99_css_ready(struct dvf99_css *css);

/* Sets or, with NULL, clears the one client. */
void dvf99_css_set_client(struct dvf99_css *css,
			  struct dvf99_css_client *client);

#endif
