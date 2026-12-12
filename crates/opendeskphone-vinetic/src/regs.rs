//! Host registers and command words of the VINETIC-2CPE.

// Direct registers.  A 16-bit register is two byte accesses, low byte first.
pub const DATA: u8 = 0x00;
pub const ADDR: u8 = 0x02;
pub const GLB_CTRL: u8 = 0x04;
pub const GLB_CFG: u8 = 0x06;
pub const STAT: u8 = 0x08;
pub const STAT_IEN: u8 = 0x0A;
pub const STAT_INT: u8 = 0x0C;
pub const STAT_CHAN: u8 = 0x0E;
pub const ERR_INT: u8 = 0x10;
pub const ERR_IEN: u8 = 0x12;
pub const ERR: u8 = 0x14;
pub const BOX_CDATA: u8 = 0x16;
pub const BOX_VDATA: u8 = 0x18;
pub const BOX_CLEN: u8 = 0x1C;
pub const BOX_VLEN: u8 = 0x1E;

// Registers reached through ADDR and DATA.
pub const INDIRECT: u8 = 0x20;
pub const IO_OUT: u8 = 0x24;
pub const REVISION: u8 = 0x3C;
/// Per EDSP channel `n` at `+ 4 * n`.
pub const EDSP_STAT1: u8 = 0x40;
pub const EDSP_STAT2: u8 = 0x42;
pub const EDSP_INT1: u8 = 0x70;
pub const EDSP_INT2: u8 = 0x72;
pub const EDSP_INTR1: u8 = 0xA0;
pub const EDSP_INTR2: u8 = 0xA2;
pub const EDSP_INTF1: u8 = 0xD0;
pub const EDSP_INTF2: u8 = 0xD2;
/// Per line `n` at `+ 2 * n`.
pub const LINE_STAT: u8 = 0x60;
pub const LINE_INT: u8 = 0x90;
pub const LINE_INTR: u8 = 0xC0;
pub const LINE_INTF: u8 = 0xF0;

pub const REVISION_V22: u16 = 0x5266;
/// The low byte of REVISION on V2.1 silicon.
pub const REVISION_V21: u16 = 0x60;

pub const GLB_CTRL_RST: u16 = 0x0200;
pub const GLB_CTRL_ED: u16 = 0x0100;
pub const GLB_CTRL_HBOOT: u16 = 0x000F;
pub const GLB_CFG_FIFO_MD: u16 = 0x0404;

pub const STAT_DL_RDY: u16 = 0x0080;
pub const STAT_INT_VO_DATA: u16 = 0x4000;
pub const STAT_INT_ERR: u16 = 0x0002;
pub const STAT_INT_CH: u16 = 0x0001;

pub const ERR_HW: u16 = 0x8000;
pub const ERR_WD_FAIL: u16 = 0x4000;
pub const ERR_MIPS_OL: u16 = 0x0800;
pub const ERR_CMD: u16 = 0x0100;
pub const ERR_VI_OV: u16 = 0x0080;
pub const ERR_CI_OV: u16 = 0x0040;

pub const LINE_ONHOOK: u16 = 0x0008;
pub const LINE_OFFHOOK: u16 = 0x0004;
pub const LINE_OTEMP: u16 = 0x0002;

pub const STAT1_DTMFR_DT: u16 = 0x8000;
pub const STAT1_CIS_BUF: u16 = 0x0004;
pub const STAT1_CIS_REQ: u16 = 0x0002;
pub const STAT1_CIS_ACT: u16 = 0x0001;
/// Tone index of the detector on the line's signal.
pub const STAT2_FDP_REQ: u16 = 0x0001;
pub const STAT2_FDP_ERR: u16 = 0x0020;
pub const STAT2_MFTD1: u16 = 0x1F00;
/// Tone index of the detector on the network's signal: bits 15..13 are the
/// high three bits, bits 3..2 the low two.
pub const STAT2_MFTD2: u16 = 0xE00C;

/// Inbox sizes in words, by `GLB_CFG_FIFO_MD`.
pub const INBOX_BIG: u16 = 255;
pub const INBOX_SMALL: u16 = 31;

// CMD1.
pub const CMD1_RD: u16 = 0x8000;
pub const CMD1_SOP: u16 = 0x0100;
pub const CMD1_COP: u16 = 0x0200;
pub const CMD1_VOP: u16 = 0x0400;
pub const CMD1_EVT: u16 = 0x0500;
pub const CMD1_EOP: u16 = 0x0600;
pub const CMD1_AOPW: u16 = 0x0A00;
/// Fax data, and fax status.
pub const CMD1_FRD: u16 = 0x1000;
pub const CMD1_FRS: u16 = 0x1100;
pub const CMD1_KIND: u16 = 0x1F00;
pub const CMD1_CH: u16 = 0x000F;
pub const CMD2_ODD: u16 = 0x2000;
pub const CMD2_LEN: u16 = 0x00FF;

/// The memory page of the download commands.
pub const MEM_PAGE: u16 = 2;

// SOP (DC control) commands.
pub const SOP_OPMOD: u16 = 0x0000;
pub const SOP_BASIC_CONFIG: u16 = 0x0100;
pub const SOP_RING_CONFIG: u16 = 0x0200;
pub const OPMOD_MODE: u16 = 0x000F;
pub const OPMOD_REV_POL: u16 = 0x8000;
pub const OPMOD_HOWLER: u16 = 0x4000;

// EOP commands: module in bits 15..13, command in 12..8.
pub const ECMD_ALM_CTL: u16 = 0x2000;
pub const ECMD_ALM_CH: u16 = 0x2100;
pub const ECMD_ALM_NEARLEC: u16 = 0x2200;
pub const ECMD_SIG_CTL: u16 = 0x4000;
pub const ECMD_SIG_CH: u16 = 0x4100;
pub const ECMD_CID_SEND: u16 = 0x4200;
pub const ECMD_DTMF_REC: u16 = 0x4400;
pub const ECMD_SIG_MFTD: u16 = 0x4500;
pub const ECMD_SIG_EV_GEN: u16 = 0x4E00;
pub const ECMD_UTG1: u16 = 0x4A00;
pub const ECMD_SIG_CH_RTP: u16 = 0x5000;
pub const ECMD_COD_CTL: u16 = 0x6000;
pub const ECMD_COD_CH: u16 = 0x6100;
pub const ECMD_COD_RTP: u16 = 0x7000;
pub const ECMD_COD_CHRTP_TX: u16 = 0x7100;
pub const ECMD_COD_CHJB: u16 = 0x7200;
pub const ECMD_COD_CHRTP_RX: u16 = 0x7900;
pub const ECMD_COD_CHFAXDP: u16 = 0x6800;
pub const ECMD_COD_CHFAXMOD: u16 = 0x7A00;
pub const ECMD_COD_CHFAXDEMOD: u16 = 0x7B00;
pub const ECMD_PCM_CTL: u16 = 0x0000;
pub const ECMD_CMDERR_ACK: u16 = 0xA000;
pub const ECMD_NELEC_COEFS: u16 = 0xC000;
pub const ECMD_NELEC_NLP: u16 = 0xC300;
pub const ECMD_CID_COEF: u16 = 0xC800;
pub const ECMD_CID_DATA: u16 = 0xC900;
pub const ECMD_DTMF_REC_COEF: u16 = 0xCC00;
pub const ECMD_UTG_COEF: u16 = 0xD100;
pub const ECMD_IDLE_MODE: u16 = 0xE500;
pub const ECMD_VERS: u16 = 0xE600;
pub const ECMD_SET_PRAM_ADR: u16 = 0xF800;
pub const ECMD_PRAM: u16 = 0xF900;
pub const ECMD_CRC_PRAM: u16 = 0xFA00;
pub const ECMD_SET_DRAM_ADR: u16 = 0xFB00;
pub const ECMD_DRAM: u16 = 0xFC00;
pub const ECMD_CRC_DRAM: u16 = 0xFD00;
pub const ECMD_DWLD_END: u16 = 0xFF00;

/// The enable bit of module and channel commands.
pub const EN: u16 = 0x8000;
pub const NEARLEC_NLP: u16 = 0x0040;
/// Word 0 of `ECMD_SIG_MFTD`: the coin deposit tone detector, whose
/// coins are upstream codes 0x1B to 0x1D.
pub const MFTD_COIN: u16 = 0x0800;
pub const NEARLEC_DCF: u16 = 0x0400;
/// The near-end LEC of a voice call, without its resource.
pub const NEARLEC_VOICE: u16 = EN | NEARLEC_DCF | NEARLEC_NLP;

/// Signal array: the inputs of a module channel name outputs by these
/// numbers.
pub const fn alm_out(ch: u16) -> u16 {
    0x11 + ch
}
pub const fn cod_out(ch: u16) -> u16 {
    0x18 + ch
}
/// The signaling channel's output toward the network (I1 plus adder 1).
pub const fn sig_out_a(ch: u16) -> u16 {
    0x28 + 2 * ch
}
/// The signaling channel's output toward the line (I2 plus adder 2).
pub const fn sig_out_b(ch: u16) -> u16 {
    0x29 + 2 * ch
}

// ECMD_COD_CH, word 1.
pub const COD_HP: u16 = 0x8000;
pub const COD_PF: u16 = 0x4000;
pub const COD_CNG: u16 = 0x2000;
pub const COD_BFI: u16 = 0x1000;
pub const COD_DEC: u16 = 0x0800;
/// Silence compression: G.729 Annex B.
pub const COD_SC: u16 = 0x0100;
pub const fn cod_pte(ms: u8) -> u16 {
    let code = match ms {
        5 => 0,
        10 => 1,
        30 => 3,
        40 => 6,
        60 => 7,
        _ => 2,
    };
    code << 5
}
pub const ENC_NONE: u16 = 0x00;
pub const ENC_G711_ALAW: u16 = 0x02;
pub const ENC_G711_ULAW: u16 = 0x03;
pub const ENC_G726_16: u16 = 0x04;
pub const ENC_G726_24: u16 = 0x05;
pub const ENC_G726_32: u16 = 0x06;
pub const ENC_G726_40: u16 = 0x07;
pub const ENC_G729: u16 = 0x12;
pub const ENC_ILBC_20: u16 = 0x1A;
pub const ENC_ILBC_30: u16 = 0x1B;
pub const ENC_G723_63: u16 = 0x1D;
pub const ENC_G711_ALAW_VBD: u16 = 0x1E;
pub const ENC_G711_ULAW_VBD: u16 = 0x1F;

// ECMD_CID_SEND.
pub const CID_EN: u16 = 0x8000;
pub const CID_AD: u16 = 0x2000;
pub const CID_V23: u16 = 0x0800;
/// Adder 2 (toward the line), added to the voice.
pub const CID_A2_VOICE: u16 = 0x0010;
/// Adder 2, in place of the voice.
pub const CID_A2_NOVOICE: u16 = 0x0020;
/// The words of ECMD_CID_DATA a request of the sender takes at most.
pub const CID_CHUNK: usize = 10;

// ECMD_UTG1.
pub const UTG_MSK_F1: u16 = 0x0080;
pub const UTG_MSK_F2: u16 = 0x0040;
pub const UTG_MSK_F3: u16 = 0x0020;
pub const UTG_MSK_F4: u16 = 0x0010;

// ECMD_DTMF_REC.
pub const DTMF_REC_ET: u16 = 0x4000;
pub const DTMF_REC_AS: u16 = 0x0010;

// ECMD_COD_CHFAXDP, word 0.
pub const FAXDP_MD: u16 = 0x4000;
// ECMD_COD_CHFAXMOD, word 0.
pub const FAXMOD_LONG: u16 = 0x0020;
// ECMD_COD_CHFAXDEMOD.
pub const FAXDEMOD_REUSE_EQ: u16 = 0x4000;
pub const FAXDEMOD_LONG: u16 = 0x8000;
pub const FAXDEMOD_NO_ST2: u16 = 0x1F << 5;
/// The first word of a fax data packet: the last of the signal.
pub const FRD_END: u16 = 0x8000;
/// The first word of a fax status packet: the modulator's end.
pub const FRS_MOD_END: u16 = 0x8000;
