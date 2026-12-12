//! Tone detector (MFTD): the detector command and the coefficient
//! commands.
//!
//! The coefficient commands ignore the channel of CMD1.  The answering
//! tone and
//! disconnect coefficients live in every instance, and a write stores them
//! in all instances; the user-defined tones and the VAD coefficients are in
//! tables that instance 0 points at.

use core::mem::offset_of;

use crate::cmd::{Cmd, command_error};
use crate::coin;
use crate::data::{
    ATD_STATE_PTRS, CHANNELS, COD_CH_STATUS, DIS_STATE_PTRS, EVENT_CANCEL_HOOK, EVENT_SEND_HOOK,
    MFTD_CMD_STORE, MFTD_EVENTS_HOOK, MFTD_INST, MFTD_STATUS_HOOK, MFTD_TONE_COEFS,
    MFTD_TONE_DET_WORK, MFTD_TONE_STATE_PTRS, MFTD_VAD_COEFS, MFTD_VAD_INIT_HOOK,
    MFTD_VAD_PROCESS_HOOK, MFTD_VAD_RESET_HOOK, MFTD_VAD_STATE_PTRS, MFTD_VAD_WORK, SIG_CH_CFG,
    SIG_TASK_TABLE, SYS_FLAGS0, TICK_COUNTER,
};
use crate::mem::{Ptr, U32, addr, at};
use crate::rom::{code_ptr, stage_bypass};
use crate::sig::Task;

/// A tone detector instance.
#[repr(C)]
pub struct Inst {
    /// The data words of `ECMD_SIG_MFTD` that the instance runs with.
    pub cmd: [u16; 3],
    /// The channel's word of `COD_CH_STATUS`.
    pub status: Ptr<u16>,
    /// The signaling channel.
    pub channel: u16,
    /// The user-defined tones that the coefficient commands work on: the
    /// single tone in the high byte, the dual tone in the low byte.  Only
    /// the word of instance 0 counts; the start of a detector keeps it.
    pub udg_select: u16,
    /// The place of the next sample in `buf`.
    pub sample: u16,
    /// Blocks of 8 samples since the last report, from 0xFFFE at the start
    /// of the detector.
    pub blocks: u16,
    pub report: Report,
    /// The last 8 samples of each direction.
    pub buf: [[u16; 8]; 2],
    pub atd: [Atd; 2],
    pub dis: [Dis; 2],
    pub vad: Vad,
    pub tone: ToneDet,
}

/// What the 10 ms report saw last.  The start of the detector clears the
/// words.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Report {
    /// `result` of the upstream disconnect tone detector.
    pub dis: u16,
    /// Bits 2..1 of `result` of the upstream answering tone detector, and
    /// its `reversals`.
    pub atd: [u16; 2],
    /// Bit 4 of the upstream single tones, from the last report and the
    /// one before.
    pub cng: [u16; 2],
    /// The status code of each direction.
    pub codes: [u16; 2],
}

/// Answering tone detector of one direction.
#[repr(C)]
pub struct Atd {
    /// Address of the state, from `ATD_STATE_PTRS`; word 0xF holds the
    /// tone's level.
    pub state: u16,
    /// 0x8000 from the start of the detector.
    pub word1: u16,
    _2: u16,
    /// The sample that the detector takes next.
    pub sample: u16,
    /// Bit 2: the answering tone; bit 1: with amplitude modulation.
    pub result: u16,
    _5: u16,
    /// Bit 0: with phase reversals; the status code takes up to 3.
    pub reversals: u16,
    /// Bits 1..0 are ATD of the direction's word of `ECMD_SIG_MFTD`.
    pub mode: u16,
    _8: u16,
    pub coef: [u16; 8],
}

/// Disconnect tone detector of one direction.
#[repr(C)]
pub struct Dis {
    /// Addresses of two state blocks, from `DIS_STATE_PTRS`, around
    /// 0x83AC from the start of the detector.  Words 8 and 9 of the second
    /// block hold the tone's level.
    pub state: u16,
    pub word1: u16,
    pub state2: u16,
    /// The sample that the detector takes next.
    pub sample: u16,
    /// Not 0 while the detector finds the tone.
    pub result: u16,
    pub coef: [u16; 2],
}

#[repr(C)]
pub struct Vad {
    /// Address of the state, from `MFTD_VAD_STATE_PTRS`.
    pub state: u16,
    /// Address of the work buffer that the instances share.
    pub work: u16,
    /// Address of the coefficients of the VAD's filter.
    pub filter: u16,
    /// The VAD's decision.
    pub flag: u16,
    /// The five coefficient words.
    pub coefs: Ptr<u16>,
}

/// The state of a VAD.
#[repr(C)]
pub struct VadState {
    /// The filter's last two outputs and inputs.
    y: [U32; 2],
    x: [u16; 2],
    /// Per level of `mftd_vad_energy_to_bin`, the 10 ms periods at that
    /// level since the histogram was cleared.
    hist: [u16; HIST_BINS],
    /// The energy of the current 10 ms period.
    energy: U32,
    /// Blocks of 8 samples in the period.
    blocks: u16,
    /// Evaluations in a row that found the peaks of the histogram below
    /// the threshold.
    below: u16,
    /// Periods since the last evaluation.
    periods: u16,
}

const HIST_BINS: usize = 0x32;

/// Detector of the user-defined tones.
#[repr(C)]
pub struct ToneDet {
    /// Address of the state, from `MFTD_TONE_STATE_PTRS`.
    pub state: u16,
    /// Address of the work buffer that the instances share.
    pub work: u16,
    /// Address of the detector's constant tables.
    pub tables: u16,
    /// Two words, data words 6 and 7 of `ECMD_MFTD_ATD_COEF`.
    pub coefs: Ptr<U32>,
    /// Not 0 for status code 1.  Cleared when MH of `ECMD_SIG_MFTD`
    /// changes on a running detector.
    pub word4: u16,
    /// Per direction, a bit for each single tone and each dual tone that
    /// the detector finds.
    pub single_hits: [u16; 2],
    pub dual_hits: [u16; 2],
    /// The calling tone event compares the high byte with the low byte,
    /// and takes the high byte for the volume.
    pub word9: u16,
    /// SINGLE and DUAL of each direction's word of `ECMD_SIG_MFTD`.
    pub single_mask: [u16; 2],
    pub dual_mask: [u16; 2],
    /// MH of `ECMD_SIG_MFTD`.
    pub mh: u16,
    /// Eight single tones of four words.
    pub single: Ptr<u16>,
    /// A word per single tone.
    pub single_word: Ptr<u16>,
    /// Three dual tones of seven words.
    pub dual: Ptr<u16>,
    /// A word per dual tone.
    pub dual_word: Ptr<u16>,
}

const _: () = assert!(
    offset_of!(Inst, atd) == 2 * 0x1f
        && offset_of!(Inst, dis) == 2 * 0x41
        && offset_of!(Inst, vad) == 2 * 0x4f
        && offset_of!(Inst, tone) == 2 * 0x54
        && size_of::<Inst>() == 2 * 0x67
        && size_of::<VadState>() == 2 * VAD_STATE_WORDS
        && coin::WORDS <= VAD_STATE_WORDS
);

const SINGLE_TONES: u16 = 8;
const DUAL_TONES: u16 = 3;

// Two inlined copies make the handler a third larger.
#[inline(never)]
unsafe fn atd_unpack(atd: *mut Atd, data: *const u16) {
    unsafe {
        let coef = &mut (*atd).coef;
        let (d1, d3, d4) = (*data.add(1), *data.add(3), *data.add(4));
        coef[0] = *data;
        coef[2] = d1 >> 1 & 0x7f80;
        coef[3] = d1 << 8;
        coef[1] = *data.add(2);
        coef[4] = d3 >> 8;
        coef[5] = d3 & 0xff;
        coef[6] = d4 >> 8;
        coef[7] = d4 & 0xff;
    }
}

unsafe fn atd_pack(data: *mut u16, atd: *const Atd) {
    unsafe {
        let coef = &(*atd).coef;
        *data = coef[0];
        *data.add(1) = coef[2] << 1 & 0xff00 | coef[3] >> 8;
        *data.add(2) = coef[1];
        *data.add(3) = coef[4] << 8 | coef[5] & 0xff;
        *data.add(4) = coef[6] << 8 | coef[7] & 0xff;
    }
}

/// `ECMD_MFTD_ATD_COEF`, RES 0x0D.
///
/// Seven words: five that hold the eight coefficients of an answering
/// tone detector, with the bytes of words 2, 4, and 5 as separate
/// coefficients, and two of the tone detector.  A write stores them in
/// both detectors of the four instances; a read returns the first
/// detector of instance 0.  A write of another length than seven, or a
/// read of more words, is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn res_cmd_mftd_atd_coef(cmd: *mut u16) {
    unsafe {
        let data = cmd.add(2);
        let tail = data.add(5).cast::<U32>();
        let mut inst = MFTD_INST.cast::<Inst>();
        if Cmd(cmd).is_read() {
            if !Cmd(cmd).read_fits(7) {
                return;
            }
            *tail = *(*inst).tone.coefs.get();
            return atd_pack(data, &raw const (*inst).atd[0]);
        }
        if Cmd(cmd).len() != 7 {
            return command_error();
        }
        for _ in 0..CHANNELS as u16 {
            atd_unpack(&raw mut (*inst).atd[0], data);
            atd_unpack(&raw mut (*inst).atd[1], data);
            *(*inst).tone.coefs.get() = *tail;
            inst = inst.add(1);
        }
    }
}

unsafe fn dis_unpack(dis: *mut Dis, data: *const u16) {
    unsafe {
        (*dis).coef[0] = *data;
        (*dis).coef[1] = *data.add(1) << 8;
    }
}

/// `ECMD_MFTD_DIS_COEF`, RES 0x0E.
///
/// Two words; the second coefficient is the low byte of word 2, kept in
/// the high byte.  A write stores them in both disconnect tone detectors
/// of the four instances; a read returns the first detector of instance
/// 0.  A write of another length than two, or a read of more words, is a
/// command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn res_cmd_mftd_dis_coef(cmd: *mut u16) {
    unsafe {
        let data = cmd.add(2);
        let mut inst = MFTD_INST.cast::<Inst>();
        if Cmd(cmd).is_read() {
            if !Cmd(cmd).read_fits(2) {
                return;
            }
            let coef = &(*inst).dis[0].coef;
            *data = coef[0];
            *data.add(1) = coef[1] >> 8;
            return;
        }
        if Cmd(cmd).len() != 2 {
            return command_error();
        }
        for _ in 0..CHANNELS as u16 {
            dis_unpack(&raw mut (*inst).dis[0], data);
            dis_unpack(&raw mut (*inst).dis[1], data);
            inst = inst.add(1);
        }
    }
}

/// `ECMD_MFTD_UDG_SINGLE_COEF`, RES 0x12.
///
/// Word 1 selects one of eight single tones.  A write of one word only
/// selects; of three words, also stores words 2 and 3; of six words, all
/// five parameters, the last one a byte; another length is a command
/// error.  A read returns up to six words of the selected tone.  A read
/// of more words, or with a selection out of range, is a command error:
/// the selection is whatever the memory held until the first write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn res_cmd_mftd_udg_single_coef(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let mut data = cmd.add(2);
        let inst = MFTD_INST.cast::<Inst>();
        if c.is_read() {
            let index = (*inst).udg_select >> 8;
            if index >= SINGLE_TONES || !c.read_fits(6) {
                return command_error();
            }
            let tone = (*inst).tone.single.get().wrapping_add(4 * index as usize);
            let word = (*inst).tone.single_word.get().wrapping_add(index as usize);
            *data = index;
            *data.add(1) = *tone.add(3);
            *data.add(2) = *word;
            *data.add(3) = *tone;
            *data.add(4) = *tone.add(1);
            *data.add(5) = *tone.add(2) & 0xff;
            return;
        }
        let len = c.len();
        let index = if len == 0 { SINGLE_TONES } else { *data & 0xf };
        'error: {
            if index >= SINGLE_TONES {
                break 'error;
            }
            if len != 1 && len != 3 && len != 6 {
                break 'error;
            }
            data = data.add(1);
            (*inst).udg_select = (*inst).udg_select & 0xff | index << 8;
            if len == 1 {
                return;
            }
            if len != 3 && len != 6 {
                break 'error;
            }
            let tone = (*inst).tone.single.get().wrapping_add(4 * index as usize);
            *(*inst).tone.single_word.get().wrapping_add(index as usize) = *data.add(1);
            *tone.add(3) = *data;
            if len == 6 {
                *tone = *data.add(2);
                *tone.add(1) = *data.add(3);
                *tone.add(2) = *data.add(4) & 0xff;
            }
            return;
        }
        command_error();
    }
}

/// `ECMD_MFTD_UDG_DUAL_COEF`, RES 0x13.
///
/// Word 1 selects one of three dual tones.  A write of one word only
/// selects; of four words, also stores words 2 to 4, the last one a
/// byte; of nine words, all eight parameters.  A read returns up to nine
/// words of the selected tone.
///
/// The selection behaves as in [`res_cmd_mftd_udg_single_coef`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn res_cmd_mftd_udg_dual_coef(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let mut data = cmd.add(2);
        let inst = MFTD_INST.cast::<Inst>();
        if c.is_read() {
            let index = (*inst).udg_select & 0xff;
            if index >= DUAL_TONES || !c.read_fits(9) {
                return command_error();
            }
            let tone = (*inst).tone.dual.get().wrapping_add(7 * index as usize);
            let word = (*inst).tone.dual_word.get().wrapping_add(index as usize);
            *data = index;
            *data.add(1) = *tone.add(6);
            *data.add(2) = *word;
            *data.add(3) = *tone.add(5);
            *data.add(4) = *tone;
            *data.add(5) = *tone.add(1);
            *data.add(6) = *tone.add(2);
            *data.add(7) = *tone.add(3);
            *data.add(8) = *tone.add(4);
            return;
        }
        let len = c.len();
        let index = if len == 0 { DUAL_TONES } else { *data & 0xf };
        'error: {
            if index >= DUAL_TONES {
                break 'error;
            }
            if len != 1 && len != 4 && len != 9 {
                break 'error;
            }
            data = data.add(1);
            (*inst).udg_select = (*inst).udg_select & 0xff00 | index;
            if len == 1 {
                return;
            }
            if len != 4 && len != 9 {
                break 'error;
            }
            let tone = (*inst).tone.dual.get().wrapping_add(7 * index as usize);
            *tone.add(6) = *data;
            *(*inst).tone.dual_word.get().wrapping_add(index as usize) = *data.add(1);
            *tone.add(5) = *data.add(2) & 0xff;
            if len == 9 {
                *tone = *data.add(3);
                *tone.add(1) = *data.add(4);
                *tone.add(2) = *data.add(5);
                *tone.add(3) = *data.add(6);
                *tone.add(4) = *data.add(7);
            }
            return;
        }
        command_error();
    }
}

/// The largest word 3 of the VAD command: 100 in the upper field.
const VAD_WORD3_MAX: u16 = 0xc9f;

/// RES 0x14: the five VAD coefficients in three words.
///
/// Word 1 is coefficient 0, the bytes of word 2 are coefficients 1 and
/// 4, and word 3 holds coefficient 3 above the five bits of coefficient
/// 2.  A write limits word 3 to 0xC9F.  A write of another length
/// than three, or a read of more words, is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn res_cmd_mftd_vad_coef(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let coef = (*MFTD_INST.cast::<Inst>()).vad.coefs.get();
        if c.is_read() {
            if !c.read_fits(3) {
                return;
            }
            c.set(0, *coef);
            c.set(1, *coef.add(1) << 8 | *coef.add(4));
            c.set(2, *coef.add(3) << 5 | *coef.add(2));
            return;
        }
        if c.len() != 3 {
            return command_error();
        }
        let (w1, mut w2) = (c.get(1), c.get(2));
        *coef = c.get(0);
        *coef.add(1) = w1 >> 8;
        *coef.add(4) = w1 & 0xff;
        let above = w2 > VAD_WORD3_MAX;
        if above {
            w2 = VAD_WORD3_MAX;
        }
        *coef.add(2) = w2 & 0x1f;
        *coef.add(3) = w2 >> 5;
    }
}

/// Words of a VAD's state.
const VAD_STATE_WORDS: usize = 0x3d;

/// Hook 0x1F6: the default VAD coefficients.  The boot
/// code calls the hook for each instance.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mftd_vad_init(vad: *mut Vad) {
    unsafe {
        let coefs = (*vad).coefs.get();
        *coefs = 0xe8;
        *coefs.add(1) = 0xc8;
        *coefs.add(2) = 4;
        *coefs.add(3) = 0x3c;
        *coefs.add(4) = 3;
    }
}

/// Hook 0x1F4: the start of a detector clears the VAD's
/// decision and state, and limits the coefficients: coefficient 1 to
/// 0x32 through 0xFF, 2 to 0x1F, 3 to 0x64, and 4 to 0xFF.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mftd_vad_reset(vad: *mut Vad) {
    unsafe {
        let coefs = (*vad).coefs.get();
        (*vad).flag = 0;
        *coefs.add(1) = (*coefs.add(1)).clamp(0x32, 0xff);
        *coefs.add(2) = (*coefs.add(2)).min(0x1f);
        *coefs.add(3) = (*coefs.add(3)).min(0x64);
        *coefs.add(4) = (*coefs.add(4)).min(0xff);
        let state = (*(&raw const (*vad).state).cast::<Ptr<u16>>()).get();
        core::ptr::write_bytes(state, 0, VAD_STATE_WORDS);
    }
}

const EN: u16 = 0x8000;
/// `ECMD_SIG_MFTD`: ETA, ETD, and ETC, which send an RFC 2833 event for
/// an answering tone, a disconnect tone, and a calling tone.
const ETA: u16 = 0x4000;
const ETD: u16 = 0x2000;
const ETC: u16 = 0x1000;
const EVENTS: u16 = ETA | ETD | ETC;
const VAD: u16 = 0x100;
const MH: u16 = 0x80;
/// The coin deposit tone detector (`coin.rs`), which takes the VAD's
/// state, so that VAD and COIN exclude each other.
const COIN: u16 = 0x800;

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// The hook's routine, `evtx_event_cancel`: ends the
    /// channel's event when the event has the number `-neg_id`.
    /// `bindings.toml` has the registers; the routine keeps `r0` and
    /// `r4`, and changes `r5` and `a2`.
    #[link_name = "__carmel_call_event_cancel"]
    fn event_cancel(hook: u32, task: *mut Task, neg_id: u16);
}

#[cfg(not(target_arch = "msp430"))]
unsafe fn event_cancel(_hook: u32, task: *mut Task, neg_id: u16) {
    crate::rom::host::event_cancel(crate::mem::addr(task), neg_id);
}

/// End the channel's event `id` through the hook.
unsafe fn end_event(task: *mut Task, id: u16) {
    unsafe { event_cancel((*EVENT_CANCEL_HOOK).0, task, id.wrapping_neg()) }
}

/// `ECMD_SIG_MFTD`, SIG 0x05.
///
/// | Word | Content |
/// |---|---|
/// | 0 | Bit 15 EN, bits 14..12 ETA, ETD, and ETC, bit 11 COIN, bit 8 VAD, bit 7 MH, bits 1..0 the resource |
/// | 1, 2 | Upstream and downstream: bits 14..12 DUAL, bits 11..10 ATD, bit 9 DIS, bits 7..0 SINGLE |
///
/// A read returns up to the three stored words.  Command errors: a channel
/// of 4 or more, a read of more than three words, a write of another
/// length than 3, a write with another resource than the running
/// detector's, and EN with both VAD and COIN.  A write with EN 0 clears bits 14..12 of word 0 in the
/// command buffer.  With the detector running, for each of ETA, ETD, and
/// ETC that the instance has set and the new word has clear, the write
/// ends the event 4, 3, or 5 of the channel.  Then, by EN of the stored
/// and of the new word:
///
/// - **Both 1:** a change of MH clears a word of the tone detector, a
///   change of VAD the VAD's decision, and a change of COIN the VAD's
///   state.
/// - **0 to 1:** a command error with the signaling channel disabled, or
///   with a resource that runs on another channel.  Puts `mftd_task_start`
///   and the instance into the channel's record, clears bits 15..8, 3,
///   and 2 of the channel's status word, and resets the instance.
/// - **EN 1:** stores the words in the instance, and spreads MH and the
///   fields of words 1 and 2 over the detectors.
/// - **1 to 0:** puts the bypass stage into the channel's record and
///   clears the status bits through the instance.
///
/// A write without a command error stores the three words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_cmd_mftd(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        if c.cmd1() & 0xc != 0 {
            return command_error();
        }
        let ch = c.channel();
        let store = (&raw mut (*MFTD_CMD_STORE)[ch]).cast::<u16>();
        let data = cmd.add(2);
        if c.is_read() {
            if !c.read_fits(3) {
                return;
            }
            return core::ptr::copy_nonoverlapping(store, data, 3);
        }
        if c.len() != 3 {
            return command_error();
        }
        let mut new = *data;
        let old = *store;
        let res = new & 3;
        if old & EN != 0 && res != old & 3 || new & EN != 0 && new & (VAD | COIN) == VAD | COIN {
            return command_error();
        }
        let inst = &raw mut (*MFTD_INST)[res as usize];
        let task = &raw mut (*SIG_TASK_TABLE)[ch];
        if new & EN == 0 {
            new &= !EVENTS;
            *data = new;
        }
        // The instance is the channel's only while the detector runs.
        let ended = if old & EN != 0 {
            (*inst).cmd[0] & EVENTS & !new
        } else {
            0
        };
        if ended & ETA != 0 {
            end_event(task, 4);
        }
        if ended & ETD != 0 {
            end_event(task, 3);
        }
        if ended & ETC != 0 {
            end_event(task, 5);
        }
        if new & EN != 0 {
            if old & EN != 0 {
                if (new ^ old) & MH != 0 {
                    (*inst).tone.word4 = 0;
                }
                if (new ^ old) & VAD != 0 {
                    (*inst).vad.flag = 0;
                }
                if (new ^ old) & COIN != 0 {
                    let state = at::<u16>((*inst).vad.state);
                    core::ptr::write_bytes(state, 0, VAD_STATE_WORDS);
                }
            } else {
                if *SIG_CH_CFG.add(ch) & EN == 0 {
                    return command_error();
                }
                for other in 0..CHANNELS {
                    let word = (*MFTD_CMD_STORE)[other][0];
                    if word & EN != 0 && word & 3 == res {
                        return command_error();
                    }
                }
                start(ch, res as usize, inst, task);
            }
            apply(inst, data);
        } else if old & EN != 0 {
            (*task).stage[3] = U32(stage_bypass());
            (*task).arg[3] = 0;
            *(*inst).status.get() &= 0xf3;
        }
        core::ptr::copy_nonoverlapping(data, store, 3);
    }
}

/// Reset an instance for a signaling channel, and hook the detector into
/// the channel's record.
unsafe fn start(ch: usize, res: usize, inst: *mut Inst, task: *mut Task) {
    unsafe {
        (*task).stage[3] = U32(code_ptr!(mftd_task_start));
        (*task).arg[3] = addr(inst);
        let status = COD_CH_STATUS.add(ch);
        (*inst).status.set(status);
        (*inst).blocks = 0xfffe;
        (*inst).channel = ch as u16;
        (*inst).sample = 0;
        (*inst).report = Report::default();
        *status &= 0xf3;
        for i in 0..2 {
            let atd = &mut (*inst).atd[i];
            atd.state = (*ATD_STATE_PTRS)[res][i];
            atd.word1 = 0x8000;
            let dis = &mut (*inst).dis[i];
            dis.state = (*DIS_STATE_PTRS)[0][res][i];
            dis.word1 = 0x83ac;
            dis.state2 = (*DIS_STATE_PTRS)[1][res][i];
        }
        (*inst).tone.state = (*MFTD_TONE_STATE_PTRS)[res];
        (*inst).tone.work = addr(MFTD_TONE_DET_WORK);
        (*inst).vad.state = (*MFTD_VAD_STATE_PTRS)[res];
        (*inst).vad.work = addr(MFTD_VAD_WORK);
    }
}

/// Store the command in the instance.
unsafe fn apply(inst: *mut Inst, data: *const u16) {
    unsafe {
        let words = [*data, *data.add(1), *data.add(2)];
        (*inst).cmd = words;
        (*inst).tone.mh = (words[0] & MH) >> 7;
        for i in 0..2 {
            let w = words[1 + i];
            (*inst).tone.single_mask[i] = w & 0xff;
            (*inst).tone.dual_mask[i] = w >> 12 & 7;
            let mode = &mut (*inst).atd[i].mode;
            *mode = *mode & !3 | w >> 10 & 3;
        }
    }
}

/// Words of the default tone detector coefficients.
const TONE_COEF_WORDS: usize = 0x42;
/// Data addresses of constant tables: the default tone detector
/// coefficients, the VAD's filter, and the tone detector's tables.
const TONE_COEF_DEFAULTS: *const u16 = at(0x9dfb);
const VAD_FILTER: u16 = 0x9e3d;
const TONE_TABLES: u16 = 0x9dd3;
/// Bit 14 of `SYS_FLAGS0` starts every detector at once; otherwise a
/// detector starts in the sample whose phase, bits 2..1 of
/// `TICK_COUNTER`, equals its channel.
const START_NOW: u16 = 0x4000;
/// Fields of the direction words of `ECMD_SIG_MFTD`.
const ATD: u16 = 0xc00;
const DIS: u16 = 0x200;
const TONES: u16 = 0x70ff;
/// Samples in a block, and blocks between two reports: 10 ms.
const BLOCK: usize = 8;
const REPORT_BLOCKS: u16 = 10;

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (H) ROM 0xC488 and 0xD6A2: the defaults of an answering tone and a
    /// disconnect tone detector; ROM 0xC4B8 and 0xD6AE clear their state
    /// for a start; ROM 0xC4EA and 0xD6C6 take the detector's `sample`.
    fn atd_init(atd: *mut Atd);
    fn dis_det_init(dis: *mut Dis);
    fn atd_reset(atd: *mut Atd);
    fn dis_det_reset(dis: *mut Dis);
    fn atd_process_sample(atd: *mut Atd);
    fn dis_det_process_sample(dis: *mut Dis);
    /// (H) ROM 0x1EEFE, 0x1EF36, and 0x1EDD2: the same for the
    /// user-defined tones, the last with a block of each direction and the
    /// enabled fields of the instance's words.  `bindings.toml` has the
    /// registers.
    fn mftd_tone_det_init(tone: *mut ToneDet);
    fn mftd_tone_det_reset(tone: *mut ToneDet);
    fn mftd_tone_det_process(tone: *mut ToneDet, up: *mut u16, down: *mut u16, enables: u16);
    /// The hooks of the VAD's defaults and start, and of a block.
    #[link_name = "__carmel_call_vad_hook"]
    fn vad_hook(hook: u32, vad: *mut Vad);
    #[link_name = "__carmel_call_vad_block"]
    fn vad_block(hook: u32, vad: *mut Vad, up: *mut u16, down: *mut u16);
    /// The status and the event hooks of the report.
    #[link_name = "__carmel_call_mftd_status"]
    fn status_hook(hook: u32, inst: *mut Inst);
    #[link_name = "__carmel_call_mftd_events"]
    fn events_hook(hook: u32, inst: *mut Inst, task: *mut Task);
    /// The hook's routine, `evtx_event_update`.
    #[link_name = "__carmel_call_event_send"]
    fn event_send(hook: u32, task: *mut Task, word: u16, id: u16, duration: u16, step: u16);
}

#[cfg(not(target_arch = "msp430"))]
use host_detectors::*;

/// The ROM routines and the hooks on a host: each call records its name
/// and arguments.
#[cfg(not(target_arch = "msp430"))]
pub(crate) mod host_detectors {
    use super::{Atd, Dis, Inst, ToneDet, Vad};
    use crate::mem::addr;
    use crate::sig::Task;
    use std::cell::RefCell;

    thread_local!(pub static CALLS: RefCell<Vec<(&'static str, Vec<u16>)>> = const { RefCell::new(Vec::new()) });

    fn record(name: &'static str, args: &[u16]) {
        CALLS.with(|c| c.borrow_mut().push((name, args.to_vec())));
    }

    /// The calls since the last `take`.
    #[cfg(test)]
    pub fn take() -> Vec<(&'static str, Vec<u16>)> {
        CALLS.with(|c| std::mem::take(&mut *c.borrow_mut()))
    }

    pub unsafe fn atd_init(atd: *mut Atd) {
        record("atd_init", &[addr(atd)])
    }
    pub unsafe fn dis_det_init(dis: *mut Dis) {
        record("dis_det_init", &[addr(dis)])
    }
    pub unsafe fn atd_reset(atd: *mut Atd) {
        record("atd_reset", &[addr(atd)])
    }
    pub unsafe fn dis_det_reset(dis: *mut Dis) {
        record("dis_det_reset", &[addr(dis)])
    }
    pub unsafe fn atd_process_sample(atd: *mut Atd) {
        record("atd", &[addr(atd)])
    }
    pub unsafe fn dis_det_process_sample(dis: *mut Dis) {
        record("dis", &[addr(dis)])
    }
    pub unsafe fn mftd_tone_det_init(tone: *mut ToneDet) {
        record("tone_init", &[addr(tone)])
    }
    pub unsafe fn mftd_tone_det_reset(tone: *mut ToneDet) {
        record("tone_reset", &[addr(tone)])
    }
    pub unsafe fn mftd_tone_det_process(
        tone: *mut ToneDet,
        up: *mut u16,
        down: *mut u16,
        enables: u16,
    ) {
        record("tone", &[addr(tone), addr(up), addr(down), enables])
    }
    pub unsafe fn vad_hook(hook: u32, vad: *mut Vad) {
        record("vad_hook", &[hook as u16, addr(vad)])
    }
    pub unsafe fn vad_block(hook: u32, vad: *mut Vad, up: *mut u16, down: *mut u16) {
        record("vad_block", &[hook as u16, addr(vad), addr(up), addr(down)])
    }
    pub unsafe fn status_hook(hook: u32, inst: *mut Inst) {
        record("status", &[hook as u16, addr(inst)])
    }
    pub unsafe fn events_hook(hook: u32, inst: *mut Inst, task: *mut Task) {
        record("events", &[hook as u16, addr(inst), addr(task)])
    }
    pub unsafe fn event_send(
        hook: u32,
        task: *mut Task,
        word: u16,
        id: u16,
        duration: u16,
        step: u16,
    ) {
        record(
            "event",
            &[hook as u16, addr(task), word, id, duration, step],
        )
    }
}

/// From the start hook: clears the stored words of
/// `ECMD_SIG_MFTD`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mftd_clear_cmd_store() {
    unsafe { core::ptr::write_bytes(MFTD_CMD_STORE.cast::<u16>(), 0, 3 * CHANNELS) }
}

/// From the start hook: the default tone detector
/// coefficients, and each instance's defaults.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mftd_init_all() {
    unsafe {
        core::ptr::copy_nonoverlapping(TONE_COEF_DEFAULTS, MFTD_TONE_COEFS.cast(), TONE_COEF_WORDS);
        for ch in 0..CHANNELS {
            mftd_inst_init(MFTD_INST.cast::<Inst>().add(ch));
        }
    }
}

/// The defaults of an instance's detectors, and the tables
/// that its VAD and tone detector use.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mftd_inst_init(inst: *mut Inst) {
    unsafe {
        for k in 0..2 {
            atd_init(&raw mut (*inst).atd[k]);
            dis_det_init(&raw mut (*inst).dis[k]);
        }
        let vad = &raw mut (*inst).vad;
        (*vad).filter = VAD_FILTER;
        (*vad).coefs.set(MFTD_VAD_COEFS.cast());
        (*vad).flag = 0;
        vad_hook((*MFTD_VAD_INIT_HOOK).0, vad);
        let tone = &raw mut (*inst).tone;
        (*tone).tables = TONE_TABLES;
        (*tone).coefs.set(MFTD_TONE_COEFS.cast());
        mftd_tone_det_init(tone);
    }
}

/// The task state of a started detector: waits for the
/// sample of the channel's phase, clears the detectors' state, and goes
/// to `mftd_task_run`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mftd_task_start(inst: *mut Inst) -> u32 {
    unsafe {
        if *SYS_FLAGS0 & START_NOW == 0 && (*TICK_COUNTER >> 1) & 3 != (*inst).channel {
            return code_ptr!(mftd_task_start);
        }
        for k in 0..2 {
            atd_reset(&raw mut (*inst).atd[k]);
            dis_det_reset(&raw mut (*inst).dis[k]);
        }
        vad_hook((*MFTD_VAD_RESET_HOOK).0, &raw mut (*inst).vad);
        mftd_tone_det_reset(&raw mut (*inst).tone);
        code_ptr!(mftd_task_run)
    }
}

/// The task state of a running detector, once per sample:
/// the sample of each direction goes to `buf` and to the answering tone
/// and disconnect tone detectors of the direction that the instance's
/// words enable.  After a block, the VAD hook takes the block with VAD
/// set, the coin detector the upstream block with COIN set, and the tone
/// detector with a field of MH, DUAL, or SINGLE set;
/// every 10 blocks, the status and the event hooks report.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mftd_task_run(
    inst: *mut Inst,
    up: *mut u16,
    down: *mut u16,
    task: *mut Task,
) -> u32 {
    unsafe {
        let n = (*inst).sample;
        let buf = (&raw mut (*inst).buf).cast::<u16>();
        let samples = [*up, *down];
        *buf.add(n as usize) = samples[0];
        *buf.add(BLOCK + n as usize) = samples[1];
        // Unrolled: loops over the two directions take twice the time.
        let atd = |k: usize| {
            let atd = &raw mut (*inst).atd[k];
            (*atd).sample = samples[k];
            if (*inst).cmd[1 + k] & ATD != 0 {
                atd_process_sample(atd);
            }
        };
        atd(0);
        atd(1);
        let dis = |k: usize| {
            let dis = &raw mut (*inst).dis[k];
            (*dis).sample = samples[k];
            if (*inst).cmd[1 + k] & DIS != 0 {
                dis_det_process_sample(dis);
            }
        };
        dis(0);
        dis(1);
        let mut next = n.wrapping_add(1);
        let mut blocks = (*inst).blocks;
        if next == BLOCK as u16 {
            next = 0;
            blocks = blocks.wrapping_add(1);
            let (up, down) = (buf, buf.add(BLOCK));
            if (*inst).cmd[0] & VAD != 0 {
                vad_block((*MFTD_VAD_PROCESS_HOOK).0, &raw mut (*inst).vad, up, down);
            }
            if (*inst).cmd[0] & COIN != 0 {
                coin::block(at((*inst).vad.state), up);
            }
            let cmd = (*inst).cmd;
            let enables = cmd[0] & MH | cmd[1] & TONES | cmd[2] & TONES;
            if enables != 0 {
                mftd_tone_det_process(&raw mut (*inst).tone, up, down, enables);
            }
        }
        if blocks == REPORT_BLOCKS {
            blocks = 0;
            status_hook((*MFTD_STATUS_HOOK).0, inst);
            events_hook((*MFTD_EVENTS_HOOK).0, inst, task);
        }
        (*inst).sample = next;
        (*inst).blocks = blocks;
        code_ptr!(mftd_task_run)
    }
}

/// Hook 0x1E0, every 10 ms: the status code of each
/// direction, from the detector that comes last in this list and finds a
/// tone:
///
/// | Code | Detector |
/// |---|---|
/// | 1 | `ToneDet::word4`, both directions |
/// | 3 | The VAD's decision, both directions |
/// | 0xC to 0x13 | The lowest single tone of 0 to 7 |
/// | 0x15 | Single tones 5 and 6 |
/// | 0x18 to 0x1A | The lowest dual tone |
/// | 4 or 8, or up to 3 | The answering tone, 8 with amplitude modulation, or the reversals |
/// | 2 | The disconnect tone |
/// | 0x1B to 0x1D | Upstream only: a nickel, a dime, or a quarter, for 100 ms after the coin's deposit tone |
///
/// Bits 12..8 of the channel's status word take the upstream code, and
/// bits 15..13 and 3..2 bits 4..2 and 1..0 of the downstream code.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mftd_update_status(inst: *mut Inst) {
    unsafe {
        let tone = &raw const (*inst).tone;
        let mut all = 0;
        if (*tone).word4 != 0 {
            all = 1;
        }
        if (*inst).vad.flag != 0 {
            all = 3;
        }
        let mut codes = [all; 2];
        for (k, code) in codes.iter_mut().enumerate() {
            let single = (*tone).single_hits[k];
            for bit in (0..8).rev() {
                if single & 1 << bit != 0 {
                    *code = 0xc + bit;
                }
            }
            if single & 0x60 == 0x60 {
                *code = 0x15;
            }
            let dual = (*tone).dual_hits[k];
            for bit in (0..3).rev() {
                if dual & 1 << bit != 0 {
                    *code = 0x18 + bit;
                }
            }
            let atd = &raw const (*inst).atd[k];
            if (*atd).result & 4 != 0 {
                let am = if (*atd).result & 2 != 0 { 8 } else { 4 };
                *code = am | ((*atd).reversals as i16).min(3) as u16;
            }
            if (*inst).dis[k].result != 0 {
                *code = 2;
            }
        }
        if (*inst).cmd[0] & COIN != 0
            && let Some(code) = coin::report(at((*inst).vad.state))
        {
            codes[0] = code;
        }
        (*inst).report.codes = codes;
        let status = (*inst).status.get();
        let old = *status;
        let new = old & 0xf3 | codes[0] << 8 | (codes[1] & 0x1c) << 11 | (codes[1] & 3) << 2;
        if new != old {
            *status = new;
        }
    }
}

/// Hook 0x1E2, every 10 ms after the status: the RFC 2833
/// events of the upstream detectors, through `EVENT_SEND_HOOK`, each
/// enabled by its bit of word 0 and sent when the detector's result
/// changes since the last report:
///
/// - **ETD, event 3:** code 0x36, started when the disconnect tone
///   appears with the downstream detector quiet, and ended when the tone
///   goes.
/// - **ETA, event 4:** codes 0x20 to 0x23, the answering tone, with
///   amplitude modulation, with phase reversals, or both; ended when the
///   tone goes, with the code of the last report.  No event when only the
///   modulation appears, or when the tone stays while the downstream
///   detector finds one too.
/// - **ETC, event 5:** code 0x24, the calling tone (single tone 4), a
///   report late; no event while both directions find the tone and the
///   high byte of `ToneDet::word9` does not exceed the low byte.
///
/// The volume is the level from `level_volume`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mftd_send_events(inst: *mut Inst, task: *mut Task) {
    unsafe {
        let hook = (*EVENT_SEND_HOOK).0;
        let cmd = (*inst).cmd[0];

        let dis = &raw const (*inst).dis[0];
        let found = (*dis).result;
        if cmd & ETD != 0
            && found != (*inst).report.dis
            && (found == 0 || (*inst).dis[1].result == 0)
        {
            let level = at::<U32>((*dis).state2.wrapping_add(8));
            let mut word = level_volume((*level).0 as i32, 7);
            word |= if found != 0 { 0x3640 } else { 0x3680 };
            let duration = ((*dis).coef[1] >> 8).clamp(2, 0x1e) * 0xd6 + 0x126;
            event_send(hook, task, word, 3, duration, 0xca);
        }
        (*inst).report.dis = found;

        let atd = &raw const (*inst).atd[0];
        let found = (*atd).result & 6;
        let reversals = (*atd).reversals;
        let down = (*inst).atd[1].result & 4;
        let [last_found, last_reversals] = (*inst).report.atd;
        if cmd & ETA != 0
            && (found != last_found || reversals != last_reversals)
            && !(found == 2 && last_found == 0)
            && (found == 0 || down == 0)
        {
            let mut duration = (*atd).coef[5].wrapping_mul(0x50).wrapping_add(0xa0);
            let step = (*atd).coef[7].wrapping_mul(0x50).wrapping_add(0xf0);
            let (kind, rev, action) = if found & 4 != 0 {
                (found, reversals, 0x40)
            } else {
                (last_found, last_reversals, 0x80)
            };
            let mut event = if kind & 2 != 0 { 0x2200 } else { 0x2000 };
            if rev & 1 != 0 {
                event += 0x100;
            }
            if rev != last_reversals {
                duration = 0xa0;
            }
            let level = *at::<u16>((*atd).state).add(0xf) as i16 as i32;
            let word = level_volume(level, 8) | event | action;
            event_send(hook, task, word, 4, duration, step);
        }
        (*inst).report.atd = [found, reversals];

        let tone = &raw const (*inst).tone;
        let single = (*tone).single_hits[0];
        let [cng, cng_before] = (*inst).report.cng;
        if cmd & ETC != 0 && cng != cng_before {
            let count = (*tone).word9 >> 8;
            let both = single & (*tone).single_hits[1] & 0x10 != 0;
            if !both || count > (*tone).word9 & 0xff {
                let word = count | if cng != 0 { 0x2440 } else { 0x2480 };
                let times = *(*tone).single_word.get().add(4);
                let duration = (times >> 8) * 0x50 + 0x78;
                let step = (times & 0xff) * 0x50 + 0x78;
                event_send(hook, task, word, 5, duration, step);
            }
        }
        (*inst).report.cng = [single & 0x10, cng];
    }
}

/// `exp` of a 32-bit value: the left shifts that make bit 30 differ from
/// the sign, and 0 for 0.
fn exponent(x: i32) -> u32 {
    if x == 0 {
        0
    } else {
        (x ^ (x >> 31)).leading_zeros() - 1
    }
}

/// The RFC 2833 volume of a level, 6 per halving below full
/// scale, less `offset`, and limited to 0 to 63.  Exponents of 16 and more
/// count modulo 16.
#[inline(never)]
fn level_volume(level: i32, offset: u16) -> u16 {
    let e = exponent(level);
    let top = ((level << e) >> 16) as u16;
    let mantissa = (0x7fff_u16.wrapping_sub(top) as i16 >> 3) as u16 & 0x7ff;
    let m = mantissa | (e as u16 & 0xf) << 11;
    let volume = ((m as i32 * 0xc0) >> 16) as u16;
    (volume.wrapping_sub(offset) as i16).clamp(0, 0x3f) as u16
}

/// The histogram bin of an energy, 3 per halving below
/// 2^30, and limited to 0 to 63.
#[inline(never)]
fn energy_bin(energy: i32) -> u16 {
    let v = energy.max(1);
    let e = exponent(v);
    let top = ((v << e) >> 16) as u16;
    let fraction = (((0x7fff - top) as i32 * 12) >> 16) as u16;
    let bin = (e as u16 * 3).wrapping_add(fraction).wrapping_sub(0x12);
    (bin as i16).clamp(0, 0x3f) as u16
}

/// The sum of the `count` largest bins, each of which
/// becomes 0; of equal bins, the first.
#[inline(never)]
unsafe fn hist_peaks(hist: *mut u16, count: u16) -> u16 {
    unsafe {
        let mut sum = 0u16;
        for _ in 0..count {
            let mut peak = hist;
            for i in 1..HIST_BINS {
                if *hist.add(i) > *peak {
                    peak = hist.add(i);
                }
            }
            sum = sum.wrapping_add(*peak);
            *peak = 0;
        }
        sum
    }
}

/// A second-order section over a block in place.  `x` holds
/// the last two inputs, `y` the last two outputs in 32 bits, and `c` the
/// factors of the input, the two inputs before, and the two outputs
/// before.  40-bit sums would reach the output through bits
/// 31..0 only, so 32-bit sums give them, apart from the first.
#[inline(never)]
unsafe fn filter8(x: *mut u16, c: *const u16, y: *mut U32, samples: *mut u16) {
    unsafe {
        let factor = |i| *c.add(i) as i16 as i32;
        let word = |p: *const u16| *p as i16 as i32;
        // A 32-bit output times a factor, shifted right by 16.
        let feedback = |out: *const U32, i| {
            let out = (*out).0 as i32;
            ((factor(i) * (out as u16 as i32)) >> 16) + (out >> 16) * factor(i)
        };
        for i in 0..BLOCK {
            let s = samples.add(i);
            let p0 = word(x) * factor(1);
            let p1 = word(x.add(1)) * factor(2);
            let p2 = word(s) * factor(0);
            // Half the sum of three products, which can pass 32 bits.
            let half = (p0 >> 1) + (p1 >> 1) + (p2 >> 1) + (((p0 & 1) + (p1 & 1) + (p2 & 1)) >> 1);
            let fb = feedback(y, 3).wrapping_add(feedback(y.add(1), 4));
            let out = half.wrapping_sub(fb) << 2;
            *x.add(1) = *x;
            *x = *s;
            *s = (out.wrapping_add(0x8000) >> 16) as u16;
            *y.add(1) = *y;
            *y = U32(out as u32);
        }
    }
}

/// Hook 0x1F2, after each block with VAD set: filters the
/// sum of both directions, each divided by 4, and adds the block's energy
/// to the period's.  At the end of a 10 ms period with an energy above
/// coefficient 0 squared and divided by 16, the period counts in the
/// histogram bin of its energy; every coefficient 1 such periods, the
/// coefficient 2 largest bins are summed, and more than coefficient 4
/// evaluations in a row with 100 times the sum below coefficient 1 times coefficient
/// 3, each product in 16 bits, set the decision.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mftd_vad_process(vad: *mut Vad, up: *const u16, down: *const u16) {
    unsafe {
        let st = at::<VadState>((*vad).state);
        let work = at::<u16>((*vad).work);
        for i in 0..BLOCK {
            *work.add(i) = ((*up.add(i) as i16 >> 2) + (*down.add(i) as i16 >> 2)) as u16;
        }
        filter8(
            (&raw mut (*st).x).cast(),
            at((*vad).filter),
            (&raw mut (*st).y).cast(),
            work,
        );
        // The sum of the squares, up to 2^33, shifted right by 10.
        let (mut low, mut high) = (0u32, 0u32);
        for i in 0..BLOCK {
            let s = *work.add(i) as i16 as i32;
            let (sum, carry) = low.overflowing_add((s * s) as u32);
            low = sum;
            high += carry as u32;
        }
        let energy = high << 22 | low >> 10;
        // Below 2^23 times 410 / 4, so the product fits 32 bits; the
        // period's sum stops at 2^31 - 1.
        let scaled = ((energy * 0x19a) >> 2) as i32;
        let total = ((*st).energy.0 as i32).saturating_add(scaled);
        (*st).blocks = (*st).blocks.wrapping_add(1);
        if (*st).blocks != REPORT_BLOCKS {
            (*st).energy = U32(total as u32);
            return;
        }
        let c = (*vad).coefs.get();
        let threshold = ((*c as i16 as i32) * (*c as i16 as i32)) >> 4;
        if total > threshold {
            let periods = (*st).periods;
            (*st).periods = periods.wrapping_add(1);
            if periods == 0 {
                core::ptr::write_bytes((&raw mut (*st).hist).cast::<u16>(), 0, HIST_BINS);
            }
            let bin = energy_bin(total) as usize;
            if bin < HIST_BINS {
                (*st).hist[bin] = (*st).hist[bin].wrapping_add(1);
            }
            if (*st).periods == *c.add(1) {
                (*st).periods = 0;
                let sum = hist_peaks((&raw mut (*st).hist).cast(), *c.add(2));
                let below = if sum.wrapping_mul(100) >= (*c.add(1)).wrapping_mul(*c.add(3)) {
                    0
                } else {
                    (*st).below.wrapping_add(1)
                };
                (*st).below = below;
                (*vad).flag = (below > *c.add(4)) as u16;
            }
        }
        (*st).energy = U32(0);
        (*st).blocks = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::*;
    use crate::mem::host;

    const INST: u16 = 0x9e9;
    const SELECT: u16 = INST + 5;
    const SINGLE: u16 = 0x2d4;
    const SINGLE_WORD: u16 = 0x2f4;
    const DUAL: u16 = 0x2fc;
    const DUAL_WORD: u16 = 0x311;
    const VAD: u16 = 0x314;

    #[test]
    fn vad_init_and_reset() {
        let _mem = host::fresh();
        const BLOCK: u16 = INST + 0x4f;
        const STATE: u16 = 0x1799;
        host::poke(BLOCK, &[STATE, 0, 0, 0xffff, VAD]);
        host::poke(VAD - 1, &[0x1111; 7]);
        unsafe { mftd_vad_init(crate::mem::at(BLOCK)) };
        assert_eq!(
            host::peeks(VAD - 1, 7),
            [0x1111, 0xe8, 0xc8, 4, 0x3c, 3, 0x1111]
        );

        host::poke(STATE - 1, &[0x2222; 0x3f]);
        unsafe { mftd_vad_reset(crate::mem::at(BLOCK)) };
        assert_eq!(host::peeks(VAD, 5), [0xe8, 0xc8, 4, 0x3c, 3]);
        assert_eq!(host::peek(BLOCK + 3), 0);
        let mut state = vec![0; 0x3f];
        (state[0], state[0x3e]) = (0x2222, 0x2222);
        assert_eq!(host::peeks(STATE - 1, 0x3f), state);

        // The limits, low and high.
        host::poke(VAD, &[0xffff, 0x31, 0x20, 0x65, 0x100]);
        unsafe { mftd_vad_reset(crate::mem::at(BLOCK)) };
        assert_eq!(host::peeks(VAD, 5), [0xffff, 0x32, 0x1f, 0x64, 0xff]);
        host::poke(VAD + 1, &[0x8000]);
        unsafe { mftd_vad_reset(crate::mem::at(BLOCK)) };
        assert_eq!(host::peek(VAD + 1), 0xff);
    }
    use crate::rom::host::{Call, take};

    /// Signaling channel 2 with resource 1.
    const CH: u16 = 2;
    const STORE: u16 = 0x1c + 3 * CH;
    const RES1: u16 = INST + 0x67;
    const TASK: u16 = 0xa06f + 0x30 * CH;
    const STATUS: u16 = 0x6a7 + CH;
    const WORDS: [u16; 3] = [0xf181, 0x5a34, 0x2678];

    /// An enabled signaling channel, the tables of resource 1, and ones
    /// in the instance.
    fn cmd_setup() -> std::sync::MutexGuard<'static, ()> {
        let mem = host::fresh();
        take();
        host::poke(0x18 + CH, &[0x8000]);
        host::poke(0x1de, &[0x3b74, 0]);
        host::poke(0x254 + 1, &[0x1598]);
        host::poke(0x258 + 1, &[0x17d6]);
        host::poke(0x278 + 2, &[0xa98e, 0xa9ac]);
        host::poke(0x2b0 + 2, &[0xb820, 0xb841]);
        host::poke(0x2b8 + 2, &[0x1493, 0x14a2]);
        host::poke(RES1, &[0xffff; 0x67]);
        host::poke(RES1, &[0, 0, 0]);
        host::poke(STATUS, &[0xffff]);
        mem
    }

    /// The words of the instance that the start and the command set.
    fn started() {
        assert_eq!(
            host::peeks(RES1, 0x10),
            [
                WORDS[0], WORDS[1], WORDS[2], STATUS, CH, 0xffff, 0, 0xfffe, 0, 0, 0, 0, 0, 0, 0,
                0xffff
            ]
        );
        // The answering tone detectors, with ATD in the low bits.
        assert_eq!(host::peeks(RES1 + 0x1f, 2), [0xa98e, 0x8000]);
        assert_eq!(host::peeks(RES1 + 0x30, 2), [0xa9ac, 0x8000]);
        assert_eq!(
            (host::peek(RES1 + 0x26), host::peek(RES1 + 0x37)),
            (0xfffe, 0xfffd)
        );
        assert_eq!(host::peeks(RES1 + 0x41, 3), [0xb820, 0x83ac, 0x1493]);
        assert_eq!(host::peeks(RES1 + 0x48, 3), [0xb841, 0x83ac, 0x14a2]);
        assert_eq!(
            host::peeks(RES1 + 0x4f, 4),
            [0x17d6, 0x1899, 0xffff, 0xffff]
        );
        assert_eq!(host::peeks(RES1 + 0x54, 2), [0x1598, 0x188d]);
        // SINGLE, DUAL, and MH.
        assert_eq!(host::peeks(RES1 + 0x5e, 5), [0x34, 0x78, 5, 2, 1]);
    }

    #[test]
    fn cmd_read_returns_three_words() {
        let _mem = cmd_setup();
        host::poke(STORE, &[1, 2, 3]);
        run(sig_cmd_mftd, READ | CH, 1, &[0; 4]);
        assert_eq!((data(4), failed()), (vec![1, 2, 3, 0], false));
    }

    #[test]
    fn cmd_write_needs_three_words() {
        let _mem = cmd_setup();
        run(sig_cmd_mftd, WRITE | CH, 2, &WORDS);
        assert_eq!(
            (host::peek(STORE), host::peek(RES1), failed()),
            (0, 0, true)
        );
    }

    #[test]
    fn cmd_enable_starts_the_instance() {
        let _mem = cmd_setup();
        run(sig_cmd_mftd, WRITE | CH, 3, &WORDS);
        started();
        assert_eq!(
            host::peeks(TASK + 0xb, 2),
            [crate::rom::code_ptr!(mftd_task_start) as u16, 0]
        );
        assert_eq!(host::peek(TASK + 0x20), RES1);
        assert_eq!(host::peek(STATUS), 0xf3);
        assert_eq!(host::peeks(STORE, 3), WORDS);
        assert_eq!((take(), failed()), (vec![], false));
    }

    #[test]
    fn cmd_enable_needs_the_signaling_channel() {
        let _mem = cmd_setup();
        host::poke(0x18 + CH, &[0x7fff]);
        run(sig_cmd_mftd, WRITE | CH, 3, &WORDS);
        assert_eq!(
            (host::peek(STORE), host::peek(RES1), failed()),
            (0, 0, true)
        );
    }

    #[test]
    fn cmd_write_to_a_running_instance() {
        let _mem = cmd_setup();
        run(sig_cmd_mftd, WRITE | CH, 3, &WORDS);
        host::poke(RES1 + 5, &[0x0260]);
        host::poke(STATUS, &[0xffff]);
        // The same MH and VAD; ETA and ETC end.
        run(sig_cmd_mftd, WRITE | CH, 3, &[0xa181, 0x1234, 0x5678]);
        assert_eq!(
            take(),
            [
                Call::EventCancel(TASK, 4u16.wrapping_neg()),
                Call::EventCancel(TASK, 5u16.wrapping_neg()),
            ]
        );
        assert_eq!(host::peeks(RES1, 3), [0xa181, 0x1234, 0x5678]);
        assert_eq!(host::peeks(RES1 + 0x5e, 5), [0x34, 0x78, 1, 5, 1]);
        // The detector was not started again.
        assert_eq!((host::peek(RES1 + 5), host::peek(STATUS)), (0x0260, 0xffff));
        assert_eq!(
            (host::peek(RES1 + 0x52), host::peek(RES1 + 0x58)),
            (0xffff, 0xffff)
        );
        // MH and VAD change.
        run(sig_cmd_mftd, WRITE | CH, 3, &[0xa001, 0x1234, 0x5678]);
        assert_eq!((host::peek(RES1 + 0x52), host::peek(RES1 + 0x58)), (0, 0));
        assert_eq!(host::peeks(STORE, 3), [0xa001, 0x1234, 0x5678]);
        assert!(take().is_empty() && !failed());
    }

    #[test]
    fn cmd_coin_takes_the_vad_state() {
        let _mem = cmd_setup();
        // RES1's VAD state, from cmd_setup.
        const STATE: u16 = 0x17d6;
        run(sig_cmd_mftd, WRITE | CH, 3, &[EN | COIN | VAD | 1, 0, 0]);
        assert!(failed());
        host::poke(0x6af, &[0]);
        run(sig_cmd_mftd, WRITE | CH, 3, &[EN | 1, 0, 0]);
        host::poke(STATE, &[0x1234; VAD_STATE_WORDS + 1]);
        run(sig_cmd_mftd, WRITE | CH, 3, &[EN | COIN | 1, 0, 0]);
        let mut state = vec![0; VAD_STATE_WORDS];
        state.push(0x1234);
        assert_eq!(host::peeks(STATE, VAD_STATE_WORDS as u16 + 1), state);
        assert!(!failed());
    }

    #[test]
    fn cmd_running_instance_keeps_its_resource() {
        let _mem = cmd_setup();
        run(sig_cmd_mftd, WRITE | CH, 3, &WORDS);
        run(sig_cmd_mftd, WRITE | CH, 3, &[0xf182, 0, 0]);
        assert_eq!((host::peeks(STORE, 3), failed()), (WORDS.to_vec(), true));
    }

    #[test]
    fn cmd_disable_bypasses_the_detector() {
        let _mem = cmd_setup();
        run(sig_cmd_mftd, WRITE | CH, 3, &WORDS);
        host::poke(STATUS, &[0xffff]);
        run(sig_cmd_mftd, WRITE | CH, 3, &[0x7181, 9, 9]);
        // The three events end, and the command loses their bits.
        assert_eq!(
            take(),
            [4u16, 3, 5].map(|id| Call::EventCancel(TASK, id.wrapping_neg()))
        );
        assert_eq!(host::peeks(TASK + 0xb, 2), [0xb51c, 0]);
        assert_eq!((host::peek(TASK + 0x20), host::peek(STATUS)), (0, 0xf3));
        assert_eq!(
            (host::peeks(STORE, 3), data(1)),
            (vec![0x0181, 9, 9], vec![0x0181])
        );
        // The instance keeps the words of the enable.
        assert_eq!(host::peeks(RES1, 3), WORDS);
        assert!(!failed());
    }

    #[test]
    fn cmd_disable_with_another_resource() {
        let _mem = cmd_setup();
        run(sig_cmd_mftd, WRITE | CH, 3, &WORDS);
        // Resource 3 was never started: its status pointer is 0.
        host::poke(0, &[0xffff]);
        run(sig_cmd_mftd, WRITE | CH, 3, &[0x0003, 0, 0]);
        assert_eq!(
            (host::peek(0), host::peek(STORE), failed()),
            (0xffff, WORDS[0], true)
        );
    }

    #[test]
    fn cmd_write_while_disabled_stores_the_words() {
        let _mem = cmd_setup();
        run(sig_cmd_mftd, WRITE | CH, 3, &[0x7001, 5, 6]);
        assert_eq!(host::peeks(STORE, 3), [1, 5, 6]);
        assert_eq!((host::peek(RES1), host::peek(STATUS)), (0, 0xffff));
        assert!(take().is_empty() && !failed());
    }

    #[test]
    fn cmd_write_after_the_disable_ends_no_event() {
        let _mem = cmd_setup();
        run(sig_cmd_mftd, WRITE | CH, 3, &WORDS);
        run(sig_cmd_mftd, WRITE | CH, 3, &[0x0181, 0, 0]);
        assert_eq!(take().len(), 3);
        // The instance keeps ETA, ETD, and ETC of the enable.
        run(sig_cmd_mftd, WRITE | CH, 3, &[0x0181, 0, 0]);
        assert!(take().is_empty() && !failed());
    }

    #[test]
    fn cmd_enable_with_the_resource_of_another_channel() {
        let _mem = cmd_setup();
        host::poke(0x1c, &[0x8001]);
        run(sig_cmd_mftd, WRITE | CH, 3, &WORDS);
        assert_eq!(
            (host::peek(STORE), host::peek(RES1), failed()),
            (0, 0, true)
        );
    }

    /// The pointers that the instance init sets.
    fn init() {
        for i in 0..4 {
            let inst = INST + 0x67 * i;
            host::poke(inst + 0x53, &[VAD]);
            host::poke(inst + 0x57, &[0x2d2]);
            host::poke(inst + 0x63, &[SINGLE, SINGLE_WORD, DUAL, DUAL_WORD]);
        }
    }

    #[test]
    fn atd_write_reaches_both_detectors_of_all_instances() {
        let _mem = host::fresh();
        init();
        let words = [0x0123, 0xa56a, 0x287a, 0x0a15, 0x810c, 0x0246, 0x000c];
        run(res_cmd_mftd_atd_coef, WRITE, 7, &words);
        let coef = [0x0123, 0x287a, 0x5280, 0x6a00, 0x0a, 0x15, 0x81, 0x0c];
        for i in 0..4 {
            let inst = INST + 0x67 * i;
            assert_eq!(host::peeks(inst + 0x1f + 9, 8), coef);
            assert_eq!(host::peeks(inst + 0x30 + 9, 8), coef);
        }
        assert_eq!(host::peeks(0x2d2, 2), [0x0246, 0x000c]);
        run(res_cmd_mftd_atd_coef, READ, 7, &[0; 7]);
        assert_eq!(data(8), [words.as_slice(), &[0]].concat());
    }

    #[test]
    fn atd_read_takes_the_low_bytes_of_the_coefficients() {
        let _mem = host::fresh();
        init();
        host::poke(
            INST + 0x1f + 9,
            &[1, 2, 0xffff, 0x12ff, 0x1234, 0x5678, 0x9abc, 0xdef0],
        );
        host::poke(0x2d2, &[0x1111, 0x2222]);
        run(res_cmd_mftd_atd_coef, READ, 7, &[0; 7]);
        assert_eq!(data(7), [1, 0xff12, 2, 0x3478, 0xbcf0, 0x1111, 0x2222]);
    }

    #[test]
    fn dis_write_keeps_the_low_byte_of_the_second_word() {
        let _mem = host::fresh();
        init();
        run(res_cmd_mftd_dis_coef, WRITE, 2, &[0x8123, 0x1206]);
        for i in 0..4 {
            let inst = INST + 0x67 * i;
            assert_eq!(host::peeks(inst + 0x41 + 5, 2), [0x8123, 0x0600]);
            assert_eq!(host::peeks(inst + 0x48 + 5, 2), [0x8123, 0x0600]);
        }
        run(res_cmd_mftd_dis_coef, READ, 2, &[0; 2]);
        assert_eq!(data(3), [0x8123, 6, 0]);
    }

    #[test]
    fn single_write_by_length() {
        let _mem = host::fresh();
        init();
        host::poke(SELECT, &[0x0102]);
        run(res_cmd_mftd_udg_single_coef, WRITE, 1, &[0x37]);
        assert_eq!(host::peek(SELECT), 0x0702);
        run(
            res_cmd_mftd_udg_single_coef,
            WRITE,
            3,
            &[0x13, 0xaaaa, 0xbbbb],
        );
        assert_eq!(host::peek(SELECT), 0x0302);
        assert_eq!(host::peeks(SINGLE + 12, 4), [0, 0, 0, 0xaaaa]);
        assert_eq!(host::peek(SINGLE_WORD + 3), 0xbbbb);
        run(
            res_cmd_mftd_udg_single_coef,
            WRITE,
            6,
            &[7, 1, 2, 3, 4, 0x1234],
        );
        assert_eq!(host::peeks(SINGLE + 28, 4), [3, 4, 0x34, 1]);
        assert_eq!(host::peek(SINGLE_WORD + 7), 2);
        assert!(!failed());
        run(res_cmd_mftd_udg_single_coef, READ, 6, &[0; 6]);
        assert_eq!(data(7), [7, 1, 2, 3, 4, 0x34, 0]);
    }

    #[test]
    fn single_write_rejects_an_index_and_no_data() {
        for (len, index) in [(6, 8), (0, 0)] {
            let _mem = host::fresh();
            init();
            host::poke(SELECT, &[0x0102]);
            run(res_cmd_mftd_udg_single_coef, WRITE, len, &[index, 1, 2]);
            assert!(failed());
            assert_eq!(host::peek(SELECT), 0x0102);
            assert_eq!(host::peeks(SINGLE, 0x28), [0; 0x28]);
        }
    }

    #[test]
    fn single_write_of_another_length() {
        let _mem = host::fresh();
        init();
        run(res_cmd_mftd_udg_single_coef, WRITE, 4, &[5, 1, 2, 3]);
        assert!(failed());
        assert_eq!(host::peek(SELECT), 0);
        assert_eq!(host::peeks(SINGLE, 0x28), [0; 0x28]);
    }

    #[test]
    fn single_read_refuses_a_selection_out_of_range() {
        let _mem = host::fresh();
        init();
        host::poke(SELECT, &[0x0801]);
        run(res_cmd_mftd_udg_single_coef, READ, 6, &[9; 6]);
        assert_eq!((data(6), failed()), (vec![9; 6], true));
    }

    #[test]
    fn dual_write_by_length() {
        let _mem = host::fresh();
        init();
        host::poke(SELECT, &[0x0500]);
        run(res_cmd_mftd_udg_dual_coef, WRITE, 1, &[0x32]);
        assert_eq!(host::peek(SELECT), 0x0502);
        run(
            res_cmd_mftd_udg_dual_coef,
            WRITE,
            4,
            &[1, 0xaaaa, 0xbbbb, 0xcc17],
        );
        assert_eq!(host::peek(SELECT), 0x0501);
        assert_eq!(host::peeks(DUAL + 7, 7), [0, 0, 0, 0, 0, 0x17, 0xaaaa]);
        assert_eq!(host::peek(DUAL_WORD + 1), 0xbbbb);
        let words = [2, 1, 2, 3, 4, 5, 6, 7, 8];
        run(res_cmd_mftd_udg_dual_coef, WRITE, 9, &words);
        assert_eq!(host::peeks(DUAL + 14, 7), [4, 5, 6, 7, 8, 3, 1]);
        assert_eq!(host::peek(DUAL_WORD + 2), 2);
        assert!(!failed());
        run(res_cmd_mftd_udg_dual_coef, READ, 9, &[0; 9]);
        assert_eq!(data(10), [words.as_slice(), &[0]].concat());
    }

    #[test]
    fn dual_write_rejects_an_index_and_no_data() {
        for (len, index) in [(9, 3), (0, 0)] {
            let _mem = host::fresh();
            init();
            host::poke(SELECT, &[0x0102]);
            run(res_cmd_mftd_udg_dual_coef, WRITE, len, &[index, 1, 2, 3]);
            assert!(failed());
            assert_eq!(host::peek(SELECT), 0x0102);
            assert_eq!(host::peeks(DUAL, 0x18), [0; 0x18]);
        }
    }

    #[test]
    fn dual_write_of_another_length() {
        let _mem = host::fresh();
        init();
        host::poke(SELECT, &[0x0700]);
        run(res_cmd_mftd_udg_dual_coef, WRITE, 3, &[2, 1, 2]);
        assert!(failed());
        assert_eq!(host::peek(SELECT), 0x0700);
        assert_eq!(host::peeks(DUAL, 0x18), [0; 0x18]);
    }

    #[test]
    fn vad_round_trip() {
        let _mem = host::fresh();
        init();
        run(res_cmd_mftd_vad_coef, WRITE, 3, &[0x00e8, 0xc803, 0x0784]);
        assert_eq!(host::peeks(VAD, 6), [0xe8, 0xc8, 4, 0x3c, 3, 0]);
        run(res_cmd_mftd_vad_coef, READ, 3, &[0; 3]);
        assert_eq!(data(4), [0x00e8, 0xc803, 0x0784, 0]);
    }

    #[test]
    fn vad_write_limits_the_third_word() {
        let _mem = host::fresh();
        init();
        run(res_cmd_mftd_vad_coef, WRITE, 3, &[0, 0, 0x7fff]);
        assert_eq!(host::peeks(VAD + 2, 2), [0x1f, 0x64]);
        run(res_cmd_mftd_vad_coef, WRITE, 3, &[0, 0, 0x8765]);
        assert_eq!(host::peeks(VAD + 2, 2), [0x1f, 0x64]);
    }

    #[test]
    fn write_of_another_length_is_refused() {
        for (handler, len) in [
            (res_cmd_mftd_atd_coef as unsafe extern "C" fn(*mut u16), 6),
            (res_cmd_mftd_atd_coef, 8),
            (res_cmd_mftd_dis_coef, 1),
            (res_cmd_mftd_dis_coef, 3),
            (res_cmd_mftd_vad_coef, 2),
            (res_cmd_mftd_vad_coef, 4),
        ] {
            let _mem = host::fresh();
            run(handler, WRITE | 1, len, &[0x8001; 8]);
            assert!(failed());
        }
    }

    #[test]
    fn task_start_waits_for_the_channel_phase() {
        let _mem = host::fresh();
        let inst = unsafe { MFTD_INST.cast::<Inst>().add(2) };
        let base = addr(inst);
        host::poke(base + 4, &[2]);
        host::poke(0x1f4, &[0x530c, 0]);
        let start = |flags: u16, ticks: u16| {
            host::poke(0x6a, &[flags]);
            host::poke(0x690, &[ticks]);
            host_detectors::take();
            let next = unsafe { mftd_task_start(inst) };
            (next, host_detectors::take())
        };
        assert_eq!(
            start(0, 3),
            (crate::rom::code_ptr!(mftd_task_start), vec![])
        );
        assert_eq!(start(0, 5).0, crate::rom::code_ptr!(mftd_task_run));
        let (next, calls) = start(START_NOW, 0);
        assert_eq!(next, crate::rom::code_ptr!(mftd_task_run));
        assert_eq!(
            calls,
            [
                ("atd_reset", vec![base + 0x1f]),
                ("dis_det_reset", vec![base + 0x41]),
                ("atd_reset", vec![base + 0x30]),
                ("dis_det_reset", vec![base + 0x48]),
                ("vad_hook", vec![0x530c, base + 0x4f]),
                ("tone_reset", vec![base + 0x54]),
            ]
        );
    }

    const UP: u16 = 0x4500;
    const DOWN: u16 = 0x4501;
    const RECORD: u16 = 0x700;

    /// Instance 1 with `cmd`, at sample `sample` of block `blocks`.
    fn running(cmd: [u16; 3], sample: u16, blocks: u16) -> *mut Inst {
        let inst = unsafe { MFTD_INST.cast::<Inst>().add(1) };
        unsafe {
            (*inst).cmd = cmd;
            (*inst).sample = sample;
            (*inst).blocks = blocks;
        }
        host::poke(UP, &[0x1111, 0x2222]);
        host::poke(0x1f2, &[0x5328, 0]);
        host::poke(0x1e0, &[0x4f84, 0, 0x51ea, 0]);
        inst
    }

    fn run_task(inst: *mut Inst) -> Vec<(&'static str, Vec<u16>)> {
        host_detectors::take();
        let next = unsafe { mftd_task_run(inst, at(UP), at(DOWN), at(RECORD)) };
        assert_eq!(next, crate::rom::code_ptr!(mftd_task_run));
        host_detectors::take()
    }

    #[test]
    fn task_run_takes_a_sample() {
        let _mem = host::fresh();
        let inst = running([0, ATD & 0x400, DIS], 3, 0);
        let base = addr(inst);
        let calls = run_task(inst);
        assert_eq!(
            calls,
            [("atd", vec![base + 0x1f]), ("dis", vec![base + 0x48])]
        );
        assert_eq!(host::peek(base + 0xf + 3), 0x1111);
        assert_eq!(host::peek(base + 0x17 + 3), 0x2222);
        assert_eq!(host::peeks(base + 0x1f + 3, 1), [0x1111]);
        assert_eq!(host::peeks(base + 0x30 + 3, 1), [0x2222]);
        assert_eq!(host::peeks(base + 0x41 + 3, 1), [0x1111]);
        assert_eq!(host::peeks(base + 0x48 + 3, 1), [0x2222]);
        assert_eq!(host::peeks(base + 6, 2), [4, 0]);
    }

    #[test]
    fn task_run_ends_a_block_and_reports() {
        let _mem = host::fresh();
        let inst = running([super::VAD | MH, 0, 0x1001], 7, 9);
        let base = addr(inst);
        let (up, down) = (base + 0xf, base + 0x17);
        assert_eq!(
            run_task(inst),
            [
                ("vad_block", vec![0x5328, base + 0x4f, up, down]),
                ("tone", vec![base + 0x54, up, down, 0x1081]),
                ("status", vec![0x4f84, base]),
                ("events", vec![0x51ea, base, RECORD]),
            ]
        );
        assert_eq!(host::peeks(base + 6, 2), [0, 0]);
        // The first report after a start comes after 12 blocks.
        let inst = running([0, 0, 0], 7, 0xfffe);
        assert_eq!(run_task(inst), []);
        assert_eq!(host::peeks(base + 6, 2), [0, 0xffff]);
    }

    /// Instance 0 with its status word at `STATUS0`.
    const STATUS0: u16 = 0x6a7;

    fn status_of(set: impl FnOnce(*mut Inst)) -> (u16, [u16; 2]) {
        let inst = MFTD_INST.cast::<Inst>();
        unsafe {
            (*inst).status.set(at(STATUS0));
            set(inst);
            mftd_update_status(inst);
            (host::peek(STATUS0), (*inst).report.codes)
        }
    }

    #[test]
    fn status_takes_the_last_detector_of_the_list() {
        let _mem = host::fresh();
        host::poke(STATUS0, &[0xffff]);
        assert_eq!(status_of(|_| ()), (0x00f3, [0, 0]));
        assert_eq!(status_of(|i| unsafe { (*i).tone.word4 = 1 }).1, [1, 1]);
        assert_eq!(status_of(|i| unsafe { (*i).vad.flag = 1 }).1, [3, 3]);
        let (status, codes) = status_of(|i| unsafe {
            (*i).tone.single_hits = [0x24, 0x60];
            (*i).tone.dual_hits = [6, 0];
            (*i).atd[1].result = 6;
            (*i).atd[1].reversals = 5;
        });
        assert_eq!(codes, [0x19, 0xb]);
        assert_eq!(status, 0x59ff);
        let (status, codes) = status_of(|i| unsafe {
            (*i).tone.dual_hits = [0, 0];
            (*i).atd[1].result = 0;
            (*i).dis[0].result = 1;
        });
        assert_eq!(codes, [2, 0x15]);
        assert_eq!(status, 0xa2f7);
        // A coin wins upstream.
        let (status, codes) = status_of(|i| unsafe {
            (*i).cmd[0] = COIN;
            (*i).vad.state = 0x4700;
            host::poke(0x4700 + coin::WORDS as u16 - 1, &[coin::DIME << 8 | 1]);
        });
        assert_eq!(codes, [coin::DIME, 0x15]);
        assert_eq!(status, 0xbcf7);
    }

    /// Instance 0 with the event words `cmd`, the downstream detectors
    /// quiet, and the levels at fixed places.
    fn events(cmd: u16, set: impl FnOnce(*mut Inst)) -> Vec<(&'static str, Vec<u16>)> {
        let inst = MFTD_INST.cast::<Inst>();
        host::poke(0x1dc, &[0x3b1c, 0]);
        unsafe {
            (*inst).cmd[0] = cmd;
            (*inst).dis[0].state2 = 0x4600;
            (*inst).atd[0].state = 0x4610;
            (*inst).tone.single_word.set(at(0x4620));
            set(inst);
            host_detectors::take();
            mftd_send_events(inst, at(RECORD));
        }
        host_detectors::take()
    }

    fn event(word: u16, id: u16, duration: u16, step: u16) -> Vec<(&'static str, Vec<u16>)> {
        vec![("event", vec![0x3b1c, RECORD, word, id, duration, step])]
    }

    #[test]
    fn disconnect_tone_events() {
        let _mem = host::fresh();
        host::poke(0x4608, &[0, 0x1000]);
        let start = |i: *mut Inst| unsafe {
            (*i).dis[0].result = 1;
            (*i).dis[0].coef[1] = 0x500;
        };
        assert_eq!(events(ETD, start), event(0x364a, 3, 0x554, 0xca));
        assert_eq!(events(ETD, |_| ()), []);
        let report = MFTD_INST.cast::<Inst>();
        assert_eq!(unsafe { (*report).report.dis }, 1);
        assert_eq!(
            events(ETD, |i| unsafe { (*i).dis[0].result = 0 }),
            event(0x368a, 3, 0x554, 0xca)
        );
        let both = |i: *mut Inst| unsafe {
            (*i).dis[0].result = 1;
            (*i).dis[1].result = 1;
        };
        assert_eq!(events(ETD, both), []);
        assert_eq!(unsafe { (*report).report.dis }, 1);
        assert_eq!(events(0, |i| unsafe { (*i).dis[0].result = 0 }), []);
    }

    #[test]
    fn answering_tone_events() {
        let _mem = host::fresh();
        host::poke(0x4610 + 0xf, &[0x1000]);
        let start = |i: *mut Inst| unsafe {
            (*i).atd[0].result = 4;
            (*i).atd[0].reversals = 1;
            (*i).atd[0].coef[5] = 2;
            (*i).atd[0].coef[7] = 3;
        };
        assert_eq!(events(ETA, start), event(0x2149, 4, 0xa0, 0x1e0));
        assert_eq!(events(ETA, |_| ()), []);
        let am = |i: *mut Inst| unsafe {
            (*i).atd[0].result = 6;
            (*i).atd[0].reversals = 0;
        };
        assert_eq!(events(ETA, am), event(0x2249, 4, 0xa0, 0x1e0));
        assert_eq!(
            events(ETA, |i| unsafe { (*i).atd[0].result = 0 }),
            event(0x2289, 4, 0x140, 0x1e0)
        );
        // The modulation alone, and a tone in both directions.
        assert_eq!(events(ETA, |i| unsafe { (*i).atd[0].result = 2 }), []);
        let both = |i: *mut Inst| unsafe {
            (*i).atd[0].result = 4;
            (*i).atd[1].result = 4;
        };
        assert_eq!(events(ETA, both), []);
        let report = MFTD_INST.cast::<Inst>();
        assert_eq!(unsafe { (*report).report.atd }, [4, 0]);
    }

    #[test]
    fn calling_tone_events() {
        let _mem = host::fresh();
        host::poke(0x4620 + 4, &[0x0203]);
        let found = |i: *mut Inst| unsafe {
            (*i).tone.single_hits = [0x10, 0];
            (*i).tone.word9 = 0x0305;
        };
        assert_eq!(events(ETC, found), []);
        assert_eq!(events(ETC, |_| ()), event(0x2443, 5, 0x118, 0x168));
        let report = MFTD_INST.cast::<Inst>();
        assert_eq!(unsafe { (*report).report.cng }, [0x10, 0x10]);
        let gone = |i: *mut Inst| unsafe { (*i).tone.single_hits = [0, 0] };
        assert_eq!(events(ETC, gone), []);
        assert_eq!(events(ETC, |_| ()), event(0x2483, 5, 0x118, 0x168));
        // Both directions, with the high byte at most the low byte.
        let both = |i: *mut Inst| unsafe { (*i).tone.single_hits = [0x10, 0x10] };
        assert_eq!(events(ETC, both), []);
        assert_eq!(events(ETC, |_| ()), []);
    }

    #[test]
    fn volumes_and_bins() {
        assert_eq!(level_volume(1 << 28, 7), 10);
        assert_eq!(level_volume(0x1000, 8), 9);
        assert_eq!(level_volume(i32::MAX, 7), 0);
        assert_eq!(level_volume(0, 7), 0);
        assert_eq!(level_volume(1, 8), 63);
        assert_eq!(level_volume(1 << 14, 8), 0);
        assert_eq!(energy_bin(1 << 30), 0);
        assert_eq!(energy_bin(1 << 24), 2);
        assert_eq!(energy_bin(1 << 20), 14);
        assert_eq!(energy_bin(0), 63);
        assert_eq!(energy_bin(-5), 63);
    }

    #[test]
    fn peaks_of_the_histogram() {
        let _mem = host::fresh();
        let hist = 0x4700;
        host::poke(hist, &[3, 9, 1, 9]);
        host::poke(hist + 49, &[0x8000]);
        assert_eq!(unsafe { hist_peaks(at(hist), 0) }, 0);
        assert_eq!(unsafe { hist_peaks(at(hist), 2) }, 0x8009);
        assert_eq!(host::peeks(hist, 4), [3, 0, 1, 9]);
        assert_eq!(host::peek(hist + 49), 0);
    }

    /// The filter with 40-bit accumulators.
    fn filter_model(x: &mut [u16; 2], c: [u16; 5], y: &mut [u32; 2], s: &mut [u16; 8]) {
        let w = |v: i64| v << 24 >> 24;
        let m = |a: u16, b: i64| a as i16 as i64 * b;
        let (mut a2, mut a1) = (y[0] as i32 as i64, y[1] as i32 as i64);
        for v in s.iter_mut() {
            let mut a4 = m(x[0], c[1] as i16 as i64);
            let mut a5 = m(x[1], c[2] as i16 as i64) + m(*v, c[0] as i16 as i64);
            a4 = w(a4 + a5);
            a5 = m(c[3], a2 & 0xffff);
            a5 = w((a5 >> 16) + m(c[3], (a2 >> 16) as i16 as i64));
            a4 >>= 1;
            let mut a3 = m(c[4], a1 & 0xffff);
            a3 = w((a3 >> 16) + m(c[4], (a1 >> 16) as i16 as i64));
            a3 = w(a3 + a5);
            x[1] = x[0];
            a4 = w(a4 - a3);
            x[0] = *v;
            a4 = w(a4 << 2);
            a1 = a2;
            a2 = a4;
            *v = ((a4 + 0x8000) >> 16) as u16;
        }
        *y = [a2 as u32, a1 as u32];
    }

    #[test]
    fn filter_gives_the_40_bit_result() {
        let _mem = host::fresh();
        let mut seed = 0x1234_5678u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            match seed >> 28 {
                0 => 0x8000,
                1 => 0x7fff,
                _ => (seed >> 8) as u16,
            }
        };
        for _ in 0..2000 {
            let mut x = [next(), next()];
            let c = [next(), next(), next(), next(), next()];
            let mut y = [
                (next() as u32) << 16 | next() as u32,
                (next() as u32) << 16 | next() as u32,
            ];
            let mut s = [0; 8].map(|_: u16| next());
            host::poke(0x4800, &x);
            host::poke(0x4802, &c);
            host::poke(
                0x4808,
                &[
                    y[0] as u16,
                    (y[0] >> 16) as u16,
                    y[1] as u16,
                    (y[1] >> 16) as u16,
                ],
            );
            host::poke(0x4810, &s);
            unsafe { filter8(at(0x4800), at(0x4802), at(0x4808), at(0x4810)) };
            filter_model(&mut x, c, &mut y, &mut s);
            assert_eq!(host::peeks(0x4810, 8), s);
            assert_eq!(host::peeks(0x4800, 2), x);
            let y_words = [
                y[0] as u16,
                (y[0] >> 16) as u16,
                y[1] as u16,
                (y[1] >> 16) as u16,
            ];
            assert_eq!(host::peeks(0x4808, 4), y_words);
        }
    }

    /// The VAD of instance 0 with its state at 0x4700, its work buffer at
    /// 0x4750, a filter that halves, and the coefficients `coefs`.
    fn vad(coefs: [u16; 5]) -> *mut Vad {
        let v = unsafe { &raw mut (*MFTD_INST.cast::<Inst>()).vad };
        unsafe {
            (*v).state = 0x4700;
            (*v).work = 0x4750;
            (*v).filter = 0x4770;
            (*v).coefs.set(at(0x4778));
        }
        host::poke(0x4770, &[0x4000, 0, 0, 0, 0]);
        host::poke(0x4778, &coefs);
        v
    }

    fn vad_block_of(v: *mut Vad, sample: u16) {
        host::poke(0x4790, &[sample; 16]);
        unsafe { mftd_vad_process(v, at(0x4790), at(0x4798)) };
    }

    #[test]
    fn vad_adds_the_energy_of_the_filtered_block() {
        let _mem = host::fresh();
        let v = vad([0x10, 1, 1, 200, 0]);
        // 0x400 / 4 from each direction, halved: 0x100 per sample.
        vad_block_of(v, 0x400);
        assert_eq!(host::peeks(0x4750, 8), [0x100; 8]);
        // 8 squares of 0x100, shifted by 10, times 410 / 4.
        assert_eq!(host::peeks(0x4738, 3), [52480, 0, 1]);
        // A filter of gain 1.75: 8 samples of -28672 give 2^31 and more
        // after the factor of 410.
        host::poke(0x4770, &[0x7000, 0x7000]);
        host::poke(0x4704, &[0xc000, 0xc000]);
        host::poke(0x4738, &[0, 0, 0]);
        vad_block_of(v, 0x8000);
        assert_eq!(host::peeks(0x4750, 8), [0x9000; 8]);
        assert_eq!(host::peeks(0x4738, 2), [0, 0x273d]);
        // The period's sum stops at 2^31 - 1.
        host::poke(0x4738, &[0, 0x7000]);
        vad_block_of(v, 0x8000);
        assert_eq!(host::peeks(0x4738, 2), [0xffff, 0x7fff]);
    }

    #[test]
    fn vad_evaluates_the_histogram() {
        let _mem = host::fresh();
        let v = vad([0x10, 1, 1, 200, 0]);
        host::poke(0x4706, &[5; HIST_BINS]);
        // A period above the threshold of 16, in bin 14.
        host::poke(0x4738, &[0, 0x10, 9, 0, 0]);
        vad_block_of(v, 0);
        let mut hist = [0; HIST_BINS];
        assert_eq!(host::peeks(0x4706, HIST_BINS as u16), hist);
        assert_eq!(host::peeks(0x4738, 5), [0, 0, 0, 1, 0]);
        assert_eq!(unsafe { (*v).flag }, 1);
        // 100 times the peak reaches 1 times 200.
        host::poke(0x4778, &[0x10, 2, 1, 50, 0]);
        host::poke(0x4738, &[0, 0x10, 9]);
        vad_block_of(v, 0);
        hist[14] = 1;
        assert_eq!(host::peeks(0x4706, HIST_BINS as u16), hist);
        assert_eq!(host::peeks(0x4738, 5), [0, 0, 0, 1, 1]);
        host::poke(0x4738, &[0, 0x10, 9]);
        vad_block_of(v, 0);
        assert_eq!(host::peeks(0x4738, 5), [0, 0, 0, 0, 0]);
        assert_eq!(unsafe { (*v).flag }, 0);
        // At the threshold, only the period ends.
        host::poke(0x4738, &[16, 0, 9, 7, 1]);
        vad_block_of(v, 0);
        assert_eq!(host::peeks(0x4738, 5), [0, 0, 0, 7, 1]);
    }
}
