// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 CSS PCM: audio through the CSS firmware's rings in the
 * CSS's shared region, with the CSS's doorbell as the period interrupt.
 *
 * Each firmware stream has a fixed ring.  DAI 0 plays to the DVF9A's DAC0
 * and captures from its ADC0, DAI 1 plays to DAC1 and captures from ADC1,
 * and DAI 2 plays to the loudspeaker and captures from ADC0.  All streams
 * run at one rate.
 */

#include <linux/bitops.h>
#include <linux/iopoll.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/remoteproc/dvf99_css.h>
#include <linux/soc/dspg/ccu.h>
#include <linux/spinlock.h>
#include <sound/pcm.h>
#include <sound/pcm_params.h>
#include <sound/soc.h>

#define DVF99_CSS_PCM_RATES	(SNDRV_PCM_RATE_8000 | SNDRV_PCM_RATE_16000)
#define DVF99_CSS_PCM_SAMPLE	2

/* The firmware stream of each DAI and direction */
static const u8 dvf99_css_pcm_streams[][2] = {
	{
		[SNDRV_PCM_STREAM_PLAYBACK] = DVF99_CSS_PLAYBACK1,
		[SNDRV_PCM_STREAM_CAPTURE] = DVF99_CSS_CAPTURE1,
	},
	{
		[SNDRV_PCM_STREAM_PLAYBACK] = DVF99_CSS_PLAYBACK2,
		[SNDRV_PCM_STREAM_CAPTURE] = DVF99_CSS_CAPTURE2,
	},
	{
		[SNDRV_PCM_STREAM_PLAYBACK] = DVF99_CSS_SPEAKER,
		[SNDRV_PCM_STREAM_CAPTURE] = DVF99_CSS_CAPTURE1,
	},
};

struct dvf99_css_pcm {
	struct device *dev;
	struct dvf99_css *css;
	struct dvf99_css_client client;
	struct dvf99_css_control *ctl;
	struct dspg_ccu *ccu;
	struct snd_dma_buffer rings[DVF99_CSS_STREAMS];
	/* Guards the fields below */
	spinlock_t lock;
	struct snd_pcm_substream *substreams[DVF99_CSS_STREAMS];
	/* What the host last wrote to the control block's enable */
	u32 enable;
	/* Streams past hw_params, which hold the rate */
	u32 rate_users;
	unsigned int rate;
};

#define to_dvf99_css_pcm(_client) \
	container_of(_client, struct dvf99_css_pcm, client)

static const struct snd_pcm_hardware dvf99_css_pcm_hardware = {
	.info = SNDRV_PCM_INFO_INTERLEAVED | SNDRV_PCM_INFO_BLOCK_TRANSFER,
	.formats = SNDRV_PCM_FMTBIT_S16_LE,
	.rates = DVF99_CSS_PCM_RATES,
	.rate_min = 8000,
	.rate_max = 16000,
	.channels_min = 1,
	.channels_max = 1,
	.period_bytes_min = DVF99_CSS_PCM_SAMPLE,
	.periods_min = 2,
	.periods_max = UINT_MAX,
};

static unsigned int dvf99_css_pcm_stream(struct snd_pcm_substream *substream)
{
	struct snd_soc_pcm_runtime *rtd = snd_soc_substream_to_rtd(substream);

	return dvf99_css_pcm_streams[snd_soc_rtd_to_cpu(rtd, 0)->id]
				    [substream->stream];
}

static int dvf99_css_pcm_open(struct snd_soc_component *component,
			      struct snd_pcm_substream *substream)
{
	struct dvf99_css_pcm *pcm = snd_soc_component_get_drvdata(component);
	struct snd_pcm_runtime *runtime = substream->runtime;
	unsigned int n = dvf99_css_pcm_stream(substream);
	struct snd_pcm_hardware hw = dvf99_css_pcm_hardware;
	unsigned int rate = 0;
	int ret;

	spin_lock_irq(&pcm->lock);
	if (pcm->substreams[n]) {
		spin_unlock_irq(&pcm->lock);
		return -EBUSY;
	}
	pcm->substreams[n] = substream;
	if (pcm->rate_users)
		rate = pcm->rate;
	spin_unlock_irq(&pcm->lock);

	hw.buffer_bytes_max = pcm->rings[n].bytes;
	hw.period_bytes_max = pcm->rings[n].bytes / 2;
	ret = snd_soc_set_runtime_hwparams(substream, &hw);
	if (!ret && rate)
		ret = snd_pcm_hw_constraint_single(runtime,
						   SNDRV_PCM_HW_PARAM_RATE, rate);
	if (ret < 0) {
		spin_lock_irq(&pcm->lock);
		pcm->substreams[n] = NULL;
		spin_unlock_irq(&pcm->lock);
		return ret;
	}

	snd_pcm_set_runtime_buffer(substream, &pcm->rings[n]);
	return 0;
}

static int dvf99_css_pcm_close(struct snd_soc_component *component,
			       struct snd_pcm_substream *substream)
{
	struct dvf99_css_pcm *pcm = snd_soc_component_get_drvdata(component);

	snd_pcm_set_runtime_buffer(substream, NULL);
	spin_lock_irq(&pcm->lock);
	pcm->substreams[dvf99_css_pcm_stream(substream)] = NULL;
	spin_unlock_irq(&pcm->lock);
	return 0;
}

static int dvf99_css_pcm_hw_params(struct snd_soc_component *component,
				   struct snd_pcm_substream *substream,
				   struct snd_pcm_hw_params *params)
{
	struct dvf99_css_pcm *pcm = snd_soc_component_get_drvdata(component);
	u32 bit = BIT(dvf99_css_pcm_stream(substream));
	unsigned int rate = params_rate(params);
	int ret = 0;

	spin_lock_irq(&pcm->lock);
	if (pcm->rate_users & ~bit && pcm->rate != rate) {
		ret = -EBUSY;
	} else {
		pcm->rate = rate;
		pcm->rate_users |= bit;
	}
	spin_unlock_irq(&pcm->lock);
	return ret;
}

static int dvf99_css_pcm_hw_free(struct snd_soc_component *component,
				 struct snd_pcm_substream *substream)
{
	struct dvf99_css_pcm *pcm = snd_soc_component_get_drvdata(component);

	spin_lock_irq(&pcm->lock);
	pcm->rate_users &= ~BIT(dvf99_css_pcm_stream(substream));
	spin_unlock_irq(&pcm->lock);
	return 0;
}

static int dvf99_css_pcm_prepare(struct snd_soc_component *component,
				 struct snd_pcm_substream *substream)
{
	struct dvf99_css_pcm *pcm = snd_soc_component_get_drvdata(component);
	struct snd_pcm_runtime *runtime = substream->runtime;
	unsigned int n = dvf99_css_pcm_stream(substream);
	struct dvf99_css_stream *stream = &pcm->ctl->streams[n];
	bool ready;
	u32 active;
	int ret;

	/* The CSS may be starting, or restarting after a crash. */
	if (read_poll_timeout(dvf99_css_ready, ready, ready, 1000, 500000,
			      false, pcm->css))
		return -ENODEV;

	/* Wait for the firmware to let go of the ring after a stop. */
	ret = read_poll_timeout(READ_ONCE, active, !(le32_to_cpu(active) & BIT(n)),
				100, 10000, false, pcm->ctl->active);
	if (ret) {
		dev_err(pcm->dev, "stream %u did not stop\n", n);
		return ret;
	}

	if (!le32_to_cpu(active))
		WRITE_ONCE(pcm->ctl->rate, cpu_to_le32(runtime->rate));
	WRITE_ONCE(stream->offset,
		   cpu_to_le32(pcm->rings[n].area - (u8 *)pcm->ctl));
	WRITE_ONCE(stream->size, cpu_to_le32(runtime->buffer_size));
	WRITE_ONCE(stream->period, cpu_to_le32(runtime->period_size));
	return 0;
}

static int dvf99_css_pcm_trigger(struct snd_soc_component *component,
				 struct snd_pcm_substream *substream, int cmd)
{
	struct dvf99_css_pcm *pcm = snd_soc_component_get_drvdata(component);
	u32 bit = BIT(dvf99_css_pcm_stream(substream));

	switch (cmd) {
	case SNDRV_PCM_TRIGGER_START:
	case SNDRV_PCM_TRIGGER_RESUME:
		spin_lock(&pcm->lock);
		pcm->enable |= bit;
		break;
	case SNDRV_PCM_TRIGGER_STOP:
	case SNDRV_PCM_TRIGGER_SUSPEND:
		spin_lock(&pcm->lock);
		pcm->enable &= ~bit;
		break;
	default:
		return -EINVAL;
	}

	/* The geometry from prepare goes out before the enable bit. */
	wmb();
	WRITE_ONCE(pcm->ctl->enable, cpu_to_le32(pcm->enable));
	spin_unlock(&pcm->lock);
	return 0;
}

static snd_pcm_uframes_t
dvf99_css_pcm_pointer(struct snd_soc_component *component,
		      struct snd_pcm_substream *substream)
{
	struct dvf99_css_pcm *pcm = snd_soc_component_get_drvdata(component);
	unsigned int n = dvf99_css_pcm_stream(substream);
	u32 pos;

	/* The position is stale until the firmware starts the stream. */
	if (!(le32_to_cpu(READ_ONCE(pcm->ctl->active)) & BIT(n)))
		return 0;

	pos = le32_to_cpu(READ_ONCE(pcm->ctl->streams[n].position));
	return pos < substream->runtime->buffer_size ? pos : 0;
}

static void dvf99_css_pcm_doorbell(struct dvf99_css_client *client)
{
	struct dvf99_css_pcm *pcm = to_dvf99_css_pcm(client);
	struct snd_pcm_substream *running[DVF99_CSS_STREAMS];
	unsigned long enable;
	unsigned int n;

	dspg_ccu_barrier(pcm->ccu);

	spin_lock(&pcm->lock);
	enable = pcm->enable;
	memcpy(running, pcm->substreams, sizeof(running));
	spin_unlock(&pcm->lock);

	/* A closed substream ignores this. */
	for_each_set_bit(n, &enable, DVF99_CSS_STREAMS)
		if (running[n])
			snd_pcm_period_elapsed(running[n]);
}

static void dvf99_css_pcm_stop(struct dvf99_css_client *client)
{
	struct dvf99_css_pcm *pcm = to_dvf99_css_pcm(client);
	struct snd_pcm_substream *open[DVF99_CSS_STREAMS];
	unsigned int n;

	spin_lock(&pcm->lock);
	memcpy(open, pcm->substreams, sizeof(open));
	spin_unlock(&pcm->lock);

	for (n = 0; n < DVF99_CSS_STREAMS; n++)
		if (open[n])
			snd_pcm_stop_xrun(open[n]);
}

static const struct snd_soc_component_driver dvf99_css_pcm_component = {
	.name = "dvf99-css-pcm",
	.open = dvf99_css_pcm_open,
	.close = dvf99_css_pcm_close,
	.hw_params = dvf99_css_pcm_hw_params,
	.hw_free = dvf99_css_pcm_hw_free,
	.prepare = dvf99_css_pcm_prepare,
	.trigger = dvf99_css_pcm_trigger,
	.pointer = dvf99_css_pcm_pointer,
};

#define DVF99_CSS_PCM_DAI_STREAM(_name)			\
	{						\
		.stream_name = _name,			\
		.channels_min = 1,			\
		.channels_max = 1,			\
		.rates = DVF99_CSS_PCM_RATES,		\
		.formats = SNDRV_PCM_FMTBIT_S16_LE,	\
	}

static struct snd_soc_dai_driver dvf99_css_pcm_dais[] = {
	{
		.name = "dvf99-css-voice0",
		.id = 0,
		.playback = DVF99_CSS_PCM_DAI_STREAM("Voice0 Playback"),
		.capture = DVF99_CSS_PCM_DAI_STREAM("Voice0 Capture"),
	},
	{
		.name = "dvf99-css-voice1",
		.id = 1,
		.playback = DVF99_CSS_PCM_DAI_STREAM("Voice1 Playback"),
		.capture = DVF99_CSS_PCM_DAI_STREAM("Voice1 Capture"),
	},
	{
		.name = "dvf99-css-speaker",
		.id = 2,
		.playback = DVF99_CSS_PCM_DAI_STREAM("Speaker Playback"),
		.capture = DVF99_CSS_PCM_DAI_STREAM("Speaker Capture"),
	},
};

static void dvf99_css_pcm_clear_client(void *data)
{
	dvf99_css_set_client(data, NULL);
}

static int dvf99_css_pcm_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct dvf99_css_pcm *pcm;
	phys_addr_t phys;
	size_t size, ring;
	void *region;
	unsigned int n;
	int ret;

	pcm = devm_kzalloc(dev, sizeof(*pcm), GFP_KERNEL);
	if (!pcm)
		return -ENOMEM;
	pcm->dev = dev;
	spin_lock_init(&pcm->lock);
	platform_set_drvdata(pdev, pcm);

	pcm->ccu = devm_dspg_ccu_get(dev);
	if (IS_ERR(pcm->ccu))
		return dev_err_probe(dev, PTR_ERR(pcm->ccu), "no CCU\n");

	pcm->css = dvf99_css_get(dev);
	region = dvf99_css_region(pcm->css, &phys, &size);
	pcm->ctl = region;

	/* Equal rings after the control block, aligned for the firmware */
	ring = rounddown((size - sizeof(*pcm->ctl)) / DVF99_CSS_STREAMS, 4);
	if (ring < 2 * DVF99_CSS_PCM_SAMPLE)
		return dev_err_probe(dev, -EINVAL, "shared region too small\n");
	for (n = 0; n < DVF99_CSS_STREAMS; n++) {
		size_t offset = sizeof(*pcm->ctl) + n * ring;

		pcm->rings[n].area = region + offset;
		pcm->rings[n].addr = phys + offset;
		pcm->rings[n].bytes = ring;
	}

	pcm->client.doorbell = dvf99_css_pcm_doorbell;
	pcm->client.stop = dvf99_css_pcm_stop;
	dvf99_css_set_client(pcm->css, &pcm->client);
	ret = devm_add_action_or_reset(dev, dvf99_css_pcm_clear_client,
				       pcm->css);
	if (ret)
		return ret;

	return devm_snd_soc_register_component(dev, &dvf99_css_pcm_component,
					       dvf99_css_pcm_dais,
					       ARRAY_SIZE(dvf99_css_pcm_dais));
}

static const struct platform_device_id dvf99_css_pcm_ids[] = {
	{ "dvf99-css-pcm" },
	{ }
};
MODULE_DEVICE_TABLE(platform, dvf99_css_pcm_ids);

static struct platform_driver dvf99_css_pcm_driver = {
	.probe = dvf99_css_pcm_probe,
	.id_table = dvf99_css_pcm_ids,
	.driver = {
		.name = "dvf99-css-pcm",
	},
};
module_platform_driver(dvf99_css_pcm_driver);

MODULE_DESCRIPTION("DSP Group DVF99 CSS PCM driver");
MODULE_LICENSE("GPL");
