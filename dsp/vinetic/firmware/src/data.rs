//! Firmware data shared with the ROM: fixed data
//! addresses and structures of 16-bit words.
//!
//! The names are the data names of `symbols/rom.sym`, and a test
//! holds the addresses to that file.

use core::mem::offset_of;

use crate::mem::{Ptr, U32, at};

macro_rules! data {
    ($($(#[$m:meta])* $name:ident: $ty:ty = $addr:literal;)*) => {
        $($(#[$m])* pub const $name: *mut $ty = at($addr);)*
        pub const NAMES: &[(&str, u16)] = &[$((stringify!($name), $addr)),*];
    };
}

data! {
    /// First data word of a module's command per signaling channel; bit
    /// 15 enables the module: DTMF receiver, DTMF generator, the two tone
    /// generators, call progress tone detector, caller ID sender, and
    /// caller ID receiver.
    DTMF_REC_CFG: [u16; CHANNELS] = 0x0000;
    DTMF_GEN_CFG: [u16; CHANNELS] = 0x0004;
    UTG1_CFG: [u16; CHANNELS] = 0x0008;
    UTG2_CFG: [u16; CHANNELS] = 0x000c;
    CPT_CFG: [u16; CHANNELS] = 0x0010;
    CID_SEND_CFG: [u16; CHANNELS] = 0x0014;
    CID_RX_CFG: [u16; CHANNELS] = 0x0074;
    /// First data word of `ECMD_SIG_CH` per signaling channel; bit 15
    /// enables the channel.
    SIG_CH_CFG: u16 = 0x0018;
    /// The three data words of `ECMD_SIG_MFTD` per signaling channel.
    MFTD_CMD_STORE: [[u16; 3]; CHANNELS] = 0x001c;
    /// Data word of `ECMD_SIG_CTL`; bit 15 enables the signaling module.
    SIG_CTL_WORD: u16 = 0x0028;
    /// First stages of the event transmit unit and of the event play-out
    /// unit, code pointers.
    SIG_EVENT_STAGES: [U32; 2] = 0x01d4;
    /// Code pointer of `evtx_event_cancel`.
    /// The steady stage of the event transmit unit.
    HOOK_EVENT_STAGE: U32 = 0x01d8;
    EVENT_CANCEL_HOOK: U32 = 0x01de;
    /// Address of the tone detector state of each MFTD resource.
    MFTD_TONE_STATE_PTRS: [u16; CHANNELS] = 0x0254;
    /// Address of the VAD state of each MFTD resource.
    MFTD_VAD_STATE_PTRS: [u16; CHANNELS] = 0x0258;
    /// Address of the two input sample words of each signaling channel.
    SIG_CH_IN_PTRS: [u16; CHANNELS] = 0x0264;
    /// Address of the state of the two answering tone detectors of each
    /// MFTD resource.
    ATD_STATE_PTRS: [[u16; 2]; CHANNELS] = 0x0278;
    /// Two tables as `ATD_STATE_PTRS`, for two blocks of each disconnect
    /// tone detector.
    DIS_STATE_PTRS: [[[u16; 2]; CHANNELS]; 2] = 0x02b0;
    /// First data word of `ECMD_PCM_CH` of PCM channel 0; bit 15 enables
    /// the channel.  The next channel's word is five words on.
    PCM_CH_CMD: u16 = 0x002b;
    /// Data word of `ECMD_PCM_NEARLEC` per PCM channel.
    PCM_NEARLEC_SHADOW: u16 = 0x0053;
    /// As `PCM_CH_CMD` for `ECMD_ALM_CH`, four words per channel.
    ALM_CH_CMD: u16 = 0x005c;
    /// Data word of `ECMD_ALM_NEARLEC` per analog channel.
    ALM_NEARLEC_SHADOW: u16 = 0x0064;
    /// Option bits written by TST commands.
    SYS_FLAGS0: u16 = 0x006a;
    /// Bit 9 enables the jitter buffer trace.
    DBG_FLAGS: u16 = 0x006b;
    /// 0xA5A5 once the start hook has run.
    FW_INIT_MAGIC: u16 = 0x0073;
    /// Status word per coder channel; bits 8 and 9 report a jitter
    /// buffer delay above the size and below the minimum.
    STAT1_SHADOW: u16 = 0x069f;
    SIG_CH_PTRS: [crate::sig::ChPtrs; CHANNELS] = 0x0268;
    /// Addresses of the two memory blocks of each LEC resource.
    LEC_MEM_PTR_TBL: [[u16; 2]; CHANNELS] = 0x028c;
    /// Bit 8: the command in the buffer failed.
    CMD_ERR_FLAGS: u16 = 0x06af;
    LEC_RES: [crate::lec::Lec; CHANNELS] = 0x073b;
    /// Counts the starts of the cancellers, which start one per tick.
    LEC_START_TICK: U32 = 0x082f;
    /// Records of the eight PCM channels, 11 words each.
    PCM_CH: u16 = 0x08c5;
    /// Records of the two analog channels, 10 words each.
    ALM_CH: u16 = 0x092d;
    /// Status word per coder channel; bit 0 is DEC-CHG, bit 4 VPOU-STAT.
    COD_CH_STATUS: u16 = 0x06a7;
    MFTD_INST: [crate::mftd::Inst; CHANNELS] = 0x09e9;
    /// Default tone detector coefficients, from the table at data 0x9DFB.
    MFTD_TONE_COEFS: [u16; 0x42] = 0x02d2;
    /// Bit 11: a task that a tick wakes still runs.
    SYS_ERROR_FLAGS: u16 = 0x06b0;
    /// The five VAD coefficients that instance 0 points at.
    MFTD_VAD_COEFS: [u16; 5] = 0x0314;
    /// Counter of the ROM's periodic interrupt.
    TICK_COUNTER: u16 = 0x0690;
    /// Code pointers: the event request of a detector, the tone detector's
    /// status and events every 10 ms, and the VAD's block of 8 samples,
    /// start, and defaults.
    EVENT_SEND_HOOK: U32 = 0x01dc;
    MFTD_STATUS_HOOK: U32 = 0x01e0;
    MFTD_EVENTS_HOOK: U32 = 0x01e2;
    MFTD_VAD_PROCESS_HOOK: U32 = 0x01f2;
    MFTD_VAD_RESET_HOOK: U32 = 0x01f4;
    MFTD_VAD_INIT_HOOK: U32 = 0x01f6;
    /// Four coefficient words of `ECMD_VAD_COEFF`.
    VAD_COEFS: [u16; 4] = 0x0c75;
    /// Work buffers that the tone detector instances share.
    MFTD_TONE_DET_WORK: u16 = 0x188d;
    MFTD_VAD_WORK: u16 = 0x1899;
    /// Sample counter, loaded by `ECMD_COD_RTP`.
    RTP_TIMESTAMP: U32 = 0x0ee5;
    /// SSRC of the received stream.
    RTP_RX_SSRC: [U32; CHANNELS] = 0x0ef7;
    /// Samples per packet by PTE of `ECMD_COD_CH`.
    COD_PTE_TABLE_A: [u16; 8] = 0x42c6;
    /// Samples per frame by PTE, for a coder with 0 in
    /// `COD_FRAME_LEN_TBL`.
    COD_PTE_TABLE_B: [u16; 8] = 0x42ce;
    /// Nonzero per coder channel while event packets replace the voice
    /// packets.
    EVTX_VOICE_MUTE: [u16; CHANNELS] = 0x42df;
    /// Data word of `ECMD_COD_CTL`; bit 15 enables the coder module.
    COD_CTL_WORD: u16 = 0x42e8;
    /// Data word of `ECMD_COD_AGC` per coder channel.
    AGC_CMD_WORD: [u16; CHANNELS] = 0x42e9;
    /// Samples per frame by coder type; 0 for a coder that works on
    /// single samples.
    COD_FRAME_LEN_TBL: [u16; 32] = 0x439d;
    /// The tick of each sample, counted by the encoder tick task.
    COD_TICK_COUNT: u16 = 0x42de;
    /// Bit per coder channel: the decoder restarts.
    COD_DEC_RESTART_MASK: u16 = 0x42e3;
    /// Sequence number of the packet stored last, per coder channel.
    JB_LAST_SEQ: [u16; CHANNELS] = 0x42e4;
    /// One frame on the way to or from the frame store.
    FRAME_SCRATCH: [u16; 40] = 0x42ed;
    /// Packet function per coder: code pointers of two words, indexed by
    /// the coder without bit 0.
    /// Pack function per coder of the encoder, indexed as `RX_PACKET_TBL`.
    ENC_PACK_FN: [U32; 16] = 0x435d;
    RX_PACKET_TBL: [U32; 16] = 0x437d;
    /// Frames of the jitter buffers: 20 of 40 words per coder channel, in
    /// data page 2.
    JB_FRAME_STORE: u16 = 0x7380;
    AGC_COEF: [AgcCoef; CHANNELS] = 0x43bd;
    COD_ENC_TICK_TCB: crate::cod::TickTcb = 0x43d5;
    COD_DEC_TICK_TCB: crate::cod::TickTcb = 0x43e3;
    /// Each coder channel's object of the encoder tick.
    COD_OBJ_A_PTRS: [crate::mem::Ptr<crate::agc::CodObj>; CHANNELS] = 0x43de;
    /// As `COD_OBJ_A_PTRS` for the decoder tick.
    COD_OBJ_B_PTRS: [crate::mem::Ptr<crate::agc::CodObj>; CHANNELS] = 0x43ec;
    COD_ENC_CTRL: [crate::rtp::EncCtrl; CHANNELS] = 0x43f1;
    /// First data word of `ECMD_COD_CH` of coder channel 0; bit 15 enables
    /// the channel.  The next channel's word is 0x28 words on.
    COD_CH_SAVED_CMD: u16 = 0x43f7;
    COD_DEC_CTRL: [DecCtrl; CHANNELS] = 0x4491;
    RTP_PT_TABLE: [[PayloadType; 15]; CHANNELS] = 0x4519;
    /// The payload type table that each channel starts with.
    RTP_PT_DEFAULT: [PayloadType; 15] = 0xb508;
    /// Input sample of each coder channel.
    COD_ENC_IN_SAMPLE: [u16; CHANNELS] = 0x4591;
    /// The decoder's timestamp of each coder channel.
    COD_DEC_TICK_COUNT: [U32; CHANNELS] = 0x0ee7;
    /// The signal array: a module's input is an index into the array.
    SIG_ARRAY: u16 = 0xa020;
    /// The outputs of the coder channels in the signal array.
    SIG_ARRAY_COD_OUT: [u16; CHANNELS] = 0xa038;
    /// The two outputs of each signaling channel in the signal array.
    SIG_ARRAY_SIG_OUT: [[u16; 2]; CHANNELS] = 0xa048;
    /// The stage of each signaling channel, a code pointer.
    SIG_RUN_STAGE: [U32; CHANNELS] = 0xa061;
    /// Address of each running signaling channel's `sig::Task`, else 0.
    SIG_CH_PTR: [u16; CHANNELS] = 0xa069;
    SIG_TASK_TABLE: [crate::sig::Task; CHANNELS] = 0xa06f;
    /// Address of the state memory of each AGC resource; four entries.
    AGC_MEM_TBL: u16 = 0xb4a2;
    /// Memory blocks of each coder resource: two of the encoder and two
    /// of the decoder in the first four words.
    COD_RES_MEM_TABLE: [[u16; 12]; CHANNELS] = 0xb4a6;
    /// Memory of the encoder tasks, then of the decoder tasks.
    COD_CH_MEM_TABLE: [[crate::cod::TaskMem; CHANNELS]; 2] = 0xb4d6;
    /// Per DPNR: the ROM demodulator's and modulator's state, the base of
    /// the pump's state, and the top of the task's stack.
    FAX_DEMOD_MEM: [[u16; 3]; CHANNELS] = 0xb4e6;
    FAX_MOD_MEM: [[u16; 3]; CHANNELS] = 0xb4f2;
    /// Per fax standard (0 silence, 1 V.21, up to 9 V.17 at 14400 bit/s):
    /// bytes per 0.625 ms times 4096 for `fax_ms_to_bytes`.
    FAX_RATE_TBL: [u16; 10] = 0xb4fe;
    /// The instance of each channel's running pump: `fax_dp::ModInst` or
    /// `fax_dp::DemodInst`.
    FAX_ARG_BLOCKS: [[u16; 8]; CHANNELS] = 0xb79e;
    FAX_DP_CFG: [crate::fax::DpCfg; CHANNELS] = 0xb7be;
    /// The packet of the decoder trace (`trace.rs`): three header words,
    /// then the record of 31 fields of two words.
    COD_TRACE_HEADER: [u16; 3] = 0xc4f7;
    COD_TRACE_RECORD: [u16; 62] = 0xc4fa;
    /// Bits 1 and 0: the decoder trace runs, for the state's word 0x1C 1
    /// or another value.
    COD_TRACE_FLAGS: u16 = 0xfff5;
    /// Bit per coder channel: the jitter buffer asked for a resync.
    JB_TRACE_RESYNC_MASK: u16 = 0xfff9;
    /// Trace cells: the step of the packet path that decided, what the
    /// path did with the packet, and the branch of the size adjustment.
    JB_TRACE_DECISION: u16 = 0xfffa;
    JB_TRACE_ACTION: u16 = 0xfffb;
    JB_TRACE_CODE: u16 = 0xfffc;
    /// Data ROM: the phase steps of the two tones of DTMF digits 0 to 15.
    DTMF_FREQ_TABLE: [[u16; 2]; 16] = 0x8093;
}

/// Coder channels, and resources of most other kinds.
pub const CHANNELS: usize = 4;

/// Whether a six-bit input field of `word` names no word of `SIG_ARRAY`,
/// which holds the signals 0x00 to 0x2F of the driver's `ECMD_IX_SIG`;
/// `mask` has bit 5 of each field.
pub fn past_signals(word: u16, mask: u16) -> bool {
    word & word << 1 & mask != 0
}

/// Record of `ECMD_AGC_COEF`.
#[repr(C)]
pub struct AgcCoef {
    /// Not part of the command.
    pub state: u16,
    pub coef: [u16; 5],
}

/// Decoder and jitter buffer control of a coder channel.
#[repr(C)]
pub struct DecCtrl {
    pub jb: Ptr<crate::jb::JbState>,
    /// The decoder's memory block; the last storage node of the jitter
    /// buffer sits in the two words below.
    pub mem: Ptr<crate::jb::Node>,
    /// Address of a second memory block, from `COD_RES_MEM_TABLE`.
    pub mem2: u16,
    /// The AGC's stage and its argument, as in `agc::CodObj`.
    pub agc_stage: U32,
    pub agc_arg: Ptr<AgcCoef>,
    /// Data words 3 and 1 of `ECMD_COD_CH`, counted from 0.
    pub cmd_word3: u16,
    pub cmd_word1: u16,
    /// First data word of `ECMD_COD_CHJB`.
    pub jb_cfg: u16,
    /// Bit 0 of `jb_cfg`: adaptive jitter buffer.
    pub jb_adaptive: u16,
    /// High byte of `jb_cfg`: scaling factor.
    pub jb_scaling: u16,
    pub jb_initial_size: u16,
    pub jb_min_size: u16,
    pub jb_max_size: u16,
    /// Samples of a lost frame for a coder without an entry in
    /// `COD_FRAME_LEN_TBL`.
    pub frame_samples: u16,
    /// Bits 7..6 come from `ECMD_COD_CHDECSTAT`.
    pub dec_status: u16,
    /// Nonzero: COD command 0x17 reports 0 sources.  Probably set while
    /// the receiver has no synchronized stream.
    pub rx_unsynced: u16,
    /// The channel's word of `SIG_ARRAY_COD_OUT`.
    pub out_sample: Ptr<u16>,
    /// The channel's word of `COD_ENC_IN_SAMPLE`.
    pub in_sample: Ptr<u16>,
    /// Index into `COD_CH_STATUS`.
    pub channel: u16,
    /// Linear factor of GAIN2 of `ECMD_COD_CH`; 0x800 is 0 dB.
    pub gain: u16,
    /// The decoder's timestamp, which the decoder tick counts up.
    pub dec_ts: Ptr<U32>,
    /// The decoder task, or 0xFFFF.
    pub task: u16,
    /// The channel's 30 words of `RTP_PT_TABLE`.
    pub pt_table: Ptr<u16>,
    /// Factor of the jitter estimate for a late packet.
    pub jb_late_factor: u16,
    /// 9 with bit 6 of `jb_cfg` set, else 4: the right shift that
    /// smooths the jitter estimate.
    pub jb_late_scaling: u16,
    /// Right shift that lets the size and the delay estimates decay.
    pub jb_decay_shift: u16,
    /// The low limit of the size is the size times this, in units of
    /// 1/0x8000.
    pub jb_low_factor: u16,
    /// The high limit of the size is the size plus this.
    pub jb_high_margin: u16,
    pub csrc_count: u16,
    pub csrc: [U32; 2],
}

const _: () = assert!(
    offset_of!(DecCtrl, dec_status) == 2 * 0xf
        && offset_of!(DecCtrl, channel) == 2 * 0x13
        && offset_of!(DecCtrl, jb_late_scaling) == 2 * 0x19
        && size_of::<DecCtrl>() == 2 * 0x22
        && size_of::<AgcCoef>() == 2 * 6
);

/// An entry of the payload type table: two coder types.  Bits 14..8 of
/// each word hold the received payload type; the low byte belongs to the
/// transmit side.
#[repr(C)]
pub struct PayloadType(pub [u16; 2]);

#[cfg(test)]
mod tests {
    use super::NAMES;

    #[test]
    fn addresses_match_the_symbol_file() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../symbols/rom.sym");
        let text = std::fs::read_to_string(path).unwrap();
        for (name, addr) in NAMES {
            let line = format!("data {addr:04x} {}", name.to_lowercase());
            assert!(text.lines().any(|l| l == line), "{line}");
        }
    }
}
