// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF9A audio codec: the analog front end of the DVF9A, with two
 * ADCs, two DACs, four input amplifiers, four output amplifiers, and a
 * class-D loudspeaker amplifier.  The CSS moves the samples; this driver
 * routes and powers the analog paths.
 */

#include <linux/bits.h>
#include <linux/mod_devicetable.h>
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/property.h>
#include <linux/regmap.h>
#include <sound/soc.h>
#include <sound/tlv.h>

#define DVF9A_VERSION		0x00
#define DVF9A_AFEDIGC1		0x05
#define DVF9A_AFEDIGC2		0x06
#define DVF9A_AMPOUTTHD1	0x0a
#define DVF9A_AMPOUTTHD2	0x0b
#define DVF9A_AFEAMPEN		0x0e
#define DVF9A_AFECFG1		0x0f
#define DVF9A_AFECFG2		0x10
#define DVF9A_AFEIN1		0x11
#define DVF9A_AFEOUTGC0		0x12
#define DVF9A_AFEOUTGC1		0x13
#define DVF9A_AFESIGC1		0x14
#define DVF9A_AFESIGC2		0x15
#define DVF9A_AMPOUTSEL1	0x16
#define DVF9A_LQSD_CFG1		0x17
#define DVF9A_LQSD_CFG2		0x18
#define DVF9A_AMPOUTSEL2	0x22
#define DVF9A_DACGC		0x26
#define DVF9A_DACMUTE		0x28
#define DVF9A_AFEMIC0_SHORT	0x51
#define DVF9A_AFEMIC1_SHORT	0x52
#define DVF9A_DCLS_ANA_CTRL	0x6a
#define  DVF9A_DCLS_EN_SHIFT	0
#define  DVF9A_DCLS_SUP_MODE	BIT(6)
#define DVF9A_DCLS_ANA_CFG	0x84
#define DVF9A_AFEICTRL1		0x94
#define DVF9A_AFEICTRL2		0x96

/* Versions above this have the later register map. */
#define DVF9A_VERSION_V2_MAX	0xa0

/*
 * VREF at VCCA/2 and both microphone supplies on, current limited; the ADCs
 * and DACs on; the default bias currents and output thresholds.
 */
static const struct reg_sequence dvf9a_codec_init[] = {
	{ DVF9A_AFECFG1, 0x8f },
	{ DVF9A_AFECFG2, 0x04 },
	{ DVF9A_AFEMIC0_SHORT, 0 },
	{ DVF9A_AFEICTRL1, 0xaaaa },
	{ DVF9A_AFEICTRL2, 0xaaaa },
	{ DVF9A_LQSD_CFG1, 0xf0 },
	{ DVF9A_LQSD_CFG2, 0 },
	{ DVF9A_DACGC, 0x44 },
	{ DVF9A_DACMUTE, 0 },
	{ DVF9A_AMPOUTTHD1, 0xaa },
	{ DVF9A_AMPOUTTHD2, 0xaa },
};

static const struct reg_sequence dvf9a_codec_init_v2[] = {
	{ DVF9A_AFEMIC1_SHORT, 0 },
	{ DVF9A_DCLS_ANA_CFG, 0x5da4 },
};

/* The class-D amplifier driving the loudspeaker without an output filter */
static const struct reg_sequence dvf9a_codec_filterless_v2[] = {
	{ 0x9a, 0x0427 },
	{ 0x9e, 0x0f30 },
};

static const struct reg_sequence dvf9a_codec_filterless_v10[] = {
	{ DVF9A_DCLS_ANA_CFG, 0xbb1f },
	{ 0xa0, 0x05ff },
	{ 0xa2, 0x588f },
};

static const char * const dvf9a_adc0_texts[] = {
	"SINGIN0", "SINGIN1", "DIFFIN0", "DIFFIN1", "SINGIN0-SINGIN1", "DAC0",
	"Mute VREF", "Mute Float",
};

static const char * const dvf9a_adc1_texts[] = {
	"SINGIN0", "SINGIN1", "DIFFIN0", "DIFFIN1", "SINGIN0-SINGIN1",
	"VREF Offset", "Mute VREF", "Mute Float",
};

/* Sources of AMPOUT0 and AMPOUT2 */
static const char * const dvf9a_ampout_even_texts[] = {
	"DAC0", "DAC1", "DAC0 Inverted", "DAC1 Inverted", "SINGIN0", "DIFFIN0",
	"DIFFIN1", "Mute",
};

/* Sources of AMPOUT1 and AMPOUT3 */
static const char * const dvf9a_ampout_odd_texts[] = {
	"DAC0", "DAC1", "DAC0 Inverted", "DAC1 Inverted", "SINGIN1",
	"DIFFIN0 Inverted", "DIFFIN1 Inverted", "Mute",
};

static SOC_ENUM_SINGLE_DECL(dvf9a_adc0_enum, DVF9A_AFEIN1, 0, dvf9a_adc0_texts);
static SOC_ENUM_SINGLE_DECL(dvf9a_adc1_enum, DVF9A_AFEIN1, 4, dvf9a_adc1_texts);
static SOC_ENUM_SINGLE_DECL(dvf9a_ampout0_enum, DVF9A_AMPOUTSEL1, 0,
			    dvf9a_ampout_even_texts);
static SOC_ENUM_SINGLE_DECL(dvf9a_ampout1_enum, DVF9A_AMPOUTSEL1, 4,
			    dvf9a_ampout_odd_texts);
static SOC_ENUM_SINGLE_DECL(dvf9a_ampout2_enum, DVF9A_AMPOUTSEL2, 0,
			    dvf9a_ampout_even_texts);
static SOC_ENUM_SINGLE_DECL(dvf9a_ampout3_enum, DVF9A_AMPOUTSEL2, 4,
			    dvf9a_ampout_odd_texts);

static const struct snd_kcontrol_new dvf9a_adc0_mux =
	SOC_DAPM_ENUM("ADC0 Mux", dvf9a_adc0_enum);
static const struct snd_kcontrol_new dvf9a_adc1_mux =
	SOC_DAPM_ENUM("ADC1 Mux", dvf9a_adc1_enum);
static const struct snd_kcontrol_new dvf9a_ampout0_mux =
	SOC_DAPM_ENUM("AMPOUT0 Mux", dvf9a_ampout0_enum);
static const struct snd_kcontrol_new dvf9a_ampout1_mux =
	SOC_DAPM_ENUM("AMPOUT1 Mux", dvf9a_ampout1_enum);
static const struct snd_kcontrol_new dvf9a_ampout2_mux =
	SOC_DAPM_ENUM("AMPOUT2 Mux", dvf9a_ampout2_enum);
static const struct snd_kcontrol_new dvf9a_ampout3_mux =
	SOC_DAPM_ENUM("AMPOUT3 Mux", dvf9a_ampout3_enum);

static const DECLARE_TLV_DB_SCALE(dvf9a_in_tlv, -400, 200, 0);
static const DECLARE_TLV_DB_SCALE(dvf9a_out_tlv, -3600, 600, 0);
static const DECLARE_TLV_DB_RANGE(dvf9a_dac_tlv,
	0, 0, TLV_DB_SCALE_ITEM(-600, 0, 0),
	1, 7, TLV_DB_SCALE_ITEM(-300, 100, 0),
);

static const struct snd_kcontrol_new dvf9a_controls[] = {
	SOC_SINGLE_TLV("DIFFIN0 Capture Volume", DVF9A_AFEDIGC1, 0, 28, 0,
		       dvf9a_in_tlv),
	SOC_SINGLE_TLV("DIFFIN1 Capture Volume", DVF9A_AFEDIGC2, 0, 28, 0,
		       dvf9a_in_tlv),
	SOC_SINGLE_TLV("SINGIN0 Capture Volume", DVF9A_AFESIGC1, 0, 28, 0,
		       dvf9a_in_tlv),
	SOC_SINGLE_TLV("SINGIN1 Capture Volume", DVF9A_AFESIGC2, 0, 28, 0,
		       dvf9a_in_tlv),
	SOC_SINGLE_TLV("DAC0 Playback Volume", DVF9A_DACGC, 0, 7, 0,
		       dvf9a_dac_tlv),
	SOC_SINGLE_TLV("DAC1 Playback Volume", DVF9A_DACGC, 4, 7, 0,
		       dvf9a_dac_tlv),
	SOC_SINGLE_TLV("AMPOUT0 Playback Volume", DVF9A_AFEOUTGC0, 0, 6, 1,
		       dvf9a_out_tlv),
	SOC_SINGLE_TLV("AMPOUT1 Playback Volume", DVF9A_AFEOUTGC0, 4, 6, 1,
		       dvf9a_out_tlv),
	SOC_SINGLE_TLV("AMPOUT2 Playback Volume", DVF9A_AFEOUTGC1, 0, 6, 1,
		       dvf9a_out_tlv),
	SOC_SINGLE_TLV("AMPOUT3 Playback Volume", DVF9A_AFEOUTGC1, 4, 6, 1,
		       dvf9a_out_tlv),
};

static const struct snd_soc_dapm_widget dvf9a_widgets[] = {
	SND_SOC_DAPM_INPUT("DIFFIN0"),
	SND_SOC_DAPM_INPUT("DIFFIN1"),
	SND_SOC_DAPM_INPUT("SINGIN0"),
	SND_SOC_DAPM_INPUT("SINGIN1"),
	SND_SOC_DAPM_PGA("DIFFIN0 Amp", DVF9A_AFEAMPEN, 6, 0, NULL, 0),
	SND_SOC_DAPM_PGA("DIFFIN1 Amp", DVF9A_AFEAMPEN, 7, 0, NULL, 0),
	SND_SOC_DAPM_PGA("SINGIN0 Amp", DVF9A_AFEAMPEN, 4, 0, NULL, 0),
	SND_SOC_DAPM_PGA("SINGIN1 Amp", DVF9A_AFEAMPEN, 5, 0, NULL, 0),

	SND_SOC_DAPM_MUX("ADC0 Mux", SND_SOC_NOPM, 0, 0, &dvf9a_adc0_mux),
	SND_SOC_DAPM_MUX("ADC1 Mux", SND_SOC_NOPM, 0, 0, &dvf9a_adc1_mux),
	SND_SOC_DAPM_ADC("ADC0", NULL, SND_SOC_NOPM, 0, 0),
	SND_SOC_DAPM_ADC("ADC1", NULL, SND_SOC_NOPM, 0, 0),
	SND_SOC_DAPM_AIF_OUT("Voice0 Out", "Voice0 Capture", 0, SND_SOC_NOPM, 0, 0),
	SND_SOC_DAPM_AIF_OUT("Voice1 Out", "Voice1 Capture", 0, SND_SOC_NOPM, 0, 0),
	SND_SOC_DAPM_AIF_OUT("Speaker Out", "Speaker Capture", 0, SND_SOC_NOPM, 0, 0),

	SND_SOC_DAPM_AIF_IN("Voice0 In", "Voice0 Playback", 0, SND_SOC_NOPM, 0, 0),
	SND_SOC_DAPM_AIF_IN("Voice1 In", "Voice1 Playback", 0, SND_SOC_NOPM, 0, 0),
	SND_SOC_DAPM_AIF_IN("Speaker In", "Speaker Playback", 0, SND_SOC_NOPM, 0, 0),
	SND_SOC_DAPM_DAC("DAC0", NULL, SND_SOC_NOPM, 0, 0),
	SND_SOC_DAPM_DAC("DAC1", NULL, SND_SOC_NOPM, 0, 0),

	SND_SOC_DAPM_MUX("AMPOUT0 Mux", SND_SOC_NOPM, 0, 0, &dvf9a_ampout0_mux),
	SND_SOC_DAPM_MUX("AMPOUT1 Mux", SND_SOC_NOPM, 0, 0, &dvf9a_ampout1_mux),
	SND_SOC_DAPM_MUX("AMPOUT2 Mux", SND_SOC_NOPM, 0, 0, &dvf9a_ampout2_mux),
	SND_SOC_DAPM_MUX("AMPOUT3 Mux", SND_SOC_NOPM, 0, 0, &dvf9a_ampout3_mux),
	SND_SOC_DAPM_PGA("AMPOUT0 Amp", DVF9A_AFEAMPEN, 0, 0, NULL, 0),
	SND_SOC_DAPM_PGA("AMPOUT1 Amp", DVF9A_AFEAMPEN, 1, 0, NULL, 0),
	SND_SOC_DAPM_PGA("AMPOUT2 Amp", DVF9A_AFEAMPEN, 2, 0, NULL, 0),
	SND_SOC_DAPM_PGA("AMPOUT3 Amp", DVF9A_AFEAMPEN, 3, 0, NULL, 0),
	SND_SOC_DAPM_OUTPUT("AMPOUT0"),
	SND_SOC_DAPM_OUTPUT("AMPOUT1"),
	SND_SOC_DAPM_OUTPUT("AMPOUT2"),
	SND_SOC_DAPM_OUTPUT("AMPOUT3"),

	SND_SOC_DAPM_OUT_DRV("Class-D", DVF9A_DCLS_ANA_CTRL, DVF9A_DCLS_EN_SHIFT, 0,
			     NULL, 0),
	SND_SOC_DAPM_OUTPUT("SPKOUT"),
};

#define DVF9A_ADC_ROUTES(mux)						\
	{ mux, "SINGIN0", "SINGIN0 Amp" },				\
	{ mux, "SINGIN1", "SINGIN1 Amp" },				\
	{ mux, "DIFFIN0", "DIFFIN0 Amp" },				\
	{ mux, "DIFFIN1", "DIFFIN1 Amp" },				\
	{ mux, "SINGIN0-SINGIN1", "SINGIN0 Amp" },			\
	{ mux, "SINGIN0-SINGIN1", "SINGIN1 Amp" }

#define DVF9A_AMPOUT_DAC_ROUTES(mux)					\
	{ mux, "DAC0", "DAC0" },					\
	{ mux, "DAC1", "DAC1" },					\
	{ mux, "DAC0 Inverted", "DAC0" },				\
	{ mux, "DAC1 Inverted", "DAC1" }

#define DVF9A_AMPOUT_EVEN_ROUTES(n)					\
	DVF9A_AMPOUT_DAC_ROUTES("AMPOUT" #n " Mux"),			\
	{ "AMPOUT" #n " Mux", "SINGIN0", "SINGIN0 Amp" },		\
	{ "AMPOUT" #n " Mux", "DIFFIN0", "DIFFIN0 Amp" },		\
	{ "AMPOUT" #n " Mux", "DIFFIN1", "DIFFIN1 Amp" },		\
	{ "AMPOUT" #n " Amp", NULL, "AMPOUT" #n " Mux" },		\
	{ "AMPOUT" #n, NULL, "AMPOUT" #n " Amp" }

#define DVF9A_AMPOUT_ODD_ROUTES(n)					\
	DVF9A_AMPOUT_DAC_ROUTES("AMPOUT" #n " Mux"),			\
	{ "AMPOUT" #n " Mux", "SINGIN1", "SINGIN1 Amp" },		\
	{ "AMPOUT" #n " Mux", "DIFFIN0 Inverted", "DIFFIN0 Amp" },	\
	{ "AMPOUT" #n " Mux", "DIFFIN1 Inverted", "DIFFIN1 Amp" },	\
	{ "AMPOUT" #n " Amp", NULL, "AMPOUT" #n " Mux" },		\
	{ "AMPOUT" #n, NULL, "AMPOUT" #n " Amp" }

static const struct snd_soc_dapm_route dvf9a_routes[] = {
	{ "DIFFIN0 Amp", NULL, "DIFFIN0" },
	{ "DIFFIN1 Amp", NULL, "DIFFIN1" },
	{ "SINGIN0 Amp", NULL, "SINGIN0" },
	{ "SINGIN1 Amp", NULL, "SINGIN1" },

	DVF9A_ADC_ROUTES("ADC0 Mux"),
	{ "ADC0 Mux", "DAC0", "DAC0" },
	DVF9A_ADC_ROUTES("ADC1 Mux"),
	{ "ADC0", NULL, "ADC0 Mux" },
	{ "ADC1", NULL, "ADC1 Mux" },
	{ "Voice0 Out", NULL, "ADC0" },
	{ "Voice1 Out", NULL, "ADC1" },
	{ "Speaker Out", NULL, "ADC0" },

	{ "DAC0", NULL, "Voice0 In" },
	{ "DAC1", NULL, "Voice1 In" },
	DVF9A_AMPOUT_EVEN_ROUTES(0),
	DVF9A_AMPOUT_ODD_ROUTES(1),
	DVF9A_AMPOUT_EVEN_ROUTES(2),
	DVF9A_AMPOUT_ODD_ROUTES(3),

	{ "Class-D", NULL, "Speaker In" },
	{ "SPKOUT", NULL, "Class-D" },
};

static int dvf9a_codec_probe(struct snd_soc_component *component)
{
	snd_soc_component_init_regmap(component,
				      dev_get_regmap(component->dev->parent, NULL));
	return 0;
}

static const struct snd_soc_component_driver dvf9a_codec_component = {
	.probe = dvf9a_codec_probe,
	.controls = dvf9a_controls,
	.num_controls = ARRAY_SIZE(dvf9a_controls),
	.dapm_widgets = dvf9a_widgets,
	.num_dapm_widgets = ARRAY_SIZE(dvf9a_widgets),
	.dapm_routes = dvf9a_routes,
	.num_dapm_routes = ARRAY_SIZE(dvf9a_routes),
	.use_pmdown_time = 1,
	.endianness = 1,
};

#define DVF9A_RATES	(SNDRV_PCM_RATE_8000 | SNDRV_PCM_RATE_16000)

#define DVF9A_DAI_STREAM(_name)				\
	{						\
		.stream_name = _name,			\
		.channels_min = 1,			\
		.channels_max = 1,			\
		.rates = DVF9A_RATES,			\
		.formats = SNDRV_PCM_FMTBIT_S16_LE,	\
	}

/* DAC0 and ADC0, DAC1 and ADC1, and the loudspeaker and ADC0 */
static struct snd_soc_dai_driver dvf9a_codec_dais[] = {
	{
		.name = "dvf9a-voice0",
		.id = 0,
		.playback = DVF9A_DAI_STREAM("Voice0 Playback"),
		.capture = DVF9A_DAI_STREAM("Voice0 Capture"),
	},
	{
		.name = "dvf9a-voice1",
		.id = 1,
		.playback = DVF9A_DAI_STREAM("Voice1 Playback"),
		.capture = DVF9A_DAI_STREAM("Voice1 Capture"),
	},
	{
		.name = "dvf9a-speaker",
		.id = 2,
		.playback = DVF9A_DAI_STREAM("Speaker Playback"),
		.capture = DVF9A_DAI_STREAM("Speaker Capture"),
	},
};

static int dvf9a_codec_init_regs(struct device *dev, struct regmap *regmap)
{
	bool filterless = device_property_read_bool(dev, "dspg,filterless");
	unsigned int version;
	int ret;

	ret = regmap_read(regmap, DVF9A_VERSION, &version);
	if (ret)
		return ret;

	ret = regmap_multi_reg_write(regmap, dvf9a_codec_init,
				     ARRAY_SIZE(dvf9a_codec_init));
	if (ret)
		return ret;

	if (version > DVF9A_VERSION_V2_MAX) {
		if (filterless)
			ret = regmap_multi_reg_write(regmap,
					dvf9a_codec_filterless_v10,
					ARRAY_SIZE(dvf9a_codec_filterless_v10));
	} else {
		ret = regmap_multi_reg_write(regmap, dvf9a_codec_init_v2,
					     ARRAY_SIZE(dvf9a_codec_init_v2));
		if (!ret && filterless)
			ret = regmap_multi_reg_write(regmap,
					dvf9a_codec_filterless_v2,
					ARRAY_SIZE(dvf9a_codec_filterless_v2));
	}
	if (ret)
		return ret;

	/* Supply modulation is for an amplifier with an output filter only. */
	return regmap_write(regmap, DVF9A_DCLS_ANA_CTRL,
			    filterless ? 0 : DVF9A_DCLS_SUP_MODE);
}

static int dvf9a_codec_platform_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct regmap *regmap;
	int ret;

	regmap = dev_get_regmap(dev->parent, NULL);
	if (!regmap)
		return dev_err_probe(dev, -ENODEV, "no parent regmap\n");

	ret = dvf9a_codec_init_regs(dev, regmap);
	if (ret)
		return dev_err_probe(dev, ret, "failed to initialize\n");

	return devm_snd_soc_register_component(dev, &dvf9a_codec_component,
					       dvf9a_codec_dais,
					       ARRAY_SIZE(dvf9a_codec_dais));
}

static const struct of_device_id dvf9a_codec_of_match[] = {
	{ .compatible = "dspg,dvf9a-codec" },
	{ }
};
MODULE_DEVICE_TABLE(of, dvf9a_codec_of_match);

static struct platform_driver dvf9a_codec_driver = {
	.probe = dvf9a_codec_platform_probe,
	.driver = {
		.name = "dvf9a-codec",
		.of_match_table = dvf9a_codec_of_match,
	},
};
module_platform_driver(dvf9a_codec_driver);

MODULE_DESCRIPTION("DSP Group DVF9A audio codec driver");
MODULE_LICENSE("GPL");
