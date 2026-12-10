//! Signaling channels: the channel command, the RTP settings of the event
//! units, and the event generator.

use crate::cmd::{Cmd, command_error};
use crate::data::{
    CHANNELS, CID_RX_CFG, CID_SEND_CFG, COD_CH_SAVED_CMD, COD_CH_STATUS, COD_ENC_CTRL, CPT_CFG,
    DBG_FLAGS, DTMF_GEN_CFG, DTMF_REC_CFG, EVTX_VOICE_MUTE, HOOK_EVENT_STAGE, MFTD_CMD_STORE,
    RTP_TIMESTAMP, SIG_ARRAY, SIG_ARRAY_SIG_OUT, SIG_CH_CFG, SIG_CH_IN_PTRS, SIG_CH_PTR,
    SIG_CH_PTRS, SIG_CTL_WORD, SIG_EVENT_STAGES, SIG_RUN_STAGE, SIG_TASK_TABLE, STAT1_SHADOW,
    SYS_FLAGS0, UTG1_CFG, UTG2_CFG, past_signals,
};
use crate::epou::Epou;
use crate::mem::{Ptr, U32, addr, at};
use crate::rom::{PerChannel, code_ptr, per_channel, pkt_outbox_put, stage_bypass, tick_idle};

/// Entry of `SIG_CH_PTRS`: the event units of a signaling channel.
#[repr(C)]
pub struct ChPtrs {
    pub evtx: Ptr<Evtx>,
    pub epou: Ptr<Epou>,
}

/// Record of a signaling channel in `SIG_TASK_TABLE`.
#[repr(C)]
pub struct Task {
    /// Address of the two input sample words, from `SIG_CH_IN_PTRS`.
    pub in_samples: u16,
    /// Addresses of the inputs I1 and I2 in the signal array.
    pub inputs: [u16; 2],
    /// Addresses of the channel's two outputs in the signal array.
    pub outputs: [u16; 2],
    /// The stage of each module, a code pointer, and its argument.  The
    /// tone detector is module 3.
    pub stage: [U32; 12],
    pub arg: [u16; 12],
    pub evtx: Ptr<Evtx>,
    pub epou: Ptr<Epou>,
    _2b: u16,
    /// The stages of the event transmit and of the event play-out unit.
    pub event_stage: [U32; 2],
}

/// Event transmit unit: sends RFC 2833 packets.
#[repr(C)]
pub struct Evtx {
    _0: [u16; 4],
    /// Bits 6..0: the payload type of sent events (`eventPtUp`).
    pub pt: u16,
    _5: [u16; 3],
    /// High word first.
    pub ssrc: [u16; 2],
    _a: [u16; 4],
    /// Data word 3 of `ECMD_SIG_CH_RTP`, reserved in the driver.
    pub rtp_word3: u16,
    _f: [u16; 2],
    /// The data words of `ECMD_SIG_EV_GEN`: bit 15 of the first starts
    /// the event and the low byte is the duration in 10 ms; the second
    /// is the event code.
    pub gen_request: [u16; 2],
    /// Bit 0: `gen_request` is new.
    pub gen_flags: u16,
    _14: u16,
}

const _: () = assert!(size_of::<Task>() == 2 * 0x30 && size_of::<Evtx>() == 2 * 0x15);

/// Hand a signaling command to `per_channel`: four
/// channels from the low two bits of CMD1, and no broadcast.
#[inline(always)]
pub unsafe fn sig_per_channel(cmd: *mut u16, table: *mut u16, write: PerChannel, read: PerChannel) {
    unsafe {
        per_channel(
            cmd,
            table,
            (size_of::<ChPtrs>() / 2) as u16,
            3,
            CHANNELS as u16,
            *cmd & !0x2000,
            write,
            read,
        )
    }
}

/// `ECMD_SIG_CH_RTP`, SIG 0x10.
///
/// | Word | Content |
/// |---|---|
/// | 0, 1 | SSRC of sent events, high word first |
/// | 2 | Reserved in the driver; stored and read back |
/// | 3 | Bit 15 `enDnEPt`, bits 14..8 `eventPtDn`, bits 6..0 `eventPtUp` |
/// | 4 | Bit 15 `vblock`, bits 10..8 `evMaskTOG`, bits 7..4 `coderCh`, bits 3..2 `a1`, bits 1..0 `a2` |
/// | 5 | Bits 6..0 `evMaskTrig` |
///
/// A write stores parameters only.  A write of five words takes word 5 as
/// 0, and one of four words also takes word 4 as `vblock` with the
/// command's channel as `coderCh`; fewer than four words are a command
/// error, as is a write of more than six words or a read of more than
/// six.  A read returns up to the six words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_cmd_ch_rtp(cmd: *mut u16) {
    unsafe { sig_per_channel(cmd, SIG_CH_PTRS.cast(), sig_ch_rtp_write, sig_ch_rtp_read) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_ch_rtp_write(data: *mut u16, entry: *mut u16) {
    unsafe {
        let len = *data.sub(1) & 0xff;
        if len != 6 {
            if len != 5 {
                if !(4..=6).contains(&len) {
                    return command_error();
                }
                *data.add(4) = 0x8000 | (*data.sub(2) & 0xf) << 4;
            }
            *data.add(5) = 0;
        }
        // `coderCh` names one of four coder channels.
        if *data.add(4) >> 4 & 0xf >= CHANNELS as u16 {
            return command_error();
        }
        let entry = entry.cast::<ChPtrs>();
        let epou = (*entry).epou.get();
        let evtx = (*entry).evtx.get();
        (*epou).cfg = *data.add(4);
        (*epou).trig_mask = *data.add(5);
        let pt = *data.add(3);
        (*epou).pt = if (pt as i16) < 0 { pt >> 8 } else { pt & 0x7f };
        (*evtx).ssrc = [*data, *data.add(1)];
        (*evtx).rtp_word3 = *data.add(2);
        (*evtx).pt = (*evtx).pt & !0x7f | pt & 0x7f;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_ch_rtp_read(data: *mut u16, entry: *mut u16) {
    unsafe {
        if !Cmd(data.sub(2)).read_fits(6) {
            return;
        }
        let entry = entry.cast::<ChPtrs>();
        let epou = (*entry).epou.get();
        let evtx = (*entry).evtx.get();
        *data.add(4) = (*epou).cfg;
        *data.add(5) = (*epou).trig_mask;
        *data = (*evtx).ssrc[0];
        *data.add(1) = (*evtx).ssrc[1];
        *data.add(2) = (*evtx).rtp_word3;
        *data.add(3) = (*epou).pt << 8 | (*evtx).pt & 0x7f;
    }
}

const EN: u16 = 0x8000;
/// `ECMD_SIG_CH`: the channel runs without the event units.
const NO_EVENTS: u16 = 0x80;

/// Let the coder channel that an event play-out unit names send voice
/// packets again.  `coderCh` goes up to 15, past the four words.
unsafe fn unmute_voice(epou: *const Epou) {
    unsafe {
        let coder = ((*epou).cfg >> 4 & 0xf) as usize;
        if coder >= CHANNELS {
            return;
        }
        *EVTX_VOICE_MUTE.cast::<u16>().add(coder) = 0;
    }
}

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// ROM 0xAE0C, the ROM's handler of `ECMD_SIG_CTL`; `bindings.toml`
    /// has the registers.
    fn rom_sig_cmd_ctl(cmd: *mut u16);
}

#[cfg(not(target_arch = "msp430"))]
unsafe fn rom_sig_cmd_ctl(cmd: *mut u16) {
    unsafe {
        if *cmd & 0x8000 != 0 {
            *cmd.add(2) = *SIG_CTL_WORD;
        } else {
            *SIG_CTL_WORD = *cmd.add(2);
        }
    }
}

/// `ECMD_SIG_CTL`, SIG 0x00, in place of ROM 0xAE0C.
///
/// The ROM routine stores the word, and starts or ends the module's task
/// when EN changes.  A disable first disables each enabled channel through
/// `sig_cmd_ch`; the ROM routine would take its unpatched twin.  A read of
/// more than one word, or a write of another length than one, is a command
/// error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_cmd_ctl(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        if c.len() > 1 || !c.is_read() && c.len() != 1 {
            return command_error();
        }
        if !c.is_read() && *SIG_CTL_WORD & !c.get(0) & EN != 0 {
            // The disable that the ROM routine sends: CMD1 with the
            // channel, and the stored word without EN.
            let mut ch_cmd = [0, *cmd.add(1), 0];
            for ch in 0..CHANNELS {
                let cfg = *SIG_CH_CFG.add(ch);
                if cfg & EN != 0 {
                    ch_cmd[0] = *cmd & 0xfff0 | ch as u16;
                    ch_cmd[2] = cfg & !EN;
                    sig_cmd_ch(ch_cmd.as_mut_ptr());
                }
            }
        }
        rom_sig_cmd_ctl(cmd);
    }
}

/// `ECMD_SIG_CH`, SIG 0x01.
///
/// The data word has EN in bit 15, the inputs I1 in bits 13..8 and I2 in
/// bits 5..0, and bit 7, which keeps the event units off.  A channel of 4
/// or more, a write of another length than 1 or with an input above
/// signal 0x2F, or a read of more than one word, is a command error.  A
/// read returns the stored word.  A write that sets EN with the signaling
/// module disabled is a command error; another write stores the word, and
/// then:
///
/// - **EN 1 to 0:** resets the channel's record: the stages of the
///   modules become the bypass stage, their arguments and the pointer to
///   the event transmit unit 0.  Clears EN in the stored commands of the
///   channel's modules, the channel's outputs in the signal array, and
///   the channel's status bits except bits 9..6 of `STAT1_SHADOW` and
///   bits 5, 4, and 0 of `COD_CH_STATUS`.  Resets the unit of the third
///   stage when that stage is not the bypass stage.
/// - **EN 0:** the channel's stage becomes the idle stage, and bits 7, 6,
///   and 1 of `COD_CH_STATUS` 0.
/// - **EN 1:** the record gets the addresses of the inputs and outputs;
///   after EN 0 also the bypass stage for every module, and the channel's
///   stage becomes `sig_stage_first`.  After
///   EN 0, or with bit 7 changed, the record gets the stages of the event
///   units, or the bypass stage with bit 7 set, and bits 7, 6, and 1 of
///   `COD_CH_STATUS` become 0.
///
/// The disable, and the write that sets the event stages, let the coder
/// channel of the play-out unit send voice packets again; the ROM twin
/// at 0xAE76 lacks that.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_cmd_ch(cmd: *mut u16) {
    unsafe {
        let cmd1 = *cmd;
        if cmd1 & 0xc != 0 || *cmd.add(1) & 0xff > 1 {
            return command_error();
        }
        let ch = (cmd1 & 3) as usize;
        let cfg = SIG_CH_CFG.add(ch);
        let data = cmd.add(2);
        if cmd1 & 0x8000 != 0 {
            *data = *cfg;
            return;
        }
        let new = *data;
        if *cmd.add(1) & 0xff < 1 || past_signals(new, 0x2020) {
            return command_error();
        }
        let old = *cfg;
        if new & !old & !*SIG_CTL_WORD & EN != 0 {
            return command_error();
        }
        *cfg = new;
        let task = &raw mut (*SIG_TASK_TABLE)[ch];
        let status = COD_CH_STATUS.add(ch);
        if old & !new & EN != 0 {
            disable(ch, task);
        }
        if old & new & EN == 0 {
            (*SIG_RUN_STAGE)[ch] = U32(if new & EN != 0 {
                first_stage()
            } else {
                tick_idle()
            });
        }
        if new & EN == 0 {
            (*SIG_CH_PTR)[ch] = 0;
            *status &= 0xff3d;
            return;
        }
        (*SIG_CH_PTR)[ch] = addr(SIG_TASK_TABLE) + (size_of::<Task>() / 2 * ch) as u16;
        (*task).in_samples = (*SIG_CH_IN_PTRS)[ch];
        let array = addr(SIG_ARRAY);
        (*task).inputs = [array + (new >> 8 & 0x3f), array + (new & 0x3f)];
        let out = addr(SIG_ARRAY_SIG_OUT) + 2 * ch as u16;
        (*task).outputs = [out, out + 1];
        if old & EN == 0 {
            reset_modules(task);
        }
        if old & EN == 0 || (old ^ new) & NO_EVENTS != 0 {
            *status &= 0xff3d;
            let [evtx, epou] = if new & NO_EVENTS != 0 {
                [stage_bypass(); 2]
            } else {
                [(*SIG_EVENT_STAGES)[0].0, (*SIG_EVENT_STAGES)[1].0]
            };
            (*task).event_stage[0] = U32(evtx);
            (*task).event_stage[1] = U32(epou);
            unmute_voice((*SIG_CH_PTRS)[ch].epou.get());
        }
        core::ptr::copy_nonoverlapping(
            (&raw const (*SIG_CH_PTRS)[ch]).cast::<u16>(),
            (&raw mut (*task).evtx).cast::<u16>(),
            2,
        );
    }
}

/// The bypass stage and no argument for the twelve modules.
unsafe fn reset_modules(task: *mut Task) {
    unsafe {
        (*task).stage = [U32(stage_bypass()); 12];
        (*task).arg = [0; 12];
    }
}

#[inline(always)]
unsafe fn disable(ch: usize, task: *mut Task) {
    unsafe {
        unmute_voice((*task).epou.get());
        let unit = (*(&raw const (*task).arg[2]).cast::<Ptr<u16>>()).get();
        let running = (*task).stage[2].0 != stage_bypass();
        reset_modules(task);
        (*task).evtx.set(core::ptr::null_mut());
        if running {
            *unit.add(0xa).cast::<U32>() = U32(0xffff_ffff);
            *unit.add(9) = 0;
        }
        *STAT1_SHADOW.add(ch) &= 0x3c0;
        *COD_CH_STATUS.add(ch) &= 0x31;
        // Data address 0 is the null pointer of Rust, where only a
        // volatile access is defined.
        let dtmf_rec = DTMF_REC_CFG.cast::<u16>().wrapping_add(ch);
        dtmf_rec.write_volatile(dtmf_rec.read_volatile() & !EN);
        (*CID_SEND_CFG)[ch] &= !EN;
        (*CID_RX_CFG)[ch] &= !EN;
        (*DTMF_GEN_CFG)[ch] &= !EN;
        (*MFTD_CMD_STORE)[ch][0] &= !EN;
        (*UTG1_CFG)[ch] &= !EN;
        (*CPT_CFG)[ch] &= !EN;
        (*UTG2_CFG)[ch] &= !EN;
        (*SIG_ARRAY_SIG_OUT)[ch] = [0, 0];
    }
}

/// `ECMD_SIG_EV_GEN`, SIG 0x0E.
///
/// A write hands the two data words to the event transmit unit of the
/// channel, which starts or stops an RFC 2833 event.  A command error
/// without a store: a read, the broadcast bit, a channel of 4 or more, a
/// signaling channel that is disabled or has bit 7 of its `ECMD_SIG_CH`
/// word set, a disabled coder channel `coderCh`, or fewer than two words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_cmd_ev_gen(cmd: *mut u16) {
    unsafe {
        let cmd1 = *cmd;
        'error: {
            // A read, the broadcast bit, or a channel of 4 or more.
            if cmd1 & 0xa00c != 0 {
                break 'error;
            }
            let ch = (cmd1 & 3) as usize;
            if *cmd.add(1) & 0xff < 2 {
                break 'error;
            }
            if *SIG_CH_CFG.add(ch) & 0x8080 != 0x8000 {
                break 'error;
            }
            let task = SIG_TASK_TABLE.cast::<Task>().add(ch);
            // `coderCh` goes up to 15, past the four coder channels.
            let coder = ((*(*task).epou.get()).cfg >> 4 & 0xf) as usize;
            if coder >= CHANNELS {
                break 'error;
            }
            let saved = COD_CH_SAVED_CMD.cast::<[u16; 0x28]>().add(coder);
            if (*saved.cast::<u16>() as i16) >= 0 {
                break 'error;
            }
            let evtx = (*task).evtx.get();
            (*evtx).gen_request = [*cmd.add(2), *cmd.add(3)];
            (*evtx).gen_flags |= 1;
            return;
        }
        command_error()
    }
}

/// Hook 0x1D0: the defaults of the RTP settings of the
/// event transmit unit that `entry` points to: the events 0x40 and 0x41 in
/// `rtp_word3`, source 0, and payload type 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_ch_rtp_reset(entry: *mut Ptr<Evtx>) {
    unsafe {
        let x = (*entry).get();
        (*x).rtp_word3 = 0x4041;
        (*x).ssrc = [0, 0];
        (*x).pt = 0;
        (*x)._5[0] = 0;
    }
}

/// Hook 0x1D4: the start stage of the event transmit unit of
/// signaling channel `sigch`.  Readies the unit's outbox packet (CMD1, 8
/// words, version 2 with the payload type) and its timers, and returns
/// `evtx_process` as the next stage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn evt_tx_tick_init(task: *mut Task, sigch: u16) -> u32 {
    unsafe {
        let x = (*task).evtx.get();
        let w = x.cast::<u16>();
        let long = |i: usize, v: u32| *w.add(i).cast::<U32>() = U32(v);
        long(0, u32::MAX);
        long(2, 8 << 16 | 0x8500 | sigch as u32);
        (*x).pt = 0x8000 | (*x).pt & 0x7f;
        long(6, 0);
        long(0xa, 0);
        long(0xc, 0xffff);
        long(0xf, 0xffff);
        *w.add(0x10) = *SIG_CH_CFG.add(sigch as usize);
        long(0x11, 0);
        long(0x13, 0xffff << 16);
        code_ptr!(evtx_process)
    }
}

/// Words of `Evtx` as the event functions use them: the event in effect
/// (0xFFFF for none), the end packets left, the outbox packet (CMD1, CMD2,
/// the RTP header from the word of marker and payload type, and the
/// payload: event, E, and volume; duration), the ticks to the next packet,
/// the duration step, the events of the trigger (`rtp_word3`), the last
/// trigger input, inverted, the last `SIG_CH_CFG` word, and the
/// generator's countdown in ticks.
const EV_ID: usize = 0;
const EV_LEFT: usize = 1;
const EV_PACKET: usize = 2;
const EV_RTP: usize = 4;
const EV_SEQ: usize = 5;
const EV_TS: usize = 6;
const EV_WORD: usize = 0xa;
const EV_DURATION: usize = 0xb;
const EV_NEXT: usize = 0xc;
const EV_STEP: usize = 0xd;
const EV_TRIGGERS: usize = 0xe;
const EV_EDGE: usize = 0xf;
const EV_CFG: usize = 0x10;
const EV_GEN_LEFT: usize = 0x14;

/// The id of the trigger's events.
const TRIGGER_ID: u16 = 0x7f;

/// The packet's timestamp: `duration` ticks back.
unsafe fn event_start(x: *mut Evtx, duration: u16) {
    unsafe {
        let w = x.cast::<u16>();
        (*x).pt |= 0x80;
        let ts = (*RTP_TIMESTAMP).0.wrapping_sub(duration as u32);
        *w.add(EV_TS) = (ts >> 16) as u16;
        *w.add(EV_TS + 1) = ts as u16;
    }
}

/// Hook 0x1DC: a request from a detector or the generator
/// to send event `word >> 8` with the volume in bits 5..0, under the id
/// `id`.  Bits 7..6 of `word`: 1 starts the event, or restarts the one of
/// the same id with `duration`; 2 ends it, taking `step` off the
/// duration; 0 only renames it; 3 does nothing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn evtx_event_update(
    task: *mut Task,
    word: u16,
    id: u16,
    duration: u16,
    step: u16,
) {
    unsafe {
        let x = (*task).evtx.get();
        let w = x.cast::<u16>();
        let action = word >> 6 & 3;
        let current = *w.add(EV_ID);
        if (current as i16) < 0 {
            if action == 1 {
                *w.add(EV_ID) = id;
                *w.add(EV_NEXT) = 1;
                *w.add(EV_WORD) = word & !0x40;
                *w.add(EV_DURATION) = duration;
                *w.add(EV_STEP) = step;
                event_start(x, duration);
            }
            return;
        }
        if id != current || action == 3 {
            return;
        }
        let payload = w.add(EV_WORD);
        *payload = *payload & 0xff | word & 0xff00;
        if action & 1 == 0 {
            *w.add(EV_NEXT) = 1;
            if action & 2 != 0 {
                *payload |= 0x80;
                *w.add(EV_DURATION) = (*w.add(EV_DURATION)).wrapping_sub(step);
            }
            return;
        }
        *payload = word & 0xff00 | *payload & 0x3f;
        *w.add(EV_DURATION) = duration;
        event_start(x, duration);
    }
}

/// Hook 0x1DE: ends the event of id `-neg_id` at once, and
/// lets the unit's coder channel send voice again.  `bindings.toml` has
/// the registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn evtx_event_cancel(task: *mut Task, neg_id: u16) {
    unsafe {
        let w = (*task).evtx.get().cast::<u16>();
        if neg_id.wrapping_add(*w.add(EV_ID)) != 0 {
            return;
        }
        // A coder channel of 4 or more has no mute word.
        let coder = ((*(*task).epou.get()).cfg >> 4 & 0xf) as usize;
        if coder < CHANNELS {
            *EVTX_VOICE_MUTE.cast::<u16>().add(coder) = 0;
        }
        *w.add(EV_ID) = 0xffff;
        *w.add(EV_NEXT) = 0xffff;
    }
}

/// One step of `ECMD_SIG_EV_GEN` in the unit of `task`.  A
/// new request starts its event with a countdown of 80 ticks per 10 ms,
/// or 0x8000 without a duration, or ends the event; the countdown, 8
/// ticks a step, ends the event when it runs out.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_ev_gen_tick(task: *mut Task) {
    unsafe {
        let x = (*task).evtx.get();
        let left = x.cast::<u16>().add(EV_GEN_LEFT);
        let mut word = (*x).gen_request[1] << 8 | 0x8d;
        if (*x).gen_flags == 0 {
            if (*left as i16) <= 0 {
                return;
            }
            *left = (*left).wrapping_sub(8);
            if (*left as i16) > 0 {
                return;
            }
        } else {
            let request = (*x).gen_request[0];
            if (request as i16) < 0 {
                let ticks = (request & 0xff) * 0x50;
                *left = if ticks == 0 { 0x8000 } else { ticks };
                word = word & !0xc0 | 0x40;
            } else {
                *left = 0xffff;
            }
            (*x).gen_flags = 0;
        }
        evtx_event_update(task, word, 0x21, 0x50, 0x50);
    }
}

/// The trigger, which bit 14 of the channel's `SIG_CH_CFG`
/// word turns on.  Bit `sigch` of the word at 0x69E is the input, or with
/// bit 6 of `SYS_FLAGS0`, of the signal array word at the index in word
/// 0xFFF4 when that word is below 16.  An input of 0 starts the event of
/// the low byte of `rtp_word3` when no event is in effect, and a change
/// to 1 ends the event as the event of the high byte; another event in
/// effect stays as it is.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn evtx_trigger_edge(task: *mut Task, sigch: u16) {
    unsafe {
        let w = (*task).evtx.get().cast::<u16>();
        let word = if *SYS_FLAGS0 & 1 << 6 != 0 {
            let value = *SIG_ARRAY.wrapping_add(*at::<u16>(0xfff4) as usize);
            if value < 0x10 { value } else { 0 }
        } else {
            *at::<u16>(0x69e)
        };
        let input = word << (15 - sigch);
        let set = input & 0x8000 != 0;
        let idle = (*w.add(EV_ID) as i16) < 0;
        let was_clear = (*w.add(EV_EDGE) as i16) < 0;
        let triggers = *w.add(EV_TRIGGERS);
        let request = if set {
            triggers & 0xff00 | 0x80
        } else {
            triggers << 8 | 0x40
        };
        if idle && set && was_clear {
            *w.add(EV_ID) = TRIGGER_ID;
            *w.add(EV_LEFT) = 2;
        }
        if if set { was_clear } else { idle } {
            *w.add(EV_EDGE) = !input;
            // The payload of another event in effect stays.
            let current = *w.add(EV_ID);
            if (current as i16) < 0 || current == TRIGGER_ID {
                *w.add(EV_WORD) = 0;
            }
            evtx_event_update(task, request, TRIGGER_ID, 1, 0);
        }
    }
}

/// The stage that `evt_tx_tick_init` returns.  Every 8
/// ticks of the channel: runs the event generator and the trigger, and
/// sends the event in effect at once on a change and then every 50 ms,
/// the end three times.  Every tick ends in `sys_status_stage_tail`,
/// whose result is the next stage.  The unit sends nothing for a coder
/// channel of 4 or more in the play-out unit's `cfg`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn evtx_process(task: *mut Task, sigch: u16) -> u32 {
    unsafe {
        if ((*RTP_TIMESTAMP).0 as u16 ^ sigch) & 7 == 0 {
            evtx_step(task, sigch);
        }
        sys_status_stage_tail()
    }
}

// Out of line, so that the seven ticks of eight that skip the step save
// no register.
#[inline(never)]
unsafe fn evtx_step(task: *mut Task, sigch: u16) {
    unsafe {
        sig_ev_gen_tick(task);
        let w = (*task).evtx.get().cast::<u16>();
        let cfg = *SIG_CH_CFG.add(sigch as usize);
        let old = *w.add(EV_CFG);
        *w.add(EV_CFG) = cfg;
        // Bit 14 cleared under bit 15 turns the trigger off.
        if old & !cfg & (old & cfg) >> 1 & 1 << 14 != 0 {
            *w.add(EV_EDGE) = 0xffff;
            evtx_event_cancel(task, TRIGGER_ID.wrapping_neg());
        }
        if cfg & 1 << 14 != 0 {
            evtx_trigger_edge(task, sigch);
        }
        let active = (*w.add(EV_ID) as i16) >= 0;
        let duration = *w.add(EV_DURATION) as u32 + if active { 8 } else { 0 };
        *w.add(EV_DURATION) = duration as u16;
        if active && duration >= 0xffff {
            *w.add(EV_NEXT) = 1;
            *w.add(EV_WORD) |= 0x80;
            *w.add(EV_DURATION) = 0xffff - *w.add(EV_STEP);
        }
        let next = *w.add(EV_NEXT) as i16;
        if next < 0 {
            return;
        }
        let next = next - 8;
        *w.add(EV_NEXT) = next as u16;
        if next > 0 {
            return;
        }
        *w.add(EV_NEXT) = 400;
        let e = (*task).epou.get();
        // A coder channel of 4 or more sends no event packet.
        let coder = ((*e).cfg >> 4 & 0xf) as usize;
        if coder >= CHANNELS {
            return;
        }
        let enc = &raw mut (*COD_ENC_CTRL)[coder];
        let mute = EVTX_VOICE_MUTE.cast::<u16>().add(coder);
        let rtp = *w.add(EV_RTP);
        let payload = *w.add(EV_WORD);
        *w.add(EV_SEQ) = (*enc).seq;
        let marker = rtp & 0x80 != 0;
        if (*e).cfg & 0x8000 != 0 && marker {
            *mute |= 1;
        }
        let code = payload >> 8;
        let triggers = *w.add(EV_TRIGGERS);
        if *w.add(EV_CFG) & 1 << 14 != 0 && (code == triggers >> 8 || code == triggers & 0xff) {
            // A trigger event goes out as a new event of no duration.
            *w.add(EV_RTP) = rtp & !0x80;
            *w.add(EV_WORD) = payload & !0x80;
            *w.add(EV_DURATION) = 0;
            let ts = (*RTP_TIMESTAMP).0;
            *w.add(EV_TS) = (ts >> 16) as u16;
            *w.add(EV_TS + 1) = ts as u16;
        }
        let full = pkt_outbox_put(w.add(EV_PACKET), 1) != 0;
        *w.add(EV_RTP) = rtp & !0x80;
        *w.add(EV_WORD) = payload;
        let mut left = *w.add(EV_LEFT);
        if marker {
            left = 2;
            *w.add(EV_LEFT) = left;
        }
        if marker || (left as i16) >= 0 {
            left = left.wrapping_sub(1);
        }
        if payload & 0x80 != 0 {
            *w.add(EV_ID) = 0xffff;
            *w.add(EV_LEFT) = left;
            if (left as i16) < 0 {
                *w.add(EV_NEXT) = 0xffff;
                *mute = 0;
            }
        }
        if full {
            *COD_CH_STATUS.add(sigch as usize) |= 1 << 6;
        } else {
            (*enc).seq = (*enc).seq.wrapping_add(1);
            let sent = (&raw mut (*e).stats).cast::<U32>();
            (*sent).0 = (*sent).0.wrapping_add(1);
            (*enc).packets_sent.0 = (*enc).packets_sent.0.wrapping_add(1);
            (*enc).octets_sent.0 = (*enc).octets_sent.0.wrapping_add(4);
        }
    }
}

/// The tail of the event transmit stage, every tick.  Debug
/// bits of `DBG_FLAGS` and `SYS_FLAGS0` copy status words and counts of
/// their edges to the signal array words 0xA035 to 0xA05F.  Returns the
/// stage of `HOOK_EVENT_STAGE` as the next stage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_status_stage_tail() -> u32 {
    unsafe {
        // Bits 5 and 4 of `DBG_FLAGS` and bits 7..2 of `SYS_FLAGS0` select
        // the work below; without them, one test serves the tick.
        if (*DBG_FLAGS & 0x30) | (*SYS_FLAGS0 & 0xfc) != 0 {
            status_debug();
        }
        (*HOOK_EVENT_STAGE).0
    }
}

#[inline(never)]
unsafe fn status_debug() {
    unsafe {
        let w = |a: u16| at::<u16>(a);
        let add = |a: u16, n: u16| *w(a) = (*w(a)).wrapping_add(n);
        // Words 0xA035 + `*0xA047` in turn to 0xA046, up to `last`.
        let cycle = |last: u16| {
            let i = *w(0xa047);
            *w(0xa046) = *w(0xa035u16.wrapping_add(i));
            let next = i.wrapping_add(1);
            *w(0xa047) = if (next as i16) > last as i16 { 0 } else { next };
        };
        if *DBG_FLAGS & 1 << 5 != 0 {
            if *w(0xa027) == 0xffff {
                *w(0xa131) = 0xf;
            }
            *w(0xa040) = *w(0xa131);
        }
        if *DBG_FLAGS & 1 << 4 != 0 {
            *DBG_FLAGS &= !(1 << 4);
            let mut a = 0xa035;
            while a < 0xa042 {
                if a != 0xa038 {
                    *w(a) = 0;
                }
                a += 1;
            }
            *w(0xa044) = 0;
            *w(0xa046) = 0;
            *w(0xa047) = 0;
            *w(0xa058) = 0;
            *w(0xa05c) = 0;
        }
        let flags = *SYS_FLAGS0;
        if flags & 1 << 5 != 0 {
            let new = *w(0xa05c);
            let old = *w(0xa044);
            let rise = new & (old ^ new);
            add(0xa03f, (rise >> 9 & 3 != 0) as u16);
            add(0xa03b, (rise >> 13 & 3 != 0) as u16);
            add(0xa040, rise >> 8 & 1);
            add(0xa03c, rise >> 12 & 1);
            add(0xa03d, rise >> 11 & 1);
            add(0xa039, rise >> 15);
            let fall = old & (old ^ new);
            add(0xa03e, fall >> 11 & 1);
            add(0xa03a, fall >> 15);
            *w(0xa041) = 0xffff;
            *w(0xa044) = new;
            cycle(12);
        }
        if flags & 0xfc != 0 {
            let copy = |from: u16, to: u16| {
                let mut k = 0;
                while k < 4 {
                    *w(to + k) = *w(from + k);
                    k += 1;
                }
            };
            copy(0x69f, 0xa058);
            copy(0x6a7, 0xa05c);
            if flags & 1 << 2 != 0 {
                copy(0x6a3, 0xa040);
                copy(0x6ab, 0xa044);
            }
            if flags & 1 << 4 != 0 {
                let mut a = 0x6a7;
                while a < 0x6af {
                    *w(a) &= 0xff7d;
                    a += 1;
                }
            }
        }
        if flags & 1 << 3 != 0 {
            let new = *w(0xa058);
            let rise = new & (*w(0xa044) ^ new);
            add(0xa035, rise >> 8 & 1);
            add(0xa036, rise >> 9 & 1);
            *w(0xa037) = 0xffff;
            *w(0xa044) = new;
            cycle(2);
        }
    }
}

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// A stage of a channel's modules or event units, which returns the
    /// next one, with the registers of the ROM's runner: `bindings.toml`
    /// names them.  The ROM's module stages read the runner's `r2`, `r3`,
    /// `r6`, `r7`, and `a3l`, e.g., ROM 0xB7E6 the record from `r3` and
    /// the channel from `a3l`.
    #[link_name = "__carmel_call_sig_stage"]
    fn call_stage(
        code: u32,
        r0: *mut u16,
        r4: *mut u16,
        r1: *mut u16,
        r5: *mut Task,
        a0l: u16,
        r2: *mut u16,
        r3: *mut Task,
        r6: *mut u16,
        r7: *mut u16,
        a3l: u16,
    ) -> u32;
}

#[cfg(not(target_arch = "msp430"))]
#[allow(clippy::too_many_arguments)]
unsafe fn call_stage(
    code: u32,
    _: *mut u16,
    _: *mut u16,
    _: *mut u16,
    _: *mut Task,
    _: u16,
    _: *mut u16,
    _: *mut Task,
    _: *mut u16,
    _: *mut u16,
    _: u16,
) -> u32 {
    code
}

/// The stages of a channel after the first run, as a code pointer.
#[cfg(target_arch = "msp430")]
fn run_stage() -> u32 {
    sig_stage_run_modules as *const () as usize as u32
}

#[cfg(not(target_arch = "msp430"))]
fn run_stage() -> u32 {
    0x5ad4
}

/// The first stage of a channel, as a code pointer.
#[cfg(target_arch = "msp430")]
fn first_stage() -> u32 {
    sig_stage_first as *const () as usize as u32
}

#[cfg(not(target_arch = "msp430"))]
fn first_stage() -> u32 {
    0x5abc
}

/// Runs the stage at `slot` and keeps the stage that the stage returns.
/// The bypass stage does no work and names itself, so it does not run.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn stage(
    slot: *mut U32,
    r0: *mut u16,
    r4: *mut u16,
    r1: *mut u16,
    a0l: u16,
    r2: *mut u16,
    task: *mut Task,
    r6: *mut u16,
    scratch: *mut u16,
    sigch: u16,
) {
    unsafe {
        let code = (*slot).0;
        if code != stage_bypass() {
            *slot = U32(call_stage(
                code, r0, r4, r1, task, a0l, r2, task, r6, scratch, sigch,
            ));
        }
    }
}

/// ROM 0xAF68: the first stage of a signaling channel.
/// Clears word 0x2B and the two words at `in_samples`, runs the event
/// transmit stage and then the play-out stage, each with the record in
/// `r0` and `sigch` in `a0l`, and returns the
/// stage that runs the modules.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_stage_first(task: *mut Task, sigch: u16) -> u32 {
    unsafe {
        let scratch = at::<u16>((*task).in_samples);
        (*task)._2b = 0;
        *scratch = 0;
        *scratch.add(1) = 0;
        // The ROM's runner holds the record in `r2` and `sigch` in `r7`.
        let (record, held) = (task.cast::<u16>(), at::<u16>(sigch));
        let slots = &raw mut (*task).event_stage;
        let next = call_stage(
            (*slots)[0].0,
            record,
            scratch,
            scratch.add(1),
            task,
            sigch,
            record,
            task,
            scratch,
            held,
            sigch,
        );
        (*slots)[0] = U32(next);
        let next = call_stage(
            (*slots)[1].0,
            record,
            scratch,
            scratch.add(1),
            task,
            sigch,
            record,
            task,
            scratch,
            held,
            sigch,
        );
        (*slots)[1] = U32(next);
        run_stage()
    }
}

/// ROM 0xAF80: the stages of a signaling channel on each
/// tick after the first.  Copies the two input samples to the words at
/// `in_samples`, runs the play-out stage, modules 0, 8, 1, 2, 9, 10, 3,
/// and 7, and the event transmit stage, keeps the stage that each
/// returns, and copies the two words to the outputs.  Each stage gets
/// the registers of the ROM's runner, and a module on the bypass stage,
/// which does no work, does not run.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_stage_run_modules(task: *mut Task, sigch: u16) -> u32 {
    unsafe {
        let t = task;
        let scratch = at::<u16>((*t).in_samples);
        let (x, y) = (at::<u16>((*t).inputs[0]), at::<u16>((*t).inputs[1]));
        *scratch = *x;
        *scratch.add(1) = *y;
        let s1 = scratch.add(1);
        let st = &raw mut (*t).stage;
        let args = &raw const (*t).arg;
        let arg = |i: usize| at::<u16>((*args)[i]);
        let record = t.cast::<u16>();
        let es = &raw mut (*t).event_stage;
        let run =
            |slot: *mut U32, r0, r4, r1, a0l| stage(slot, r0, r4, r1, a0l, y, t, x, scratch, sigch);
        // Some stages get the low word of the stage before's result, which
        // the ROM's runner leaves in `a0l`: the stage that the slot holds.
        // A read from memory spares a branch around a move for the bypass
        // stage.
        let prev = |slot: *mut U32| slot.cast::<u16>().read_volatile();
        run(&raw mut (*es)[1], record, scratch, s1, sigch);
        run(&raw mut (*st)[0], arg(0), x, y, prev(&raw mut (*es)[1]));
        run(&raw mut (*st)[8], arg(8), scratch, s1, sigch);
        run(&raw mut (*st)[1], arg(1), scratch, s1, sigch);
        run(
            &raw mut (*st)[2],
            arg(2),
            scratch,
            s1,
            prev(&raw mut (*st)[1]),
        );
        run(
            &raw mut (*st)[9],
            arg(9),
            scratch,
            s1,
            prev(&raw mut (*st)[2]),
        );
        run(
            &raw mut (*st)[10],
            arg(10),
            scratch,
            s1,
            prev(&raw mut (*st)[9]),
        );
        run(&raw mut (*st)[3], arg(3), x, y, prev(&raw mut (*st)[10]));
        run(&raw mut (*st)[7], arg(7), x, y, prev(&raw mut (*st)[3]));
        let (o1, o2) = (at::<u16>((*t).outputs[0]), at::<u16>((*t).outputs[1]));
        stage(
            &raw mut (*es)[0],
            record,
            scratch,
            s1,
            sigch,
            o1,
            t,
            o2,
            scratch,
            sigch,
        );
        *o1 = *scratch;
        *o2 = *s1;
        run_stage()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::*;
    use crate::mem::host;

    const EVTX: u16 = 0x3000;
    const EPOU: u16 = 0x3100;
    const CH: u16 = 2;

    /// Channel 2 with its units, filled with ones.
    fn setup() {
        host::poke(0x268 + 2 * CH, &[EVTX, EPOU]);
        host::poke(0xa06f + 0x30 * CH + 0x29, &[EVTX, EPOU]);
        host::poke(EVTX, &[0xffff; 0x14]);
        host::poke(EPOU, &[0xffff; 0x36]);
    }

    fn stored() -> (Vec<u16>, u16, Vec<u16>, u16, u16) {
        (
            host::peeks(EVTX + 8, 2),
            host::peek(EVTX + 0xe),
            host::peeks(EPOU + 0x26, 2),
            host::peek(EPOU + 0x35),
            host::peek(EVTX + 4),
        )
    }

    #[test]
    fn rtp_write_of_six_words() {
        let _mem = host::fresh();
        setup();
        let words = [0x1234, 0x5678, 0x9abc, 0xe265, 0x0715, 0x007f];
        run(sig_cmd_ch_rtp, WRITE | CH, 6, &words);
        assert_eq!(
            stored(),
            (
                vec![0x1234, 0x5678],
                0x9abc,
                vec![0x0715, 0x007f],
                0xe2,
                0xffe5
            )
        );
        // Neighbors keep their words.
        assert_eq!(host::peeks(EVTX + 0xa, 4), [0xffff; 4]);
        assert_eq!(host::peeks(EPOU + 0x28, 2), [0xffff; 2]);
        assert!(!failed());
        host::poke(EVTX + 4, &[0x0065]);
        run(sig_cmd_ch_rtp, READ | CH, 6, &[0; 6]);
        assert_eq!(data(6), words);
    }

    #[test]
    fn rtp_write_without_downstream_enable() {
        let _mem = host::fresh();
        setup();
        run(sig_cmd_ch_rtp, WRITE | CH, 6, &[0, 0, 0xffff, 0x62e5, 0, 0]);
        assert_eq!(host::peek(EPOU + 0x35), 0x65);
        run(sig_cmd_ch_rtp, READ | CH, 6, &[0; 6]);
        assert_eq!(data(4)[3], 0x6565);
        run(sig_cmd_ch_rtp, WRITE | CH, 6, &[0, 0, 0xffff, 0, 0, 0]);
        assert_eq!(host::peek(EPOU + 0x35), 0);
    }

    #[test]
    fn rtp_write_defaults_by_length() {
        let _mem = host::fresh();
        setup();
        run(sig_cmd_ch_rtp, WRITE | CH, 5, &[1, 2, 3, 4, 0x0715, 9]);
        assert_eq!(host::peeks(EPOU + 0x26, 2), [0x0715, 0]);
        run(sig_cmd_ch_rtp, WRITE | 0x50 | CH, 4, &[1, 2, 3, 4, 8, 9]);
        assert_eq!(host::peeks(EPOU + 0x26, 2), [0x8020, 0]);
        assert_eq!(stored().0, [1, 2]);
        assert!(!failed());
    }

    #[test]
    fn rtp_write_of_a_coder_channel_past_the_last() {
        let _mem = host::fresh();
        setup();
        run(sig_cmd_ch_rtp, WRITE | CH, 6, &[1, 2, 3, 4, 0x0745, 9]);
        assert!(failed());
        assert_eq!(stored().0, [0xffff; 2]);
    }

    #[test]
    fn rtp_write_of_other_lengths() {
        let _mem = host::fresh();
        setup();
        run(sig_cmd_ch_rtp, WRITE | CH, 3, &[1, 2, 3]);
        assert_eq!(
            stored(),
            (vec![0xffff; 2], 0xffff, vec![0xffff; 2], 0xffff, 0xffff)
        );
        assert!(failed());

        host::poke(0x6af, &[0]);
        run(sig_cmd_ch_rtp, WRITE | CH, 7, &[1, 2, 3, 4, 5, 6, 7]);
        assert!(failed());
        assert_eq!(stored().0, [0xffff; 2]);
    }

    const CFG: u16 = 0x18 + CH;
    const TASK: u16 = 0xa06f + 0x30 * CH;
    const STATUS: u16 = 0x6a7 + CH;
    const RUN_STAGE: u16 = 0xa061 + 2 * CH;
    const BYPASS: [u16; 2] = [0xb51c, 0];
    /// The unit of the third module.
    const UNIT: u16 = 0x3200;

    /// An enabled module, the units with coder channel 1, the hooks, and
    /// ones in the status words and in the channel's record.
    fn ch_setup() {
        setup();
        host::poke(0x28, &[0x8000]);
        host::poke(EPOU + 0x26, &[0x8015]);
        host::poke(0x1d4, &[0x39fa, 0, 0x3cd6, 0]);
        host::poke(0x264 + CH, &[0xa6d0]);
        host::poke(0x42df, &[1; 4]);
        host::poke(STATUS, &[0xffff]);
        host::poke(0x69f + CH, &[0xffff]);
        host::poke(TASK, &[0xffff; 0x30]);
        host::poke(0xa069 + CH, &[0xffff]);
        host::poke(UNIT, &[0x1111; 0xd]);
    }

    /// The record of a channel that `sig_cmd_ch` enabled with inputs
    /// 0x21 and 0x05, without the last five words.
    fn record(stages: &[u16; 2], args: u16) -> Vec<u16> {
        let mut r = vec![0xa6d0, 0xa041, 0xa025, 0xa048 + 2 * CH, 0xa049 + 2 * CH];
        r.extend(stages.repeat(12));
        r.extend([args; 12]);
        r.extend([EVTX, EPOU, 0xffff]);
        r
    }

    #[test]
    fn ch_read_returns_the_word() {
        let _mem = host::fresh();
        ch_setup();
        host::poke(CFG, &[0x8123]);
        run(sig_cmd_ch, READ | CH, 1, &[0]);
        assert_eq!((data(1), host::peek(TASK)), (vec![0x8123], 0xffff));
        run(sig_cmd_ch, READ | 4 | CH, 1, &[0]);
        assert!(failed());
    }

    #[test]
    fn ch_input_past_the_signals() {
        for word in [0x8030, 0xb000] {
            let _mem = host::fresh();
            ch_setup();
            run(sig_cmd_ch, WRITE | CH, 1, &[word]);
            assert_eq!(
                (host::peek(CFG), host::peek(TASK), failed()),
                (0, 0xffff, true)
            );
        }
    }

    #[test]
    fn ch_enable_needs_the_module() {
        let _mem = host::fresh();
        ch_setup();
        host::poke(0x28, &[0x7fff]);
        run(sig_cmd_ch, WRITE | CH, 1, &[0x8000]);
        assert_eq!(
            (host::peek(CFG), host::peek(TASK), failed()),
            (0, 0xffff, true)
        );
    }

    #[test]
    fn ch_enable_fills_the_record() {
        let _mem = host::fresh();
        ch_setup();
        run(sig_cmd_ch, WRITE | CH, 1, &[0xa105]);
        assert_eq!(host::peeks(TASK, 0x2c), record(&BYPASS, 0));
        assert_eq!(host::peeks(TASK + 0x2c, 4), [0x39fa, 0, 0x3cd6, 0]);
        assert_eq!(host::peeks(RUN_STAGE, 2), [0x5abc, 0]);
        assert_eq!(host::peek(0xa069 + CH), TASK);
        assert_eq!((host::peek(CFG), host::peek(STATUS)), (0xa105, 0xff3d));
        // Coder channel 1 sends voice again.
        assert_eq!(host::peeks(0x42df, 4), [1, 0, 1, 1]);
        assert!(!failed());
    }

    #[test]
    fn ch_enable_without_events() {
        let _mem = host::fresh();
        ch_setup();
        run(sig_cmd_ch, WRITE | CH, 1, &[0xa185]);
        assert_eq!(host::peeks(TASK + 0x2c, 4), [0xb51c, 0, 0xb51c, 0]);
        assert_eq!(host::peeks(0x42df, 4), [1, 0, 1, 1]);
    }

    #[test]
    fn ch_write_to_a_running_channel() {
        let _mem = host::fresh();
        ch_setup();
        host::poke(CFG, &[0x8000]);
        host::poke(RUN_STAGE, &[0x5ad4, 0]);
        run(sig_cmd_ch, WRITE | CH, 1, &[0xa105]);
        // New inputs; the stages, the status, and the mute flag stay.
        assert_eq!(host::peeks(TASK, 0x30), {
            let mut r = record(&[0xffff; 2], 0xffff);
            r.extend([0xffff; 4]);
            r
        });
        assert_eq!(host::peeks(RUN_STAGE, 2), [0x5ad4, 0]);
        assert_eq!((host::peek(STATUS), host::peek(0x42df + 1)), (0xffff, 1));
        // A change of bit 7 sets the event stages.
        run(sig_cmd_ch, WRITE | CH, 1, &[0xa185]);
        assert_eq!(host::peeks(TASK + 0x2c, 4), [0xb51c, 0, 0xb51c, 0]);
        assert_eq!(host::peeks(TASK + 5, 2), [0xffff; 2]);
        assert_eq!((host::peek(STATUS), host::peek(0x42df + 1)), (0xff3d, 0));
    }

    #[test]
    fn ch_disable_resets_the_channel() {
        let _mem = host::fresh();
        ch_setup();
        host::poke(CFG, &[0xa105]);
        host::poke(TASK + 0x1f, &[UNIT]);
        host::poke(TASK + 0x29, &[EVTX, EPOU]);
        for base in [0, 4, 8, 0xc, 0x10, 0x14, 0x74] {
            host::poke(base, &[0xffff; 4]);
        }
        host::poke(0x1c, &[0xffff; 12]);
        host::poke(0xa048, &[0x5555; 8]);
        run(sig_cmd_ch, WRITE | CH, 1, &[0x2105]);
        let mut r = vec![0xffff; 5];
        r.extend(BYPASS.repeat(12));
        r.extend([0; 12]);
        r.extend([0, EPOU, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff]);
        assert_eq!(host::peeks(TASK, 0x30), r);
        assert_eq!(
            host::peeks(UNIT + 8, 5),
            [0x1111, 0, 0xffff, 0xffff, 0x1111]
        );
        assert_eq!(host::peeks(RUN_STAGE, 2), [0xb516, 0]);
        assert_eq!(host::peek(0xa069 + CH), 0);
        assert_eq!(
            (host::peek(CFG), host::peek(STATUS), host::peek(0x69f + CH)),
            (0x2105, 0x31, 0x3c0)
        );
        for base in [0, 4, 8, 0xc, 0x10, 0x14, 0x74] {
            assert_eq!(
                host::peeks(base, 4),
                [0xffff, 0xffff, 0x7fff, 0xffff],
                "{base:x}"
            );
        }
        assert_eq!(host::peeks(0x1c + 3 * CH - 1, 3), [0xffff, 0x7fff, 0xffff]);
        assert_eq!(
            host::peeks(0xa048, 8),
            [0x5555, 0x5555, 0x5555, 0x5555, 0, 0, 0x5555, 0x5555]
        );
        assert_eq!(host::peeks(0x42df, 4), [1, 0, 1, 1]);
        assert!(!failed());
    }

    #[test]
    fn module_disable_disables_the_enabled_channels() {
        let _mem = host::fresh();
        ch_setup();
        host::poke(CFG, &[0xa105]);
        host::poke(TASK + 0x29, &[EVTX, EPOU]);
        // Channel 1 is disabled.
        host::poke(CFG - 1, &[0x2000]);
        run(sig_cmd_ctl, WRITE, 1, &[0]);
        assert_eq!(host::peeks(CFG - 1, 2), [0x2000, 0x2105]);
        assert_eq!(host::peeks(RUN_STAGE, 2), [0xb516, 0]);
        // The voice of coder channel 1 goes out again.
        assert_eq!(host::peeks(0x42df, 4), [1, 0, 1, 1]);
        assert_eq!((host::peek(0x28), failed()), (0, false));
    }

    #[test]
    fn module_command_lengths() {
        let _mem = host::fresh();
        ch_setup();
        host::poke(CFG, &[0xa105]);
        for (cmd1, len) in [(WRITE, 0), (WRITE, 2), (READ, 2)] {
            host::poke(0x6af, &[0]);
            run(sig_cmd_ctl, cmd1, len, &[0, 0]);
            assert_eq!((host::peek(0x28), host::peek(CFG)), (0x8000, 0xa105));
            assert!(failed());
        }
        host::poke(0x6af, &[0]);
        run(sig_cmd_ctl, READ, 1, &[]);
        assert_eq!((data(1), failed()), (vec![0x8000], false));
    }

    #[test]
    fn ch_disable_leaves_a_bypassed_unit() {
        let _mem = host::fresh();
        ch_setup();
        host::poke(CFG, &[0x8000]);
        host::poke(TASK + 9, &BYPASS);
        host::poke(TASK + 0x1f, &[UNIT]);
        run(sig_cmd_ch, WRITE | CH, 1, &[0]);
        assert_eq!(host::peeks(UNIT + 9, 3), [0x1111; 3]);
    }

    #[test]
    fn ch_write_while_disabled() {
        let _mem = host::fresh();
        ch_setup();
        run(sig_cmd_ch, WRITE | CH, 1, &[0x0105]);
        assert_eq!(host::peeks(TASK, 0x30), [0xffff; 0x30]);
        assert_eq!(host::peeks(RUN_STAGE, 2), [0xb516, 0]);
        assert_eq!(host::peek(0xa069 + CH), 0);
        assert_eq!(
            (host::peek(CFG), host::peek(STATUS), host::peek(0x69f + CH)),
            (0x0105, 0xff3d, 0xffff)
        );
    }

    #[test]
    fn ch_coder_channel_past_the_four() {
        let _mem = host::fresh();
        ch_setup();
        host::poke(EPOU + 0x26, &[0x8095]);
        host::poke(0x42e8, &[0x8000]);
        run(sig_cmd_ch, WRITE | CH, 1, &[0x8000]);
        assert_eq!(host::peek(0x42e8), 0x8000);
    }
    const REQUEST: [u16; 2] = [0x8005, 0x0003];

    /// Everything that a start on channel 2 needs, with coder channel 1.
    fn ev_gen_setup() {
        setup();
        host::poke(0x18 + CH, &[0x8000]);
        host::poke(EPOU + 0x26, &[0x8015]);
        host::poke(0x43f7 + 0x28, &[0x8000]);
        host::poke(EVTX + 0x11, &[0, 0, 0x10]);
    }

    #[test]
    fn ev_gen_hands_over_the_request() {
        let _mem = host::fresh();
        ev_gen_setup();
        run(sig_cmd_ev_gen, WRITE | CH, 2, &REQUEST);
        assert_eq!(host::peeks(EVTX + 0x11, 3), [0x8005, 0x0003, 0x11]);
        assert_eq!(host::peek(EVTX + 0x10), 0xffff);
        assert!(!failed());
    }

    #[test]
    fn ev_gen_rejects() {
        let cases: [(u16, fn()); 7] = [
            (READ | CH, || {}),
            (WRITE | 0x2000 | CH, || {}),
            (WRITE | 6, || {}),
            (WRITE | CH, || host::poke(0x18 + CH, &[0])),
            (WRITE | CH, || host::poke(0x18 + CH, &[0x8080])),
            (WRITE | CH, || host::poke(0x43f7 + 0x28, &[0x7fff])),
            (WRITE | CH, || {
                host::poke(EPOU + 0x26, &[0x8095]);
                host::poke(0x43f7 + 9 * 0x28, &[0x8000]);
            }),
        ];
        for (cmd1, change) in cases {
            let _mem = host::fresh();
            ev_gen_setup();
            change();
            run(sig_cmd_ev_gen, cmd1, 2, &REQUEST);
            assert_eq!(host::peeks(EVTX + 0x11, 3), [0, 0, 0x10], "{cmd1:04x}");
            assert!(failed());
        }
    }

    #[test]
    fn ev_gen_short_write() {
        let _mem = host::fresh();
        ev_gen_setup();
        run(sig_cmd_ev_gen, WRITE | CH, 1, &REQUEST);
        assert!(failed());
    }

    #[test]
    fn short_write_is_refused() {
        let _mem = host::fresh();
        run(sig_cmd_ch, WRITE | 1, 0, &[0x8001; 8]);
        assert!(failed());
    }
}
