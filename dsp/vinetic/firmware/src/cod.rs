//! Coder control.

use core::ptr::null_mut;

use crate::agc::{CodObj, cod_cmd_agc};
use crate::cmd::{Cmd, command_error};
use crate::data::{
    AGC_CMD_WORD, CHANNELS, COD_CH_MEM_TABLE, COD_CH_STATUS, COD_CTL_WORD, COD_DEC_CTRL,
    COD_DEC_RESTART_MASK, COD_DEC_TICK_COUNT, COD_DEC_TICK_TCB, COD_ENC_CTRL, COD_ENC_IN_SAMPLE,
    COD_ENC_TICK_TCB, COD_FRAME_LEN_TBL, COD_PTE_TABLE_A, COD_PTE_TABLE_B, COD_RES_MEM_TABLE,
    COD_TICK_COUNT, DecCtrl, FAX_DP_CFG, RTP_PT_TABLE, RTP_TIMESTAMP, SIG_ARRAY_COD_OUT,
    STAT1_SHADOW, past_signals,
};
use crate::fax::fax_dp_halt;
use crate::jb::zero_words;
use crate::mem::{Ptr, U32, at, ext_7e};
use crate::rom::{
    code_ptr, os_task_create, os_task_delete, os_task_set_entry, os_task_suspend,
    pkt_in_flush_channel, stage_bypass, tick_idle,
};
use crate::rtp::EncCtrl;
use crate::rtp_rx::rtcp_clear_rx_stats;

/// Argument block of a tick task.  The task runs once per sample and
/// calls the tick function of each channel with the channel's object.
#[repr(C)]
pub struct TickTcb {
    /// Not read by the tick tasks.
    pub word0: u16,
    /// Code pointers.  The fax data pump puts its tick functions here
    /// too.
    pub tick_fn: [U32; CHANNELS],
    /// The channel's `EncCtrl` or `DecCtrl` while the channel is enabled,
    /// else null.
    pub obj: [Ptr<CodObj>; CHANNELS],
    /// The tick task, or 0xFFFF.
    pub task: u16,
}

/// Entry of `COD_CH_MEM_TABLE`: addresses of a task's memory block and
/// of its stack.
#[repr(C)]
pub struct TaskMem {
    pub mem: u16,
    pub stack: u16,
}

const _: () = assert!(size_of::<TickTcb>() == 2 * 0xe);

const EN: u16 = 0x8000;
/// Data word 2 of `ECMD_COD_CH`: the decoder runs.
const DEC: u16 = 0x0800;
/// Data word 2 of `ECMD_COD_CH`: the encoder type.
const ENC: u16 = 0x1f;
/// `os_task_create`: queue 1, and a task that waits to be resumed.
const QUEUE_1: u32 = 0x1_0000;
const NOT_PERIODIC: u32 = 0x1_0002;
const EVERY_TICK: u32 = 0x1_0001;

fn enc_tick_start() -> u32 {
    code_ptr!(cod_enc_tick_start)
}

fn dec_tick_start() -> u32 {
    code_ptr!(cod_dec_tick_start)
}

fn enc_task_entry() -> u32 {
    code_ptr!(cod_enc_task_entry)
}

fn dec_task_entry() -> u32 {
    code_ptr!(cod_dec_task)
}

/// At the start: the coder module disabled, and the
/// timestamps and tick counts 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_init_globals() {
    unsafe {
        *COD_CTL_WORD = 0;
        *RTP_TIMESTAMP = U32(0);
        // The decoder timestamps and the four 32-bit words behind them.
        zero_words(COD_DEC_TICK_COUNT.cast(), 16);
        *COD_TICK_COUNT = 0;
        *COD_DEC_RESTART_MASK = 0;
    }
}

/// At the start: the stored words of `ECMD_COD_CH`, all 0
/// apart from gains of 0 dB.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_init_saved_cmd() {
    unsafe {
        for ch in 0..CHANNELS {
            let saved = &mut (*COD_ENC_CTRL)[ch].saved_cmd;
            saved[0] = 0;
            saved[1] = 0;
            saved[2] = 0x6060;
            saved[3] = 0;
            saved[4] = 0;
        }
    }
}

/// `ECMD_COD_CTL`, COD 0x00.
///
/// A read returns the stored word.  A write looks at EN, bit 15, of the
/// data word.  A write of another length than one, or a read of more than
/// one word, is a command error.
///
/// - **EN 1:** stores the word.  With EN 0 in the stored word, first puts
///   the idle tick function and no object into the four channels of both
///   tick tasks and creates the tasks.
/// - **EN 1 to 0:** stores the word, stops each running fax data pump,
///   disables each coder channel that has a tick function through
///   `cod_cmd_ch`, with the channel's stored words and EN 0 as the
///   command, and deletes the tick tasks.
/// - **Both 0:** stores no word.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_ctl(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let stored = *COD_CTL_WORD;
        if c.is_read() {
            if !c.read_fits(1) {
                return;
            }
            return c.set(0, stored);
        }
        if c.len() != 1 {
            return command_error();
        }
        let new = c.get(0);
        let enc = COD_ENC_TICK_TCB;
        let dec = COD_DEC_TICK_TCB;
        if new & EN != 0 {
            if stored & EN == 0 {
                (*enc).word0 = 0x4596;
                (*dec).word0 = 0x4595;
                for ch in 0..CHANNELS {
                    (*enc).tick_fn[ch] = U32(tick_idle());
                    (*dec).tick_fn[ch] = U32(tick_idle());
                    (*enc).obj[ch].set(null_mut());
                    (*dec).obj[ch].set(null_mut());
                }
                let entry = code_ptr!(cod_enc_tick_task_entry);
                (*enc).task = os_task_create(enc.cast(), 0, 7, EVERY_TICK, entry);
                let entry = code_ptr!(cod_dec_tick_task_entry);
                (*dec).task = os_task_create(dec.cast(), 0, 8, EVERY_TICK, entry);
            }
            *COD_CTL_WORD = new;
            return;
        }
        if stored & EN == 0 {
            return;
        }
        *COD_CTL_WORD = new;
        for ch in 0..CHANNELS {
            fax_dp_halt(ch);
            if (*enc).tick_fn[ch].0 == tick_idle() && (*dec).tick_fn[ch].0 == tick_idle() {
                continue;
            }
            // The command buffer gets ECMD_COD_CH with five words.
            let saved = &(*COD_ENC_CTRL)[ch].saved_cmd;
            *cmd = 0x600 | ch as u16;
            *cmd.add(1) = 0x6105;
            c.set(0, saved[0] & !EN);
            c.set(1, saved[1]);
            c.set(2, saved[2]);
            c.set(3, saved[3]);
            c.set(4, saved[4]);
            cod_cmd_ch(cmd);
        }
        os_task_delete((*enc).task);
        (*enc).task = 0xffff;
        os_task_delete((*dec).task);
        (*dec).task = 0xffff;
    }
}

/// The linear factor of a gain byte of `ECMD_COD_CH`: five bits of
/// mantissa below an implied one, and three bits of exponent.
fn gain(byte: u16) -> u16 {
    (byte & 0x1f | 0x20) << (9 - (byte >> 5 & 7))
}

/// `ECMD_COD_CH`, COD 0x01; `cod_cmd_ctl` calls the handler
/// too, to disable a channel.
///
/// | Word | Content |
/// |---|---|
/// | 0 | Bit 15 EN, bits 11..8 CODNR, bit 7 NS, bit 6 EM, bits 5..0 I1 |
/// | 1 | HP, PF, CNG, BFI, bit 11 DEC, IM, bit 9 PST, bit 8 SC, bits 7..5 PTE, bits 4..0 ENC |
/// | 2 | GAIN1 and GAIN2 |
/// | 3 | Bit 14 `bitalign_enc_aal`, bits 13..8 I2, bits 5..0 I3 |
/// | 4 | Bits 13..8 I4, bits 5..0 I5 |
///
/// A read returns up to the five stored words.  Command errors: a read of
/// more words; a write of fewer than two, with an input above signal
/// 0x2F, or with a CODNR at or above the number of coder resources (four
/// at most, the entries of the memory table); and an enable with the
/// CODNR of another enabled channel, with another CODNR than the running
/// channel's, with a fax data pump on the channel, or with the CODNR or
/// the channel as the DPNR of a pump.  Otherwise the write stores as many
/// words as the command has, and then looks at EN of the stored and of the
/// new word:
///
/// - **1 to 0:** stops the channel's AGC through `cod_cmd_agc`, puts the
///   idle tick functions and no objects into the tick tasks, drops the
///   channel's packets from the inbox, and deletes the two tasks.
/// - **0 to 1:** a command error with the coder module disabled,
///   before any store.  Otherwise puts the start tick functions and the
///   channel's objects into the tick tasks, fills the pointers of the
///   encoder and decoder control, creates the two tasks, and clears the
///   RTCP receive statistics.
/// - **EN 1:** applies the words.  ENC 0 idles the encoder's tick
///   function and suspends its task, and DEC 0 does the same for the
///   decoder; a change from 0 puts the start tick function.  Inputs,
///   coder type, frame and packet length, gains, and option bits go to
///   the encoder control, and words 1 and 3 and GAIN2 to the decoder
///   control.
///
/// The command buffer holds an `ECMD_COD_AGC` command after a disable
/// with a running AGC.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_ch(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let ch = c.channel();
        let enc = &raw mut (*COD_ENC_CTRL)[ch];
        let dec = &raw mut (*COD_DEC_CTRL)[ch];
        let saved = (&raw mut (*enc).saved_cmd).cast::<u16>();
        let data = cmd.add(2);
        if c.is_read() {
            if !c.read_fits(5) {
                return;
            }
            return core::ptr::copy_nonoverlapping(saved, data, 5);
        }
        let len = c.len();
        if len < 2 {
            command_error();
            return;
        }
        let word0 = *data;
        let res = word0 >> 8 & 0xf;
        if res >= 1 << (ext_7e() >> 8 & 3) || res >= CHANNELS as u16 {
            return command_error();
        }
        let was_enabled = *saved & EN != 0;
        if past_inputs(data, len) || word0 & EN != 0 && resource_taken(ch, word0) {
            return command_error();
        }
        let old1 = *saved.add(1);
        let starts = word0 & EN != 0 && !was_enabled;
        if starts && *COD_CTL_WORD & EN == 0 {
            return command_error();
        }
        *saved = word0;
        *saved.add(1) = *data.add(1);
        if len >= 3 {
            *saved.add(2) = *data.add(2);
        }
        if len >= 4 {
            *saved.add(3) = *data.add(3);
        }
        if len >= 5 {
            *saved.add(4) = *data.add(4);
        }
        if word0 & EN == 0 {
            if was_enabled {
                stop(cmd, ch, enc, dec);
            }
            return;
        }
        if starts {
            if *COD_CTL_WORD & EN == 0 {
                return command_error();
            }
            start(ch, enc, dec);
        }
        configure(ch, enc, dec, old1);
    }
}

/// Whether one of the inputs I1 to I5 among the `len` data words names
/// no signal.
#[inline(never)]
unsafe fn past_inputs(data: *const u16, len: u16) -> bool {
    unsafe {
        past_signals(*data, 0x20)
            || len > 3 && past_signals(*data.add(3), 0x2020)
            || len > 4 && past_signals(*data.add(4), 0x2020)
    }
}

/// Whether the resource of `word0` is not free for channel `ch`: the
/// channel runs on another one, another enabled channel uses the
/// resource, a fax data pump runs on the channel, or the pump of any
/// channel has the resource or the channel as DPNR.
#[inline(never)]
unsafe fn resource_taken(ch: usize, word0: u16) -> bool {
    unsafe {
        for other in 0..CHANNELS {
            let word = (*COD_ENC_CTRL)[other].saved_cmd[0];
            if word & EN != 0 && ((word ^ word0) & 0xf00 == 0) != (other == ch) {
                return true;
            }
            let pump = (*FAX_DP_CFG)[other].dp[0];
            let dpnr = (pump >> 8 & 0xf) as usize;
            if pump & EN != 0 && (other == ch || dpnr == ch || (pump ^ word0) & 0xf00 == 0) {
                return true;
            }
        }
        false
    }
}

unsafe fn stop(cmd: *mut u16, ch: usize, enc: *mut EncCtrl, dec: *mut DecCtrl) {
    unsafe {
        let agc = (*AGC_CMD_WORD)[ch];
        if agc & EN != 0 {
            *cmd = 0x600 | ch as u16;
            *cmd.add(1) = 0x6301;
            *cmd.add(2) = agc & !EN;
            cod_cmd_agc(cmd);
        }
        let enc_tick = COD_ENC_TICK_TCB;
        let dec_tick = COD_DEC_TICK_TCB;
        (*enc_tick).tick_fn[ch] = U32(tick_idle());
        (*dec_tick).tick_fn[ch] = U32(tick_idle());
        (*enc_tick).obj[ch].set(null_mut());
        (*dec_tick).obj[ch].set(null_mut());
        pkt_in_flush_channel((*enc).channel | 0x400);
        os_task_delete((*enc).task);
        (*enc).task = 0xffff;
        os_task_delete((*dec).task);
        (*dec).task = 0xffff;
        (*dec).dec_status &= 0xe0;
        decoder_stopped(dec);
    }
}

/// Bits 8 and 9 of `STAT1_SHADOW`: VPOU-JBH and VPOU-JBL, the play-out
/// delay of a fixed jitter buffer above the initial size or below the
/// minimum.
const JBH: u16 = 1 << 8;
const JBL: u16 = 1 << 9;

/// What a stopped decoder leaves: silence on its output in place of the
/// last sample, and neither jitter buffer limit of the
/// stream before.
unsafe fn decoder_stopped(dec: *mut DecCtrl) {
    unsafe {
        *(*dec).out_sample.get() = 0;
        *STAT1_SHADOW.add((*dec).channel as usize) &= !(JBH | JBL);
    }
}

unsafe fn start(ch: usize, enc: *mut EncCtrl, dec: *mut DecCtrl) {
    unsafe {
        let enc_tick = COD_ENC_TICK_TCB;
        let dec_tick = COD_DEC_TICK_TCB;
        (*enc_tick).tick_fn[ch] = U32(enc_tick_start());
        (*dec_tick).tick_fn[ch] = U32(dec_tick_start());
        (*enc_tick).obj[ch].set(enc.cast());
        (*dec_tick).obj[ch].set(dec.cast());
        let enc_mem = &(*COD_CH_MEM_TABLE)[0][ch];
        let dec_mem = &(*COD_CH_MEM_TABLE)[1][ch];
        (*enc).mem = enc_mem.mem;
        // The decoder's block is the jitter buffer state.
        *dec.cast::<u16>() = dec_mem.mem;
        (*dec).pt_table.set((&raw mut (*RTP_PT_TABLE)[ch]).cast());
        (*enc).agc_stage = U32(stage_bypass());
        (*enc).agc_arg.set(null_mut());
        (*dec).agc_stage = U32(stage_bypass());
        (*dec).agc_arg.set(null_mut());
        (*enc).task = os_task_create(
            enc.cast(),
            enc_mem.stack,
            QUEUE_1 | 8,
            NOT_PERIODIC,
            enc_task_entry(),
        );
        (*dec).task = os_task_create(
            dec.cast(),
            dec_mem.stack,
            QUEUE_1 | 7,
            NOT_PERIODIC,
            dec_task_entry(),
        );
        (*dec).dec_ts.set(&raw mut (*COD_DEC_TICK_COUNT)[ch]);
        let in_sample = &raw mut (*COD_ENC_IN_SAMPLE)[ch];
        (*enc).in_sample.set(in_sample);
        (*dec).in_sample.set(in_sample);
        (*dec).out_sample.set(&raw mut (*SIG_ARRAY_COD_OUT)[ch]);
        (*enc).channel = ch as u16;
        // Event packets go out without an encoder too.
        (*enc).seq = (*enc).seq_start;
        (*dec).channel = ch as u16;
        rtcp_clear_rx_stats((*dec).jb.get());
        let res = &(*COD_RES_MEM_TABLE)[((*enc).saved_cmd[0] >> 8 & 3) as usize];
        (*enc).res_mem = [res[0], res[1]];
        *(&raw mut (*dec).mem).cast::<u16>() = res[2] + 2;
        (*dec).mem2 = res[3];
    }
}

unsafe fn configure(ch: usize, enc: *mut EncCtrl, dec: *mut DecCtrl, old1: u16) {
    unsafe {
        let enc_tick = COD_ENC_TICK_TCB;
        let dec_tick = COD_DEC_TICK_TCB;
        let saved = &(*enc).saved_cmd;
        let word1 = saved[1];
        let enc_type = word1 & ENC;
        if enc_type == 0 {
            (*enc_tick).tick_fn[ch] = U32(tick_idle());
            os_task_set_entry((*enc).task, enc_task_entry());
            os_task_suspend((*enc).task);
        } else if old1 & ENC == 0 {
            (*enc_tick).tick_fn[ch] = U32(enc_tick_start());
        }
        if word1 & DEC == 0 {
            (*dec_tick).tick_fn[ch] = U32(tick_idle());
            os_task_set_entry((*dec).task, dec_task_entry());
            os_task_suspend((*dec).task);
            (*dec).dec_status &= 0xe0;
            decoder_stopped(dec);
        } else if old1 & DEC == 0 {
            (*dec_tick).tick_fn[ch] = U32(dec_tick_start());
        }
        (*enc).inputs = [
            saved[0] & 0x3f,
            saved[3] >> 8 & 0x3f,
            saved[3] & 0x3f,
            saved[4] >> 8 & 0x3f,
            saved[4] & 0x3f,
        ];
        (*enc).enc_type = enc_type;
        let pte = (word1 >> 5 & 7) as usize;
        let mut frame = (*COD_FRAME_LEN_TBL)[enc_type as usize];
        if frame == 0 {
            frame = (*COD_PTE_TABLE_B)[pte];
        }
        (*enc).frame_samples = frame;
        (*enc).packet_samples = (*COD_PTE_TABLE_A)[pte];
        (*enc).gain = gain(saved[2] >> 8);
        // SC, PST, NS, EM, and `bitalign_enc_aal`.
        let mut options = word1 >> 8 & 3;
        options |= saved[0] >> 5 & 4;
        options |= saved[0] >> 3 & 8;
        options |= saved[3] >> 10 & 0x10;
        (*enc).options = options;
        (*dec).cmd_word3 = saved[3];
        (*dec).cmd_word1 = word1;
        (*dec).gain = gain(saved[2]);
    }
}

/// `ECMD_COD_CHDECSTAT`, COD 0x15.
///
/// Clears DEC-CHG of the channel.  A write stores bits 7..6 of the data
/// word; a read returns the stored word.  A write of no word, or a read
/// of more than one, is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_chdecstat(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        if c.len() != 1 {
            return command_error();
        }
        let dec = &mut (*COD_DEC_CTRL)[c.channel()];
        *COD_CH_STATUS.add(c.channel()) &= !1;
        if c.is_read() {
            c.set(0, dec.dec_status);
        } else {
            dec.dec_status = dec.dec_status & 0xff3f | c.get(0) & 0xc0;
        }
    }
}

/// At the firmware's start: the transmit sources and the
/// jitter buffer configuration of the four coder channels.  This also
/// points each decoder at its jitter buffer state
/// and clears the RTCP and sent counters, so that the statistics commands
/// before the channel's first start work on the channel's own records.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_init_channel_defaults() {
    unsafe {
        for ch in 0..CHANNELS {
            let enc = &mut (*COD_ENC_CTRL)[ch];
            enc.seq_start = 0;
            enc.ssrc = [0, 0];
            enc.csrc_cfg = 0;
            enc.csrc_count = 0;
            enc.csrc = [U32(0); 3];
            enc.packets_sent = U32(0);
            enc.octets_sent = U32(0);
            let dec = &mut (*COD_DEC_CTRL)[ch];
            dec.cmd_word1 = 0;
            dec.rx_unsynced = 1;
            dec.jb_cfg = 0;
            dec.jb_adaptive = 0;
            dec.jb_scaling = 0;
            dec.jb_initial_size = 0x80;
            dec.jb_min_size = 0x28;
            dec.jb_max_size = 0x500;
            dec.dec_status = 0;
            dec.jb_late_factor = 2;
            dec.jb_late_scaling = 4;
            dec.jb_decay_shift = 7;
            dec.jb_low_factor = 0x199a;
            dec.jb_high_margin = 0x140;
            let jb = at((*COD_CH_MEM_TABLE)[1][ch].mem);
            dec.jb.set(jb);
            rtcp_clear_rx_stats(jb);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::*;
    use crate::mem::host;

    /// Channel 2's control block and status word.
    const DEC: u16 = 0x4491 + 2 * 0x22;
    const STATUS: u16 = 0x6a7 + 2;

    use crate::rom::host::{Call, FIRST_TASK, take};

    const CTL: u16 = 0x42e8;
    const ENC_TICK: u16 = 0x43d5;
    const DEC_TICK: u16 = 0x43e3;
    const IDLE: u32 = 0xb516;
    const BYPASS: u32 = 0xb51c;
    /// Channel 2: encoder and decoder control, and the jitter buffer.
    const CH: u16 = 2;
    const ENC: u16 = 0x43f1 + 2 * 0x28;
    const JB: u16 = 0x3000;
    const ECMD_COD_CH: u16 = 0x6105;

    fn fresh() -> std::sync::MutexGuard<'static, ()> {
        let mem = host::fresh();
        take();
        mem
    }

    #[test]
    fn start_points_the_decoder_at_cleared_rtcp_counters() {
        let _mem = fresh();
        // A leftover pointer, and leftover counters in the jitter buffer
        // state of channel 2.
        host::poke(0xb4de + 2 * CH, &[JB, 0]);
        host::poke(DEC, &[0x6000]);
        host::poke(JB + 0x69, &[7; 13]);
        unsafe { cod_init_channel_defaults() };
        assert_eq!(host::peek(DEC), JB);
        assert_eq!(host::peeks(JB + 0x69, 13), [0; 13]);
    }

    fn long(addr: u16) -> u32 {
        let w = host::peeks(addr, 2);
        u32::from(w[1]) << 16 | u32::from(w[0])
    }

    /// Tick function and object of a channel: encoder, then decoder.
    fn tick(ch: u16) -> [(u32, u16); 2] {
        [ENC_TICK, DEC_TICK].map(|t| (long(t + 1 + 2 * ch), host::peek(t + 9 + ch)))
    }

    fn create(arg: u16, stack: u16, priority: u32, period: u32, entry: u32) -> Call {
        Call::Create {
            arg,
            stack,
            priority,
            period,
            entry,
        }
    }

    #[test]
    fn ctl_read_returns_the_word() {
        let _mem = fresh();
        host::poke(CTL, &[0x8003]);
        run(cod_cmd_ctl, READ, 1, &[0]);
        assert_eq!((data(1), take()), (vec![0x8003], vec![]));
    }

    #[test]
    fn ctl_enable_creates_the_tick_tasks() {
        let _mem = fresh();
        host::poke(ENC_TICK, &[0xffff; 0x1c]);
        run(cod_cmd_ctl, WRITE, 1, &[0x8000]);
        assert_eq!(
            take(),
            [
                create(
                    ENC_TICK,
                    0,
                    7,
                    0x1_0001,
                    crate::rom::code_ptr!(cod_enc_tick_task_entry)
                ),
                create(
                    DEC_TICK,
                    0,
                    8,
                    0x1_0001,
                    crate::rom::code_ptr!(cod_dec_tick_task_entry)
                ),
            ]
        );
        for ch in 0..4 {
            assert_eq!(tick(ch), [(IDLE, 0); 2]);
        }
        assert_eq!(
            [ENC_TICK, DEC_TICK].map(|t| (host::peek(t), host::peek(t + 0xd))),
            [(0x4596, FIRST_TASK), (0x4595, FIRST_TASK + 1)]
        );
        assert_eq!((host::peek(CTL), failed()), (0x8000, false));
    }

    #[test]
    fn ctl_enable_tests_the_stored_enable_bit() {
        let _mem = fresh();
        host::poke(CTL, &[0x8000]);
        run(cod_cmd_ctl, WRITE, 1, &[0x8001]);
        assert_eq!((host::peek(CTL), take()), (0x8001, vec![]));
        host::poke(CTL, &[1]);
        run(cod_cmd_ctl, WRITE, 1, &[0x8000]);
        assert_eq!((host::peek(CTL), take().len()), (0x8000, 2));
    }

    /// An enabled channel 2 without AGC, with tasks 9 and 10, and the
    /// tick tasks 3 and 4.
    fn running() {
        host::poke(CTL, &[0x8000]);
        host::poke(ENC_TICK + 0xd, &[3]);
        host::poke(DEC_TICK + 0xd, &[4]);
        for ch in 0..4 {
            host::poke(ENC_TICK + 1 + 2 * ch, &[0xb516, 0]);
            host::poke(DEC_TICK + 1 + 2 * ch, &[0xb516, 0]);
        }
        host::poke(
            ENC_TICK + 1 + 2 * CH,
            &[crate::rom::code_ptr!(cod_enc_tick_run) as u16, 0],
        );
        host::poke(
            DEC_TICK + 1 + 2 * CH,
            &[crate::rom::code_ptr!(cod_dec_tick_run) as u16, 0],
        );
        host::poke(ENC_TICK + 9 + CH, &[ENC]);
        host::poke(DEC_TICK + 9 + CH, &[DEC]);
        host::poke(ENC + 6, &[0x8105, 0x0848, 0x6060, 0x0607, 0x0809]);
        host::poke(ENC + 0xc, &[9]);
        host::poke(ENC + 0x12, &[CH]);
        host::poke(DEC + 0xf, &[0xffff]);
        host::poke(DEC + 0x16, &[10]);
        unsafe { host::EXT_7E = 0x0200 };
        host::poke(0x439d + 18, &[0x50]);
        host::poke(0x42c6, &[0x28, 0x50, 0xa0, 0xf0, 0x2c, 0x58, 0x140, 0x1e0]);
        host::poke(0x42ce, &[0x14, 0x14, 0x14, 0x14, 0x16, 0x16, 0x14, 0x14]);
    }

    const STOPPED: [Call; 3] = [Call::Flush(0x400 | CH), Call::Delete(9), Call::Delete(10)];

    fn assert_stopped() {
        assert_eq!(tick(CH), [(IDLE, 0); 2]);
        assert_eq!(
            (host::peek(ENC + 0xc), host::peek(DEC + 0x16)),
            (0xffff, 0xffff)
        );
        assert_eq!(host::peek(DEC + 0xf), 0xe0);
    }

    #[test]
    fn ctl_disable_stops_the_running_channels() {
        let _mem = fresh();
        running();
        // Channel 3 has EN in its words and no tick function.
        host::poke(0x43f1 + 3 * 0x28 + 6, &[0x8000]);
        run(cod_cmd_ctl, WRITE, 1, &[0x0001]);
        let mut calls = STOPPED.to_vec();
        calls.extend([Call::Delete(3), Call::Delete(4)]);
        assert_eq!(take(), calls);
        assert_stopped();
        assert_eq!(host::peeks(ENC + 6, 2), [0x0105, 0x0848]);
        assert_eq!(host::peek(0x43f1 + 3 * 0x28 + 6), 0x8000);
        assert_eq!(
            (host::peek(ENC_TICK + 0xd), host::peek(DEC_TICK + 0xd)),
            (0xffff, 0xffff)
        );
        assert_eq!((host::peek(CTL), failed()), (1, false));
        // The command of the channel replaced the one in the buffer.
        assert_eq!(
            host::peeks(BUF, 7),
            [0x602, ECMD_COD_CH, 0x0105, 0x0848, 0x6060, 0x0607, 0x0809]
        );
    }

    #[test]
    fn ctl_disable_stops_a_fax_data_pump() {
        let _mem = fresh();
        running();
        // The modulator of channel 1 runs on the decoder tick.
        let control = 0xb7be + 8;
        host::poke(control, &[0x8100]);
        host::poke(
            DEC_TICK + 3,
            &[crate::rom::code_ptr!(fax_mod_tick_start) as u16, 0],
        );
        run(cod_cmd_ctl, WRITE, 1, &[0]);
        assert_eq!(host::peek(control), 0x0100);
        assert_eq!(host::peeks(DEC_TICK + 3, 2), [0xb516, 0]);
        // The pump's task goes too.
        assert_eq!(take().len(), 6);
    }

    #[test]
    fn ctl_disable_with_other_bits_stored() {
        let _mem = fresh();
        running();
        host::poke(CTL, &[0x8001]);
        run(cod_cmd_ctl, WRITE, 1, &[0]);
        assert_eq!((host::peek(CTL), take().len()), (0, 5));
    }

    #[test]
    fn ch_read_returns_five_words() {
        let _mem = fresh();
        running();
        run(cod_cmd_ch, READ | CH, 1, &[0; 6]);
        assert_eq!(data(6), [0x8105, 0x0848, 0x6060, 0x0607, 0x0809, 0]);
    }

    #[test]
    fn ch_short_write_does_no_work() {
        let _mem = fresh();
        running();
        run(cod_cmd_ch, WRITE | CH, 1, &[0x0105]);
        assert_eq!((host::peek(ENC + 6), take()), (0x8105, vec![]));
        assert!(failed());
    }

    #[test]
    fn ch_resource_past_the_chip_count() {
        let _mem = fresh();
        running();
        run(cod_cmd_ch, WRITE | CH, 2, &[0x8405, 0x0848]);
        assert_eq!((host::peek(ENC + 6), failed()), (0x8105, true));
        // Bits 9..8 of the chip register give the count, and the memory
        // table has four resources.
        unsafe { host::EXT_7E = 0x0300 };
        host::poke(0x6af, &[0]);
        run(cod_cmd_ch, WRITE | CH, 2, &[0x8405, 0x0848]);
        assert_eq!((host::peek(ENC + 6), failed()), (0x8105, true));
    }

    #[test]
    fn ch_resource_of_another_channel() {
        let _mem = fresh();
        running();
        unsafe { host::EXT_7E = 0x0200 };
        let other = 0x43f1 + 6;
        host::poke(other, &[0x8305]);
        // A running channel keeps its resource.
        run(cod_cmd_ch, WRITE | CH, 2, &[0x8005, 0x0848]);
        assert_eq!((host::peek(ENC + 6), failed()), (0x8105, true));
        host::poke(0x6af, &[0]);
        run(cod_cmd_ch, WRITE | CH, 2, &[0x0305, 0x0848]);
        assert_eq!((host::peek(ENC + 6), failed()), (0x0305, false));
        let _ = take();
        // Channel 0 runs on resource 3.
        run(cod_cmd_ch, WRITE | CH, 2, &[0x8305, 0x0848]);
        assert_eq!((host::peek(ENC + 6), failed()), (0x0305, true));
        host::poke(other, &[0x0305]);
        host::poke(0x6af, &[0]);
        run(cod_cmd_ch, WRITE | CH, 2, &[0x8305, 0x0848]);
        assert_eq!((host::peek(ENC + 6), failed()), (0x8305, false));
    }

    #[test]
    fn ch_input_past_the_signals() {
        let _mem = fresh();
        running();
        let words = [0x8105, 0x0848, 0, 0, 0x3000];
        for (len, words) in [(2, [0x8130, 0x0848, 0, 0, 0]), (5, words)] {
            host::poke(0x6af, &[0]);
            run(cod_cmd_ch, WRITE | CH, len, &words);
            assert_eq!((host::peek(ENC + 6), failed()), (0x8105, true));
        }
    }

    /// The tables that a start of channel 2 with resource 1 reads.
    fn start_tables() {
        host::poke(0xb4d6 + 2 * CH, &[0x3100, 0x3180]);
        host::poke(0xb4de + 2 * CH, &[JB, 0x3280]);
        host::poke(0xb4a6 + 12, &[0x3300, 0x3310, 0x3320, 0x3330]);
        host::poke(JB + 0x69, &[0xffff; 0xd]);
    }

    const WORDS: [u16; 5] = [0x81c5, 0x4b52, 0x7f41, 0x4607, 0x0809];

    #[test]
    fn ch_enable_starts_the_channel() {
        let _mem = fresh();
        running();
        host::poke(ENC + 6, &[0; 5]);
        host::poke(ENC, &[0xffff; 6]);
        host::poke(DEC, &[0xffff; 6]);
        start_tables();
        run(cod_cmd_ch, WRITE | CH, 5, &WORDS);
        assert_eq!(
            take(),
            [
                create(
                    ENC,
                    0x3180,
                    0x1_0008,
                    0x1_0002,
                    crate::rom::code_ptr!(cod_enc_task_entry)
                ),
                create(
                    DEC,
                    0x3280,
                    0x1_0007,
                    0x1_0002,
                    crate::rom::code_ptr!(cod_dec_task)
                ),
            ]
        );
        assert_eq!(
            tick(CH),
            [
                (crate::rom::code_ptr!(cod_enc_tick_start), ENC),
                (crate::rom::code_ptr!(cod_dec_tick_start), DEC)
            ]
        );
        assert_eq!(host::peeks(ENC, 3), [0x3100, 0x3300, 0x3310]);
        assert_eq!((long(ENC + 3), host::peek(ENC + 5)), (BYPASS, 0));
        assert_eq!(host::peeks(ENC + 6, 5), WORDS);
        // Input sample, task, inputs, channel, packet and frame length,
        // coder type, gain of 0x7f, and all five option bits.
        assert_eq!(
            host::peeks(ENC + 0xb, 0xd),
            [
                0x4593, FIRST_TASK, 5, 6, 7, 8, 9, CH, 0xa0, 0x50, 18, 0xfc0, 0x1f
            ]
        );
        assert_eq!(host::peeks(DEC, 3), [JB, 0x3322, 0x3330]);
        assert_eq!((long(DEC + 3), host::peek(DEC + 5)), (BYPASS, 0));
        assert_eq!(host::peeks(DEC + 6, 2), [0x4607, 0x4b52]);
        // Output and input sample, channel, gain of 0x41, timestamp, task,
        // and payload types.
        assert_eq!(
            host::peeks(DEC + 0x11, 7),
            [
                0xa03a,
                0x4593,
                CH,
                0x1080,
                0xeeb,
                FIRST_TASK + 1,
                0x4519 + 0x1e * CH
            ]
        );
        assert_eq!(host::peeks(JB + 0x68, 0xf), [0; 0xf]);
        assert!(!failed());
    }

    #[test]
    fn ch_enable_needs_the_resource_free_of_pumps() {
        // A pump on the channel, channel 3's demodulator on resource 1, and
        // channel 3's demodulator with DPNR 2, the channel.
        for (at, word) in [
            (0xb7be + 8 * CH, 0x8305),
            (0xb7be + 8 * 3, 0xc100),
            (0xb7be + 8 * 3, 0xc200),
        ] {
            let _mem = fresh();
            running();
            host::poke(ENC + 6, &[0; 5]);
            host::poke(at, &[word]);
            run(cod_cmd_ch, WRITE | CH, 5, &WORDS);
            assert_eq!((take(), failed()), (vec![], true));
            assert_eq!(host::peek(ENC + 6), 0);
        }
    }

    #[test]
    fn ch_enable_needs_the_module() {
        let _mem = fresh();
        running();
        host::poke(ENC + 6, &[0; 5]);
        host::poke(CTL, &[0]);
        run(cod_cmd_ch, WRITE | CH, 5, &WORDS);
        assert_eq!((take(), failed()), (vec![], true));
        assert_eq!(host::peek(ENC + 6), 0);
    }

    #[test]
    fn ch_write_while_disabled_stores_the_words() {
        let _mem = fresh();
        running();
        host::poke(ENC + 6, &[0x0105]);
        run(cod_cmd_ch, WRITE | CH, 3, &[0x0106, 0x0849, 0x1234, 0xffff]);
        assert_eq!(
            host::peeks(ENC + 6, 5),
            [0x0106, 0x0849, 0x1234, 0x0607, 0x0809]
        );
        assert_eq!((take(), failed()), (vec![], false));
        assert_eq!(
            tick(CH),
            [
                (crate::rom::code_ptr!(cod_enc_tick_run), ENC),
                (crate::rom::code_ptr!(cod_dec_tick_run), DEC)
            ]
        );
    }

    #[test]
    fn ch_disable_stops_the_agc_and_the_tasks() {
        let _mem = fresh();
        running();
        host::poke(0x42e9 + CH, &[0x8001]);
        host::poke(ENC + 3, &[0x238e, 0, 0x43bd]);
        run(cod_cmd_ch, WRITE | CH, 2, &[0x0105, 0x0848]);
        assert_eq!(take(), STOPPED);
        assert_stopped();
        assert_eq!(host::peek(0x42e9 + CH), 1);
        assert_eq!((long(ENC + 3), host::peek(ENC + 5)), (BYPASS, 0));
        assert_eq!((long(DEC + 3), host::peek(DEC + 5)), (BYPASS, 0));
        assert_eq!(host::peeks(BUF, 3), [0x602, 0x6301, 1]);
        assert!(!failed());
    }

    #[test]
    fn ch_disable_without_agc_keeps_the_command() {
        let _mem = fresh();
        running();
        run(cod_cmd_ch, WRITE | CH, 2, &[0x0105, 0x0848]);
        assert_eq!(take(), STOPPED);
        assert_stopped();
        assert_eq!(host::peeks(BUF, 3), [WRITE | CH, 0x6002, 0x0105]);
        assert_eq!(long(ENC + 3), 0);
    }

    #[test]
    fn ch_encoder_and_decoder_stop_and_restart() {
        let _mem = fresh();
        running();
        // ENC 0 and DEC 0 on the running channel.
        run(cod_cmd_ch, WRITE | CH, 2, &[0x8105, 0x0040]);
        assert_eq!(
            take(),
            [
                Call::SetEntry(9, crate::rom::code_ptr!(cod_enc_task_entry)),
                Call::Suspend(9),
                Call::SetEntry(10, crate::rom::code_ptr!(cod_dec_task)),
                Call::Suspend(10),
            ]
        );
        assert_eq!(tick(CH), [(IDLE, ENC), (IDLE, DEC)]);
        assert_eq!((host::peek(DEC + 0xf), host::peek(ENC + 0x15)), (0xe0, 0));
        // The encoder alone.
        run(cod_cmd_ch, WRITE | CH, 2, &[0x8105, 0x0048]);
        assert_eq!(
            take(),
            [
                Call::SetEntry(10, crate::rom::code_ptr!(cod_dec_task)),
                Call::Suspend(10)
            ]
        );
        assert_eq!(
            tick(CH),
            [
                (crate::rom::code_ptr!(cod_enc_tick_start), ENC),
                (IDLE, DEC)
            ]
        );
        // The decoder too; the running encoder keeps its tick function.
        host::poke(
            ENC_TICK + 1 + 2 * CH,
            &[crate::rom::code_ptr!(cod_enc_tick_run) as u16],
        );
        run(cod_cmd_ch, WRITE | CH, 2, &[0x8105, 0x0852]);
        assert!(take().is_empty());
        assert_eq!(
            tick(CH),
            [
                (crate::rom::code_ptr!(cod_enc_tick_run), ENC),
                (crate::rom::code_ptr!(cod_dec_tick_start), DEC)
            ]
        );
        assert_eq!(host::peeks(ENC + 0x13, 3), [0xa0, 0x50, 18]);
    }

    #[test]
    fn ch_write_of_two_words_applies_the_stored_ones() {
        let _mem = fresh();
        running();
        run(
            cod_cmd_ch,
            WRITE | CH,
            2,
            &[0x8144, 0x0a28, 0xffff, 0xffff, 0xffff],
        );
        assert!(take().is_empty());
        assert_eq!(
            tick(CH),
            [
                (crate::rom::code_ptr!(cod_enc_tick_run), ENC),
                (crate::rom::code_ptr!(cod_dec_tick_run), DEC)
            ]
        );
        assert_eq!(
            host::peeks(ENC + 6, 5),
            [0x8144, 0x0a28, 0x6060, 0x0607, 0x0809]
        );
        // PTE 1 gives the packet and the frame length of coder type 8;
        // PST and EM are set.
        assert_eq!(
            host::peeks(ENC + 0xd, 0xb),
            [4, 6, 7, 8, 9, CH, 0x50, 0x14, 8, 0x800, 0xa]
        );
        assert_eq!(host::peeks(DEC + 6, 2), [0x0607, 0x0a28]);
        assert_eq!(host::peek(DEC + 0x14), 0x800);
    }

    #[test]
    fn write_keeps_the_other_bits() {
        let _mem = host::fresh();
        host::poke(DEC + 0xf, &[0x1234]);
        host::poke(STATUS, &[0x13]);
        run(cod_cmd_chdecstat, WRITE | 2, 1, &[0xffff]);
        assert_eq!(host::peek(DEC + 0xf), 0x12f4);
        assert_eq!(host::peek(STATUS), 0x12);
    }

    #[test]
    fn read_returns_the_word_and_clears_the_flag() {
        let _mem = host::fresh();
        host::poke(DEC + 0xf, &[0x1234]);
        host::poke(STATUS, &[1]);
        run(cod_cmd_chdecstat, READ | 2, 1, &[]);
        assert_eq!((data(1), host::peek(STATUS)), (vec![0x1234], 0));
    }

    #[test]
    fn short_write_is_refused() {
        for (handler, len) in [
            (cod_cmd_ctl as unsafe extern "C" fn(*mut u16), 0),
            (cod_cmd_chdecstat, 0),
        ] {
            let _mem = host::fresh();
            run(handler, WRITE | 1, len, &[0x8001; 8]);
            assert!(failed());
        }
    }
}
