// SPDX-License-Identifier: GPL-2.0-only
/*
 * DSP Group DVF99 NAND flash controller
 *
 * The controller runs whole command sequences (commands, address cycles,
 * ready waits, and a DMA data phase) from one SEQUENCE register write.  Page
 * accesses use the controller's BCH engine, which protects each 512 byte
 * step plus the first n1 bytes of the step's 16 byte spare area.  The page
 * layout is the one the boot ROM reads.
 */

#include <linux/bitfield.h>
#include <linux/clk.h>
#include <linux/completion.h>
#include <linux/delay.h>
#include <linux/dma-mapping.h>
#include <linux/interrupt.h>
#include <linux/io.h>
#include <linux/module.h>
#include <linux/mtd/mtd.h>
#include <linux/mtd/partitions.h>
#include <linux/mtd/rawnand.h>
#include <linux/of.h>
#include <linux/platform_device.h>
#include <linux/reset.h>
#include <linux/sizes.h>
#include <linux/soc/dspg/ccu.h>

#define NFC_CTL			0x00
#define  NFC_CTL_CHIEN_START	(0x0e6cU << 16)
#define NFC_STATUS		0x04
#define NFC_STS_CLR		0x08
#define NFC_INT_EN		0x0c
#define NFC_INT_CAUSE		0x10
#define  NFC_ST_TRANS_DONE	BIT(0)
#define  NFC_ST_ECC_DONE	BIT(1)
#define  NFC_ST_ERR_FOUND	BIT(2)
#define  NFC_ST_NC_ERR		BIT(11)
#define  NFC_ST_NC_SEQ		GENMASK(15, 12)
#define  NFC_ST_AHB_ERR		BIT(16)
#define  NFC_ST_AHB_DONE	BIT(17)
#define  NFC_INT_ALL		(NFC_ST_TRANS_DONE | NFC_ST_ECC_DONE | \
				 NFC_ST_ERR_FOUND | NFC_ST_NC_ERR | \
				 NFC_ST_AHB_ERR | NFC_ST_AHB_DONE)
#define NFC_SEQUENCE		0x14
#define  SEQ_CMD1		BIT(0)
#define  SEQ_WAIT0		BIT(1)
#define  SEQ_ADD(n)		BIT(2 + (n))
#define  SEQ_WAIT1		BIT(7)
#define  SEQ_CMD2		BIT(8)
#define  SEQ_WAIT2		BIT(9)
#define  SEQ_RW			BIT(10)
#define  SEQ_WRITE		BIT(11)
#define  SEQ_ECC		BIT(12)
#define  SEQ_CMD3		BIT(13)
#define  SEQ_WAIT3		BIT(14)
#define  SEQ_CMD4		BIT(15)
#define  SEQ_WAIT4		BIT(16)
#define  SEQ_READ_ONCE		BIT(17)
#define  SEQ_CS			GENMASK(19, 18)
#define  SEQ_RDY_EN		BIT(22)
#define  SEQ_RDY_SEL		BIT(23)
#define  SEQ_CMD5		BIT(24)
#define  SEQ_WAIT5		BIT(25)
#define  SEQ_CMD6		BIT(26)
#define  SEQ_WAIT6		BIT(27)
#define NFC_ADDR_COL		0x18
#define NFC_ADDR_ROW		0x1c
#define NFC_CMD1		0x20
#define NFC_CMD2		0x24
#define NFC_WAIT1		0x28
#define NFC_WAIT2		0x2c
#define NFC_WAIT3		0x30
#define NFC_WAIT4		0x34
#define NFC_PULSETIME		0x38
#define  PULSE_SPARE_WORDS	GENMASK(29, 24)
#define NFC_DCOUNT		0x3c
#define  DCOUNT_VP_SIZE		GENMASK(12, 0)
#define  DCOUNT_N3		GENMASK(15, 13)
#define  DCOUNT_N2		GENMASK(23, 16)
#define  DCOUNT_N1		GENMASK(27, 24)
#define  DCOUNT_VPS		GENMASK(31, 28)
#define NFC_FTSR		0x40
#define  FTSR_MASK		GENMASK(12, 0)
#define NFC_DPR			0x44
#define NFC_RDPR		0x48
#define NFC_TIMEOUT		0x4c
#define NFC_BCH			0x50
#define NFC_START		0x58
#define NFC_FBYP_DATA		0x60
#define NFC_CHIEN_SEARCH(n)	(0x68 + 4 * (n))

#define NFC_WAIT_DEFAULT	0x04040404
#define NFC_WAIT0_DEFAULT	0x00000404
#define NFC_PULSE_DEFAULT	0x00444444

#define NFC_BUF_SIZE		0x2100
#define NFC_STEP_SIZE		512
#define NFC_MAX_CODES		64
#define NFC_TIMEOUT_MS		1000

#define NFC_CODE_UNCORRECTABLE	BIT(31)
#define NFC_CODE_SEQ		GENMASK(16, 13)
#define NFC_CODE_LOC		GENMASK(12, 0)

/* Pending-completion flags */
#define NFC_WAIT_TRANS		BIT(0)
#define NFC_WAIT_AHB		BIT(1)
#define NFC_WAIT_ECC		BIT(2)

/* Bootrom version strings, which decide the spare area layout */
#define BOOTROM_V1_OFFSET	0x5464
#define BOOTROM_V1_MAGIC	0x0a302e31	/* "1.0\n" */
#define BOOTROM_V2_OFFSET	0x112e4
#define BOOTROM_V2_MAGIC	0x0a302e32	/* "2.0\n" */

static const u16 dspg_nfc_chien_rev1[] = {
	0x0b19, 0x14e2, 0x0d8d, 0x01e8, 0x0d7d, 0x1b24, 0x1351, 0x14ae,
	0x1ea6, 0x0e12, 0x1512, 0x09e9, 0x1365, 0x0ae3, 0x1e4a, 0x11b8,
	0x14a1, 0x11ed, 0x1c13, 0x0ce5, 0x0d18, 0x02c4, 0x11b9, 0x0fbc,
	0x0d62, 0x1a03, 0x0772, 0x1346, 0x1980, 0x1df5, 0x1140, 0x1d45,
};

/* BCH correction capability per ECC mode; mode 0 is unsupported. */
static const u8 dspg_nfc_mode_bits[] = { 1, 4, 8, 16 };

enum dspg_nfc_page_op {
	DSPG_NFC_READ,
	DSPG_NFC_WRITE,
};

struct dspg_nfc {
	struct nand_controller controller;
	struct nand_chip chip;
	struct device *dev;
	void __iomem *regs;
	struct dspg_ccu *ccu;
	struct completion done;

	u8 *buf;
	dma_addr_t buf_dma;

	u32 cs;
	u32 rb;
	bool old_bootrom;

	/* Spare layout, in bytes per step: n1 is ECC-covered, n2 is not */
	unsigned int n1;
	unsigned int n2;
	unsigned int n3;
	unsigned int dirtypos;
	unsigned int mode;
	unsigned int ecc_bits;
	bool row3;

	unsigned int pending;
	bool ahb_error;
	unsigned int ncodes;
	u32 codes[NFC_MAX_CODES];
};

static inline struct dspg_nfc *to_dspg_nfc(struct nand_chip *chip)
{
	return container_of(chip, struct dspg_nfc, chip);
}

static void dspg_nfc_fetch_codes(struct dspg_nfc *nfc)
{
	u32 status = readl(nfc->regs + NFC_STATUS);
	unsigned int tries = 1000;

	if (status & NFC_ST_NC_ERR) {
		nfc->codes[0] = NFC_CODE_UNCORRECTABLE |
			FIELD_PREP(NFC_CODE_SEQ, FIELD_GET(NFC_ST_NC_SEQ, status));
		nfc->ncodes = 1;
		writel(NFC_ST_NC_ERR, nfc->regs + NFC_STS_CLR);
		while ((readl(nfc->regs + NFC_STATUS) & NFC_ST_ERR_FOUND) &&
		       --tries)
			cpu_relax();
		return;
	}

	while ((readl(nfc->regs + NFC_STATUS) & NFC_ST_ERR_FOUND) && --tries) {
		u32 code = readl(nfc->regs + NFC_BCH);

		if (nfc->ncodes < NFC_MAX_CODES)
			nfc->codes[nfc->ncodes++] = code;
		else
			nfc->codes[0] = NFC_CODE_UNCORRECTABLE;
	}

	if (!tries) {
		nfc->codes[0] = NFC_CODE_UNCORRECTABLE;
		nfc->ncodes = max(nfc->ncodes, 1U);
	}
}

static irqreturn_t dspg_nfc_irq(int irq, void *data)
{
	struct dspg_nfc *nfc = data;
	u32 cause;

	cause = readl(nfc->regs + NFC_INT_CAUSE);
	if (!cause)
		return IRQ_NONE;

	if (cause & NFC_ST_TRANS_DONE)
		nfc->pending &= ~NFC_WAIT_TRANS;
	if (cause & NFC_ST_ECC_DONE)
		nfc->pending &= ~NFC_WAIT_ECC;
	if (cause & NFC_ST_AHB_DONE)
		nfc->pending &= ~NFC_WAIT_AHB;
	if (cause & NFC_ST_AHB_ERR) {
		nfc->ahb_error = true;
		nfc->pending = 0;
	}
	if (cause & (NFC_ST_ERR_FOUND | NFC_ST_NC_ERR))
		dspg_nfc_fetch_codes(nfc);

	writel(cause, nfc->regs + NFC_STS_CLR);

	if (!nfc->pending)
		complete(&nfc->done);

	return IRQ_HANDLED;
}

static int dspg_nfc_run(struct dspg_nfc *nfc, u32 seq)
{
	nfc->pending = NFC_WAIT_TRANS;
	if (seq & SEQ_RW)
		nfc->pending |= NFC_WAIT_AHB;
	if (seq & SEQ_ECC)
		nfc->pending |= NFC_WAIT_ECC;
	nfc->ahb_error = false;
	nfc->ncodes = 0;
	reinit_completion(&nfc->done);

	writel(seq, nfc->regs + NFC_SEQUENCE);
	writel(~0U, nfc->regs + NFC_STS_CLR);
	writel(1, nfc->regs + NFC_START);

	if (!wait_for_completion_timeout(&nfc->done,
					 msecs_to_jiffies(NFC_TIMEOUT_MS))) {
		dev_err(nfc->dev, "timeout, sequence %#x status %#x\n", seq,
			readl(nfc->regs + NFC_STATUS));
		return -ETIMEDOUT;
	}

	if (nfc->ahb_error) {
		dev_err(nfc->dev, "DMA error\n");
		return -EIO;
	}

	if ((seq & SEQ_RW) && !(seq & SEQ_WRITE)) {
		writel(NFC_ST_TRANS_DONE, nfc->regs + NFC_STS_CLR);
		dspg_ccu_barrier(nfc->ccu);
	}

	return 0;
}

static u32 dspg_nfc_seq_base(struct dspg_nfc *nfc)
{
	return FIELD_PREP(SEQ_CS, nfc->cs) | (nfc->rb ? SEQ_RDY_SEL : 0) |
	       SEQ_RDY_EN;
}

static void dspg_nfc_set_datacount(struct dspg_nfc *nfc, bool ecc,
				   unsigned int len, unsigned int spare)
{
	u32 dcount, ftsr;

	if (ecc) {
		dcount = FIELD_PREP(DCOUNT_VP_SIZE, NFC_STEP_SIZE) |
			 FIELD_PREP(DCOUNT_N3, nfc->n3) |
			 FIELD_PREP(DCOUNT_N2, nfc->n2) |
			 FIELD_PREP(DCOUNT_N1, nfc->n1) |
			 FIELD_PREP(DCOUNT_VPS, len / NFC_STEP_SIZE - 1);
		ftsr = len / NFC_STEP_SIZE;
	} else {
		dcount = FIELD_PREP(DCOUNT_VP_SIZE, len) |
			 FIELD_PREP(DCOUNT_N2, spare);
		ftsr = len;
	}

	writel(dcount, nfc->regs + NFC_DCOUNT);
	writel(ftsr & FTSR_MASK, nfc->regs + NFC_FTSR);
}

/*
 * Run a large page READ0 (00h-30h, then 05h-E0h to the spare area) or
 * SEQIN (80h-10h with 85h to the spare area, then 70h) sequence on the
 * DMA buffer.
 */
static int dspg_nfc_page_op(struct dspg_nfc *nfc, enum dspg_nfc_page_op op,
			    int page, unsigned int column, bool ecc,
			    unsigned int len, unsigned int spare)
{
	struct mtd_info *mtd = nand_to_mtd(&nfc->chip);
	u32 seq = dspg_nfc_seq_base(nfc) | SEQ_CMD1 | SEQ_ADD(0) | SEQ_ADD(1) |
		  SEQ_ADD(2) | SEQ_ADD(3) | SEQ_RW;
	u32 cmd1, cmd2;

	if (nfc->row3)
		seq |= SEQ_ADD(4);

	if (op == DSPG_NFC_READ) {
		seq |= SEQ_WAIT1 | SEQ_CMD2 | SEQ_WAIT2 | SEQ_CMD5 |
		       SEQ_WAIT5 | SEQ_CMD6 | SEQ_WAIT6;
		cmd1 = NAND_CMD_READ0 | NAND_CMD_READSTART << 8;
		cmd2 = NAND_CMD_RNDOUT | NAND_CMD_RNDOUTSTART << 8;
	} else {
		seq |= SEQ_CMD5 | SEQ_WAIT5 | SEQ_WAIT6 | SEQ_WRITE |
		       SEQ_CMD3 | SEQ_WAIT3 | SEQ_CMD4 | SEQ_WAIT4 |
		       SEQ_READ_ONCE;
		cmd1 = NAND_CMD_SEQIN | NAND_CMD_PAGEPROG << 16 |
		       NAND_CMD_STATUS << 24;
		cmd2 = NAND_CMD_RNDIN;
	}

	if (ecc) {
		seq |= SEQ_ECC;
		writel(NFC_CTL_CHIEN_START | nfc->mode, nfc->regs + NFC_CTL);
	}

	writel(column & 0xffff, nfc->regs + NFC_ADDR_COL);
	writel((page & 0xffff) | ((page >> 16) & 0xff) << 16,
	       nfc->regs + NFC_ADDR_ROW);
	writel(cmd1, nfc->regs + NFC_CMD1);
	writel(cmd2, nfc->regs + NFC_CMD2);
	writel(nfc->buf_dma, nfc->regs + NFC_DPR);
	writel(nfc->buf_dma + mtd->writesize, nfc->regs + NFC_RDPR);
	writel(0, nfc->regs + NFC_TIMEOUT);
	dspg_nfc_set_datacount(nfc, ecc, len, spare);

	return dspg_nfc_run(nfc, seq);
}

static int dspg_nfc_program_status(struct dspg_nfc *nfc)
{
	u8 status = readl(nfc->regs + NFC_FBYP_DATA);

	return status & NAND_STATUS_FAIL ? -EIO : 0;
}

static void dspg_nfc_fix_bit(struct dspg_nfc *nfc, unsigned int step, int loc)
{
	struct mtd_info *mtd = nand_to_mtd(&nfc->chip);
	unsigned int byte;

	if (loc < NFC_STEP_SIZE * 8)
		byte = step * NFC_STEP_SIZE + loc / 8;
	else
		byte = mtd->writesize + step * (nfc->n1 + nfc->n2) +
		       loc / 8 - NFC_STEP_SIZE;

	if (byte < mtd->writesize + mtd->oobsize)
		nfc->buf[byte] ^= BIT(loc & 7);
	else
		dev_warn_ratelimited(nfc->dev, "error outside page: %d\n",
				     loc);
}

/*
 * The dirty marker in the first step's spare area is zero on every page
 * written with ECC.  Pages without the marker are checked as erased pages
 * instead, with a near-blank page reported as corrected bit flips.
 */
static int dspg_nfc_correct(struct dspg_nfc *nfc)
{
	struct nand_chip *chip = &nfc->chip;
	struct mtd_info *mtd = nand_to_mtd(chip);
	unsigned int flips[16] = { };
	unsigned int i, zeros = 0, max = 0;
	int last = (NFC_STEP_SIZE + nfc->n1) * 8 + nfc->ecc_bits * 13 - 1;

	if (nfc->buf[mtd->writesize + nfc->dirtypos] == 0) {
		for (i = 0; i < nfc->ncodes; i++) {
			u32 code = nfc->codes[i];
			unsigned int step = FIELD_GET(NFC_CODE_SEQ, code);
			int loc = last - (int)FIELD_GET(NFC_CODE_LOC, code);

			if ((code & NFC_CODE_UNCORRECTABLE) || loc < 0) {
				mtd->ecc_stats.failed++;
				return 0;
			}
			dspg_nfc_fix_bit(nfc, step, loc);
			flips[step]++;
		}

		for (i = 0; i < ARRAY_SIZE(flips); i++) {
			mtd->ecc_stats.corrected += flips[i];
			max = max(max, flips[i]);
		}
		return max;
	}

	for (i = 0; i < mtd->writesize + nfc->n1; i++)
		zeros += hweight8(~nfc->buf[i]);

	if (zeros > chip->ecc.strength) {
		mtd->ecc_stats.failed++;
		return 0;
	}

	if (zeros) {
		memset(nfc->buf, 0xff, mtd->writesize + mtd->oobsize);
		mtd->ecc_stats.corrected += zeros;
	}

	return zeros;
}

static int dspg_nfc_read_page(struct nand_chip *chip, u8 *buf,
			      int oob_required, int page)
{
	struct dspg_nfc *nfc = to_dspg_nfc(chip);
	struct mtd_info *mtd = nand_to_mtd(chip);
	int ret;

	ret = dspg_nfc_page_op(nfc, DSPG_NFC_READ, page, 0, true,
			       mtd->writesize, mtd->oobsize);
	if (ret)
		return ret;

	dspg_nfc_fetch_codes(nfc);
	ret = dspg_nfc_correct(nfc);

	memcpy(buf, nfc->buf, mtd->writesize);
	memcpy(chip->oob_poi, nfc->buf + mtd->writesize, mtd->oobsize);

	return ret;
}

static int dspg_nfc_read_page_raw(struct nand_chip *chip, u8 *buf,
				  int oob_required, int page)
{
	struct dspg_nfc *nfc = to_dspg_nfc(chip);
	struct mtd_info *mtd = nand_to_mtd(chip);
	int ret;

	ret = dspg_nfc_page_op(nfc, DSPG_NFC_READ, page, 0, false,
			       mtd->writesize, mtd->oobsize);
	if (ret)
		return ret;

	memcpy(buf, nfc->buf, mtd->writesize);
	memcpy(chip->oob_poi, nfc->buf + mtd->writesize, mtd->oobsize);

	return 0;
}

static int dspg_nfc_read_oob(struct nand_chip *chip, int page)
{
	struct dspg_nfc *nfc = to_dspg_nfc(chip);
	struct mtd_info *mtd = nand_to_mtd(chip);
	int ret;

	ret = dspg_nfc_page_op(nfc, DSPG_NFC_READ, page, mtd->writesize,
			       false, mtd->oobsize, 0);
	if (ret)
		return ret;

	memcpy(chip->oob_poi, nfc->buf, mtd->oobsize);

	return 0;
}

static int dspg_nfc_write_page(struct nand_chip *chip, const u8 *buf,
			       int oob_required, int page)
{
	struct dspg_nfc *nfc = to_dspg_nfc(chip);
	struct mtd_info *mtd = nand_to_mtd(chip);
	int ret;

	chip->oob_poi[nfc->dirtypos] = 0;
	memcpy(nfc->buf, buf, mtd->writesize);
	memcpy(nfc->buf + mtd->writesize, chip->oob_poi, mtd->oobsize);

	ret = dspg_nfc_page_op(nfc, DSPG_NFC_WRITE, page, 0, true,
			       mtd->writesize, mtd->oobsize);
	if (ret)
		return ret;

	return dspg_nfc_program_status(nfc);
}

static int dspg_nfc_write_page_raw(struct nand_chip *chip, const u8 *buf,
				   int oob_required, int page)
{
	struct dspg_nfc *nfc = to_dspg_nfc(chip);
	struct mtd_info *mtd = nand_to_mtd(chip);
	int ret;

	memcpy(nfc->buf, buf, mtd->writesize);
	if (oob_required)
		memcpy(nfc->buf + mtd->writesize, chip->oob_poi, mtd->oobsize);
	else
		memset(nfc->buf + mtd->writesize, 0xff, mtd->oobsize);

	ret = dspg_nfc_page_op(nfc, DSPG_NFC_WRITE, page, 0, false,
			       mtd->writesize, mtd->oobsize);
	if (ret)
		return ret;

	return dspg_nfc_program_status(nfc);
}

static int dspg_nfc_write_oob(struct nand_chip *chip, int page)
{
	struct dspg_nfc *nfc = to_dspg_nfc(chip);
	struct mtd_info *mtd = nand_to_mtd(chip);
	int ret;

	memcpy(nfc->buf, chip->oob_poi, mtd->oobsize);

	ret = dspg_nfc_page_op(nfc, DSPG_NFC_WRITE, page, mtd->writesize,
			       false, mtd->oobsize, 0);
	if (ret)
		return ret;

	return dspg_nfc_program_status(nfc);
}

/*
 * One controller sequence: CMD [ADDR] [CMD] [WAITRDY] [DATA_IN].  Address
 * bytes go out from ADDR_COL first, except for erase, which sends only the
 * row address cycles of ADDR_ROW.
 */
static int dspg_nfc_exec_pattern(struct nand_chip *chip,
				 const struct nand_subop *subop)
{
	struct dspg_nfc *nfc = to_dspg_nfc(chip);
	u32 seq = dspg_nfc_seq_base(nfc);
	unsigned int ncmds = 0, naddrs = 0, len = 0, i, j;
	u8 cmds[2] = { }, addrs[5] = { };
	u8 *data_in = NULL;
	bool erase;
	int ret;

	for (i = 0; i < subop->ninstrs; i++) {
		const struct nand_op_instr *instr = &subop->instrs[i];
		unsigned int off;

		switch (instr->type) {
		case NAND_OP_CMD_INSTR:
			cmds[ncmds++] = instr->ctx.cmd.opcode;
			break;
		case NAND_OP_ADDR_INSTR:
			off = nand_subop_get_addr_start_off(subop, i);
			naddrs = nand_subop_get_num_addr_cyc(subop, i);
			for (j = 0; j < naddrs; j++)
				addrs[j] = instr->ctx.addr.addrs[off + j];
			break;
		case NAND_OP_DATA_IN_INSTR:
			off = nand_subop_get_data_start_off(subop, i);
			len = nand_subop_get_data_len(subop, i);
			data_in = instr->ctx.data.buf.in + off;
			break;
		case NAND_OP_WAITRDY_INSTR:
		default:
			break;
		}
	}

	erase = ncmds == 2 && cmds[0] == NAND_CMD_ERASE1 && naddrs <= 3;

	seq |= SEQ_CMD1 | (erase ? SEQ_WAIT0 : SEQ_WAIT1);
	if (ncmds == 2)
		seq |= SEQ_CMD2 | SEQ_WAIT2;
	if (len)
		seq |= SEQ_RW;

	if (erase) {
		for (j = 0; j < naddrs; j++)
			seq |= SEQ_ADD(2 + j);
		writel(0, nfc->regs + NFC_ADDR_COL);
		writel(addrs[0] | addrs[1] << 8 | addrs[2] << 16,
		       nfc->regs + NFC_ADDR_ROW);
	} else {
		for (j = 0; j < naddrs; j++)
			seq |= SEQ_ADD(j);
		writel(addrs[0] | addrs[1] << 8, nfc->regs + NFC_ADDR_COL);
		writel(addrs[2] | addrs[3] << 8 | addrs[4] << 16,
		       nfc->regs + NFC_ADDR_ROW);
	}

	writel(cmds[0] | cmds[1] << 8, nfc->regs + NFC_CMD1);
	writel(0, nfc->regs + NFC_DCOUNT);
	writel(0, nfc->regs + NFC_TIMEOUT);
	writel(len, nfc->regs + NFC_FTSR);
	writel(nfc->buf_dma, nfc->regs + NFC_DPR);

	ret = dspg_nfc_run(nfc, seq);
	if (ret)
		return ret;

	if (len)
		memcpy(data_in, nfc->buf, len);

	return 0;
}

static const struct nand_op_parser dspg_nfc_op_parser = NAND_OP_PARSER(
	NAND_OP_PARSER_PATTERN(dspg_nfc_exec_pattern,
		NAND_OP_PARSER_PAT_CMD_ELEM(false),
		NAND_OP_PARSER_PAT_ADDR_ELEM(true, 5),
		NAND_OP_PARSER_PAT_CMD_ELEM(true),
		NAND_OP_PARSER_PAT_WAITRDY_ELEM(true),
		NAND_OP_PARSER_PAT_DATA_IN_ELEM(true, FTSR_MASK)),
	);

static int dspg_nfc_exec_op(struct nand_chip *chip,
			    const struct nand_operation *op, bool check_only)
{
	return nand_op_parser_exec_op(chip, &dspg_nfc_op_parser, op,
				      check_only);
}

static int dspg_nfc_ooblayout_ecc(struct mtd_info *mtd, int section,
				  struct mtd_oob_region *oobregion)
{
	struct nand_chip *chip = mtd_to_nand(mtd);
	struct dspg_nfc *nfc = to_dspg_nfc(chip);

	if (section >= chip->ecc.steps)
		return -ERANGE;

	oobregion->offset = section * (nfc->n1 + nfc->n2) + nfc->n1;
	oobregion->length = chip->ecc.bytes;
	return 0;
}

static int dspg_nfc_ooblayout_free(struct mtd_info *mtd, int section,
				   struct mtd_oob_region *oobregion)
{
	struct nand_chip *chip = mtd_to_nand(mtd);
	struct dspg_nfc *nfc = to_dspg_nfc(chip);

	if (section >= chip->ecc.steps)
		return -ERANGE;

	oobregion->offset = section * (nfc->n1 + nfc->n2) + nfc->n1 +
			    chip->ecc.bytes;
	oobregion->length = nfc->n2 - chip->ecc.bytes;
	return 0;
}

static const struct mtd_ooblayout_ops dspg_nfc_ooblayout_ops = {
	.ecc = dspg_nfc_ooblayout_ecc,
	.free = dspg_nfc_ooblayout_free,
};

static int dspg_nfc_attach_chip(struct nand_chip *chip)
{
	struct dspg_nfc *nfc = to_dspg_nfc(chip);
	struct mtd_info *mtd = nand_to_mtd(chip);
	unsigned int steps, per_step, bbpos;
	u64 pages;
	u32 pulse;

	if (chip->options & NAND_BUSWIDTH_16) {
		dev_err(nfc->dev, "16-bit bus not supported\n");
		return -EINVAL;
	}

	if (mtd->writesize <= NFC_STEP_SIZE || mtd->oobsize < 64 ||
	    mtd->writesize + mtd->oobsize > NFC_BUF_SIZE) {
		dev_err(nfc->dev, "unsupported page %u+%u\n", mtd->writesize,
			mtd->oobsize);
		return -EINVAL;
	}

	/* BCH-4, as the boot loader uses for a spare area of 64 bytes or more */
	nfc->mode = 1;
	nfc->ecc_bits = dspg_nfc_mode_bits[nfc->mode];

	steps = mtd->writesize / NFC_STEP_SIZE;
	per_step = mtd->oobsize / steps;
	bbpos = chip->badblockpos & ~1;
	if (nfc->old_bootrom) {
		nfc->dirtypos = bbpos + 2;
		nfc->n1 = nfc->dirtypos + 2;
		nfc->n3 = nfc->n1 - 2;
	} else {
		nfc->dirtypos = 1;
		nfc->n1 = bbpos + 2;
		nfc->n3 = 1;
	}
	nfc->n2 = per_step - nfc->n1;

	chip->ecc.engine_type = NAND_ECC_ENGINE_TYPE_ON_HOST;
	chip->ecc.placement = NAND_ECC_PLACEMENT_OOB;
	chip->ecc.size = NFC_STEP_SIZE;
	chip->ecc.strength = nfc->ecc_bits;
	chip->ecc.bytes = DIV_ROUND_UP(nfc->ecc_bits * 13, 8);

	if (nfc->n1 > 12 || nfc->n2 < chip->ecc.bytes) {
		dev_err(nfc->dev, "unsupported spare layout\n");
		return -EINVAL;
	}

	chip->ecc.read_page = dspg_nfc_read_page;
	chip->ecc.write_page = dspg_nfc_write_page;
	chip->ecc.read_page_raw = dspg_nfc_read_page_raw;
	chip->ecc.write_page_raw = dspg_nfc_write_page_raw;
	chip->ecc.read_oob = dspg_nfc_read_oob;
	chip->ecc.read_oob_raw = dspg_nfc_read_oob;
	chip->ecc.write_oob = dspg_nfc_write_oob;
	chip->ecc.write_oob_raw = dspg_nfc_write_oob;
	chip->options |= NAND_NO_SUBPAGE_WRITE;
	mtd_set_ooblayout(mtd, &dspg_nfc_ooblayout_ops);

	pages = nanddev_target_size(&chip->base) >> chip->page_shift;
	nfc->row3 = pages > SZ_64K;

	pulse = readl(nfc->regs + NFC_PULSETIME) & ~PULSE_SPARE_WORDS;
	pulse |= FIELD_PREP(PULSE_SPARE_WORDS, (nfc->n1 + nfc->n2 + 3) / 4);
	writel(pulse, nfc->regs + NFC_PULSETIME);

	return 0;
}

static const struct nand_controller_ops dspg_nfc_controller_ops = {
	.attach_chip = dspg_nfc_attach_chip,
	.exec_op = dspg_nfc_exec_op,
};

/*
 * Bootroms 1.0 and 2.0 read pages with the dirty marker at spare byte 2;
 * later ones expect a different layout.  The version string in the bootrom
 * tells them apart.
 */
static bool dspg_nfc_old_bootrom(struct platform_device *pdev)
{
	void __iomem *rom;
	bool old;

	rom = devm_platform_ioremap_resource_byname(pdev, "bootrom");
	if (IS_ERR(rom)) {
		dev_warn(&pdev->dev, "no bootrom, assuming version 2.0\n");
		return true;
	}

	old = readl(rom + BOOTROM_V1_OFFSET) == BOOTROM_V1_MAGIC ||
	      readl(rom + BOOTROM_V2_OFFSET) == BOOTROM_V2_MAGIC;
	devm_iounmap(&pdev->dev, rom);

	return old;
}

static void dspg_nfc_hw_init(struct dspg_nfc *nfc)
{
	unsigned int i;

	writel(~0U, nfc->regs + NFC_STS_CLR);
	writel(NFC_WAIT_DEFAULT, nfc->regs + NFC_WAIT1);
	writel(NFC_WAIT_DEFAULT, nfc->regs + NFC_WAIT2);
	writel(NFC_WAIT_DEFAULT, nfc->regs + NFC_WAIT3);
	writel(NFC_WAIT0_DEFAULT, nfc->regs + NFC_WAIT4);
	writel(NFC_PULSE_DEFAULT, nfc->regs + NFC_PULSETIME);
	writel(0, nfc->regs + NFC_TIMEOUT);

	for (i = 0; i < ARRAY_SIZE(dspg_nfc_chien_rev1); i++)
		writel(dspg_nfc_chien_rev1[i], nfc->regs + NFC_CHIEN_SEARCH(i));
}

static int dspg_nfc_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	struct device_node *np;
	struct reset_control *rst;
	struct nand_chip *chip;
	struct mtd_info *mtd;
	struct dspg_nfc *nfc;
	struct clk *clk;
	int irq, ret;

	nfc = devm_kzalloc(dev, sizeof(*nfc), GFP_KERNEL);
	if (!nfc)
		return -ENOMEM;
	nfc->dev = dev;
	init_completion(&nfc->done);

	nfc->regs = devm_platform_ioremap_resource_byname(pdev, "nfc");
	if (IS_ERR(nfc->regs))
		return PTR_ERR(nfc->regs);

	nfc->old_bootrom = dspg_nfc_old_bootrom(pdev);

	irq = platform_get_irq(pdev, 0);
	if (irq < 0)
		return irq;

	clk = devm_clk_get_optional_enabled(dev, NULL);
	if (IS_ERR(clk))
		return dev_err_probe(dev, PTR_ERR(clk), "no clock\n");

	rst = devm_reset_control_get_optional_exclusive_deasserted(dev, NULL);
	if (IS_ERR(rst))
		return dev_err_probe(dev, PTR_ERR(rst), "no reset\n");

	nfc->ccu = devm_dspg_ccu_get(dev);
	if (IS_ERR(nfc->ccu))
		return dev_err_probe(dev, PTR_ERR(nfc->ccu), "no CCU\n");

	ret = dma_set_mask_and_coherent(dev, DMA_BIT_MASK(32));
	if (ret)
		return ret;

	nfc->buf = dmam_alloc_coherent(dev, NFC_BUF_SIZE, &nfc->buf_dma,
				       GFP_KERNEL);
	if (!nfc->buf)
		return -ENOMEM;

	dspg_nfc_hw_init(nfc);

	ret = devm_request_irq(dev, irq, dspg_nfc_irq, 0, dev_name(dev), nfc);
	if (ret)
		return ret;
	writel(NFC_INT_ALL, nfc->regs + NFC_INT_EN);

	np = of_get_next_available_child(dev->of_node, NULL);
	if (!np)
		return dev_err_probe(dev, -ENODEV, "no NAND chip node\n");

	ret = of_property_read_u32(np, "reg", &nfc->cs);
	if (ret || nfc->cs > 3) {
		of_node_put(np);
		return dev_err_probe(dev, -EINVAL, "invalid chip select\n");
	}
	if (of_property_read_u32(np, "nand-rb", &nfc->rb))
		nfc->rb = 0;
	if (nfc->rb > 1) {
		of_node_put(np);
		return dev_err_probe(dev, -EINVAL, "invalid ready line\n");
	}

	nand_controller_init(&nfc->controller);
	nfc->controller.ops = &dspg_nfc_controller_ops;

	chip = &nfc->chip;
	chip->controller = &nfc->controller;
	mtd = nand_to_mtd(chip);
	mtd->dev.parent = dev;
	nand_set_flash_node(chip, np);
	if (of_property_read_string(np, "label", &mtd->name))
		mtd->name = "dmw_nand";
	of_node_put(np);

	platform_set_drvdata(pdev, nfc);

	ret = nand_scan(chip, 1);
	if (ret)
		return ret;

	ret = mtd_device_register(mtd, NULL, 0);
	if (ret) {
		nand_cleanup(chip);
		return ret;
	}

	return 0;
}

static void dspg_nfc_remove(struct platform_device *pdev)
{
	struct dspg_nfc *nfc = platform_get_drvdata(pdev);
	struct nand_chip *chip = &nfc->chip;

	WARN_ON(mtd_device_unregister(nand_to_mtd(chip)));
	nand_cleanup(chip);
	writel(0, nfc->regs + NFC_INT_EN);
}

static const struct of_device_id dspg_nfc_of_match[] = {
	{ .compatible = "dspg,nfc-rev1" },
	{ }
};
MODULE_DEVICE_TABLE(of, dspg_nfc_of_match);

static struct platform_driver dspg_nfc_driver = {
	.probe = dspg_nfc_probe,
	.remove = dspg_nfc_remove,
	.driver = {
		.name = "dspg-nfc",
		.of_match_table = dspg_nfc_of_match,
	},
};
module_platform_driver(dspg_nfc_driver);

MODULE_DESCRIPTION("DSP Group DVF99 NAND flash controller driver");
MODULE_LICENSE("GPL");
