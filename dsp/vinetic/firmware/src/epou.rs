//! Event play-out unit: plays received RFC 2833 events.

use crate::cmd::{Cmd, command_error};
use crate::data::{
    CHANNELS, COD_CH_STATUS, COD_DEC_RESTART_MASK, COD_DEC_TICK_COUNT, COD_DEC_TICK_TCB,
    DTMF_FREQ_TABLE, JB_LAST_SEQ, JB_TRACE_RESYNC_MASK, RTP_RX_SSRC, RTP_TIMESTAMP, SIG_CH_CFG,
    SIG_CH_PTRS, SYS_FLAGS0,
};
use crate::jb::JbState;
use crate::mem::{Ptr, U32, at, is_null};
use crate::rom::code_ptr;
use crate::rtp_rx::{jb_ext_seq_update, rtcp_update_jitter};
use crate::sig::{ChPtrs, Evtx, Task, sig_per_channel};

/// Bits of `COD_CH_STATUS`.
const EPOU_TRIG: u16 = 1 << 1;
const EPOU_ST: u16 = 1 << 7;

#[repr(C)]
pub struct Epou {
    /// Play-out statistics: 32-bit counters in words 0, 2, and 8, low
    /// word first, and 16-bit counters in words 4 to 7.
    pub stats: [u16; 10],
    /// Timestamp of the event that plays.
    pub play_ts: U32,
    /// Ticks left of the hold that an event starts, `HOLD`; a packet of
    /// the held event updates the event.
    pub hold: U32,
    /// Bit 0: an event packet arrived since the last reset.
    pub flags: u16,
    /// Rejected packets in a row; the third restarts the decoder.
    pub errors: u16,
    /// Ticks that the event played, or that the unit waits for.
    pub ticks: u16,
    pub state: u16,
    /// The events to play in timestamp order; the first one plays.
    pub queue: [Entry; QUEUE],
    /// Data word 4 of `ECMD_SIG_CH_RTP`; bits 7..4 name the coder channel.
    pub cfg: u16,
    /// Data word 5 of `ECMD_SIG_CH_RTP`: `evMaskTrig`.
    pub trig_mask: u16,
    /// The answer of `ECMD_EPOU_TRIG`.
    pub trigger: u16,
    /// The tone of the event, for `epou_tone_sample`.
    pub tone: [u16; 7],
    /// Timestamp and event of the last trigger, and the ticks during which
    /// a packet of that timestamp triggers no more.
    pub trig_ts: U32,
    pub trig_code: u16,
    pub trig_hold: U32,
    /// Payload type of received events; bit 7 is `enDnEPt`.
    pub pt: u16,
}

/// An event of the play-out queue.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Entry {
    pub ts: U32,
    /// The first payload word of the event: the event in bits 15..8, E in
    /// bit 7, and the volume in bits 5..0.  `USED` marks the entry.
    pub word: u16,
    /// Ticks to play.
    pub duration: u16,
}

const QUEUE: usize = 5;

const _: () = assert!(size_of::<Epou>() == 2 * 0x36);

/// The status word of the channel of a callback's command.
///
/// The channel comes from CMD1, the same bits from which the ROM picks the
/// table entry.
unsafe fn status(data: *mut u16) -> *mut u16 {
    unsafe { COD_CH_STATUS.add((*data.sub(2) & 3) as usize) }
}

/// Store `value` in `count` words.
///
/// The volatile store keeps the loop from becoming a `memset`, which the
/// compiler runs byte by byte for a pointer from memory.
unsafe fn fill(mut p: *mut u16, value: u16, count: u16) {
    for _ in 0..count {
        unsafe {
            p.write_volatile(value);
            p = p.add(1);
        }
    }
}

/// Event play-out statistics, SIG 0x11.
///
/// A read returns the ten statistics words, the 32-bit counters high word
/// first, and clears EPOU-ST.  A write clears the statistics and EPOU-ST;
/// with bit 2 of `SYS_FLAGS0`, a write sets words 2 to 9 to 0xFFFF and
/// leaves EPOU-ST.  A read of more than ten words, or a write with data
/// words, is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_cmd_evt_stat(cmd: *mut u16) {
    unsafe {
        sig_per_channel(
            cmd,
            (&raw mut (*SIG_CH_PTRS)[0].epou).cast(),
            sig_evt_stat_write,
            sig_evt_stat_read,
        )
    }
}

pub unsafe extern "C" fn sig_evt_stat_write(data: *mut u16, entry: *mut u16) {
    unsafe {
        if Cmd(data.sub(2)).len() != 0 {
            return command_error();
        }
        let stats = (*entry.cast::<Ptr<Epou>>()).get().cast::<u16>();
        if *SYS_FLAGS0 & 4 != 0 {
            fill(stats.add(2), 0xffff, 8);
        } else {
            *status(data) &= !EPOU_ST;
            fill(stats, 0, 10);
        }
    }
}

pub unsafe extern "C" fn sig_evt_stat_read(data: *mut u16, entry: *mut u16) {
    unsafe {
        if !Cmd(data.sub(2)).read_fits(10) {
            return;
        }
        *status(data) &= !EPOU_ST;
        let s = &(*(*entry.cast::<Ptr<Epou>>()).get()).stats;
        *data = s[1];
        *data.add(1) = s[0];
        *data.add(2) = s[3];
        *data.add(3) = s[2];
        *data.add(4) = s[4];
        *data.add(5) = s[5];
        *data.add(6) = s[6];
        *data.add(7) = s[7];
        *data.add(8) = s[9];
        *data.add(9) = s[8];
    }
}

/// `ECMD_EPOU_TRIG`, SIG 0x0F.
///
/// A read returns the trigger word (`SIG_EPOUTRIG_*` of the driver),
/// clears the word, and clears EPOU-TRIG.  A write, or a read of more than
/// one word, is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_cmd_epou_trig(cmd: *mut u16) {
    unsafe {
        sig_per_channel(
            cmd,
            SIG_CH_PTRS.cast(),
            sig_epou_trig_write_err,
            sig_epou_trig_read,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_epou_trig_write_err(_data: *mut u16, _entry: *mut u16) {
    unsafe { command_error() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sig_epou_trig_read(data: *mut u16, entry: *mut u16) {
    unsafe {
        if !Cmd(data.sub(2)).read_fits(1) {
            return;
        }
        let epou = (*entry.cast::<ChPtrs>()).epou.get();
        *data = (*epou).trigger;
        *status(data) &= !EPOU_TRIG;
        (*epou).trigger = 0;
    }
}

/// Segments of `epou_level_to_linear` in data ROM: limit, slope, and
/// offset of each.
const LEVEL_SEGMENTS: u16 = 0x8089;

/// The amplitude of a tone level, piecewise linear.  Of the
/// three segments whose limit is above the level, the last one gives
/// 2 × slope × level + offset, as a fractional product would; a level at
/// or above every limit gives 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn epou_level_to_linear(level: u16) -> u16 {
    let segments = at::<[u16; 3]>(LEVEL_SEGMENTS);
    let segment = |amplitude: u16, k: usize| {
        let [limit, slope, offset] = unsafe { *segments.add(k) };
        match (level as i16) < limit as i16 {
            true => slope
                .wrapping_mul(level)
                .wrapping_mul(2)
                .wrapping_add(offset),
            false => amplitude,
        }
    };
    segment(segment(segment(0, 0), 1), 2)
}

// The tone generator computes in fractional arithmetic: a product counts
// twice, and a word is bits 31..16 of a 40-bit accumulator.  The functions
// below state that arithmetic in 32 bits.

/// The word of the fractional product of `a` and `b`, which `|a * b|`
/// below 2^31 keeps exact; the product of two -0x8000 gives -0x8000.
fn frac(a: i32, b: i32) -> i32 {
    ((a * b) >> 15) as i16 as i32
}

/// A word saturated to 16 bits, as `lim` does to the accumulator.
fn sat(v: i32) -> i32 {
    v.clamp(-0x8000, 0x7fff)
}

/// Words of a tone in the event play-out state.
const TONE_ROUTE: usize = 0x26;
const TONE_FLAGS: usize = 0x29;
const TONE_LEVEL_ALT: usize = 0x2a;
const TONE_LEVEL: usize = 0x2b;
const TONE_STEP: [usize; 2] = [0x2d, 0x2c];
const TONE_PHASE: [usize; 2] = [0x2f, 0x2e];

/// A sample of a sine oscillator at `level`, and the phase
/// moved by `step`.  The sine of the old phase is an odd polynomial in the
/// phase folded to a quarter wave, rounded and saturated.
unsafe fn osc_step(phase: *mut u16, step: u16, level: u16) -> i32 {
    unsafe {
        let p = *phase;
        *phase = p.wrapping_add(step);
        let p = match p {
            0x4000..0xc000 => 0x8000u16.wrapping_sub(p),
            _ => p,
        };
        let x = sat(2 * p as i16 as i32);
        let square = ((x * x) >> 15) as u32;
        let c = ((square * 0x945) as i32 - 0x2920_8000) >> 15;
        // Bits 31..16 of a sum that leaves 32 bits.
        let c = (2 * square)
            .wrapping_mul(c as u32)
            .wrapping_add(0xc8fc_0000)
            >> 16;
        let y = sat((x * c as i32 + 0x4000) >> 15);
        frac(y, level as i16 as i32)
    }
}

/// One sample of the tone into `out1` and `out2`.  Flags bit
/// 1 runs the first oscillator, at the other level with bit 2, and bit 0
/// the second, half a turn on with bit 3, which the call clears.  The
/// sample is the second oscillator's plus the first's, or times the
/// first's with bit 2.  Route bits 2 and 3 store the sample to `out1`, and
/// bits 0 and 1 to `out2`, saturated; bits 3 and 1 replace the word there
/// in place of adding to the word.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn epou_tone_sample(tone: *mut u16, out1: *mut u16, out2: *mut u16) {
    unsafe {
        let word = |i: usize| *tone.add(i);
        let flags = word(TONE_FLAGS);
        let mut first = 0;
        if flags & 2 != 0 {
            let level = word(if flags & 4 != 0 {
                TONE_LEVEL_ALT
            } else {
                TONE_LEVEL
            });
            first = osc_step(tone.add(TONE_PHASE[0]), word(TONE_STEP[0]), level);
        }
        let mut second = 0;
        if flags & 1 != 0 {
            let phase = tone.add(TONE_PHASE[1]);
            if flags & 8 != 0 {
                *phase = (*phase).wrapping_add(0x8000);
            }
            second = osc_step(phase, word(TONE_STEP[1]), word(TONE_LEVEL));
        }
        if flags & 4 != 0 {
            first = frac(first, second);
        }
        let sample = second.wrapping_add(first) as i16 as i32;
        let route = word(TONE_ROUTE);
        let mix = |out: *mut u16, replace: u16, store: u16| {
            let mut v = sample;
            if route & replace == 0 {
                v += *out as i16 as i32;
            }
            if route & store != 0 {
                *out = sat(v) as u16;
            }
        };
        mix(out1, 8, 0xc);
        mix(out2, 2, 3);
        *tone.add(TONE_FLAGS) &= !8;
    }
}

/// `Entry::word`: the entry holds an event.  The bit is R of the payload,
/// which the sender sets to 0.
const USED: u16 = 1 << 6;
const END: u16 = 1 << 7;

/// `Epou::state`.
const IDLE: u16 = 0xa;
const ARMED: u16 = 0x3c;
const PLAYING: u16 = 0x1e;

/// Ticks of `Epou::hold` and `Epou::trig_hold`: 10 s.
const HOLD: u32 = 80_000;

/// Bits of `Epou::cfg`: play DTMF, the answer tones, and CNG.
const PLAY_DTMF: u16 = 0x100;
const PLAY_ANS: u16 = 0x200;
const PLAY_CNG: u16 = 0x400;

/// Bits of `Epou::trig_mask` and `Epou::trigger`; bits 11..8 of the
/// trigger take the DTMF digit and bits 13..12 count phase reversals.
const TRIG_DTMF: u16 = 1;
const TRIG_ANS: u16 = 2;
const TRIG_CNG: u16 = 0x20;
const TRIG_DIS: u16 = 0x40;

/// Words of `Epou::stats`.
const ST_RECEIVED: usize = 2;
const ST_DISCARDED: usize = 4;
const ST_LATE: usize = 5;
const ST_FULL: usize = 6;
const ST_RESETS: usize = 7;
const ST_OCTETS: usize = 8;

/// Why `epou_count_discard` counts a packet.
const REFUSED: u16 = 1;
const FULL: u16 = 2;
const LATE: u16 = 3;

/// Results of `epou_rx_event_packet`: the event went to the queue, or the
/// packet is handled otherwise, or refused.
const QUEUED: u16 = 0;
const TAKEN: u16 = 1;
const REJECTED: u16 = 2;

/// RFC 4733 events.
const EV_ANS: u16 = 0x20;
const EV_CNG: u16 = 0x24;
const EV_DIS: u16 = 0x36;

unsafe fn stat32(e: *mut Epou, word: usize) -> *mut U32 {
    unsafe { (&raw mut (*e).stats).cast::<u16>().add(word).cast() }
}

fn count(c: &mut u16) {
    *c = c.saturating_add(1);
}

fn add32(c: &mut U32, n: u32) {
    c.0 = c.0.wrapping_add(n);
}

unsafe fn tone(e: *mut Epou, word: usize) -> *mut u16 {
    unsafe { e.cast::<u16>().add(word) }
}

/// Hook 0x1D2: clears the statistics, `cfg`, `trig_mask`,
/// and `trigger` of the unit that `entry` points to.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn epou_reset_stats(entry: *mut Ptr<Epou>) {
    unsafe {
        let e = (*entry).get();
        (*e).cfg = 0;
        (*e).trig_mask = 0;
        (*e).trigger = 0;
        fill((&raw mut (*e).stats).cast(), 0, 10);
    }
}

/// The queue and the play-out state of a reset, and no trigger.
unsafe fn clear_playout(e: *mut Epou) {
    unsafe {
        (*e).hold = U32(0);
        (*e).state = IDLE;
        (*e).flags = 0;
        (*e).errors = 0;
        (*e).trigger = 0;
        for q in &mut (*e).queue {
            q.word = 0;
        }
        (*e).trig_hold = U32(0);
    }
}

/// Hook 0x1D6: the start stage of the event play-out unit of
/// a signaling channel.  Resets the unit and its statistics, clears the
/// resync and restart requests of its coder channel, and returns
/// `epou_process` as the next stage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn epou_init(task: *mut Task) -> u32 {
    unsafe {
        let e = (*task).epou.get();
        let keep = !(1u16 << ((*e).cfg >> 4 & 0xf));
        *JB_TRACE_RESYNC_MASK &= keep;
        *COD_DEC_RESTART_MASK &= keep;
        fill((&raw mut (*e).stats).cast(), 0, 10);
        clear_playout(e);
        *tone(e, TONE_PHASE[0]) = 0;
        *tone(e, TONE_PHASE[1]) = 0;
        (*e).trig_code = 0;
        (*e).queue[0].ts = U32(0x1234_5678);
        epou_process as *const () as usize as u32
    }
}

/// Empties the queue after a resync of the coder channel or
/// three rejected packets, sets EPOU-ST, and counts the reset.
// Out of line, to keep `epou_process` small on the ticks without a reset.
#[inline(never)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn epou_reset_playout(e: *mut Epou, sigch: u16) {
    unsafe {
        *COD_CH_STATUS.add(sigch as usize) |= EPOU_ST;
        count(&mut (*e).stats[ST_RESETS]);
        clear_playout(e);
    }
}

/// Counts a discarded packet and sets EPOU-ST.  A packet
/// that comes too late or with a full queue counts as received for RTCP
/// too, at timestamp `ts`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn epou_count_discard(
    e: *mut Epou,
    jb: *mut JbState,
    ts: u32,
    sigch: u16,
    why: u16,
) {
    unsafe {
        count(&mut (*e).stats[ST_DISCARDED]);
        *COD_CH_STATUS.add(sigch as usize) |= EPOU_ST;
        if why == REFUSED {
            return;
        }
        count(&mut (*e).stats[if why == FULL { ST_FULL } else { ST_LATE }]);
        add32(&mut (*jb).rtcp.received, 1);
        add32(&mut *stat32(e, ST_OCTETS), 4);
        rtcp_update_jitter(jb, ts);
    }
}

/// Counts a rejected packet; the third in a row asks for a
/// restart of the decoder and resets the play-out.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn epou_count_seq_error(e: *mut Epou, sigch: u16, codch: u16) {
    unsafe {
        (*e).errors = (*e).errors.wrapping_add(1);
        if (*e).errors == 3 {
            *COD_DEC_RESTART_MASK |= 1 << codch;
            epou_reset_playout(e, sigch);
        }
    }
}

/// One tick of the play-out of coder channel `codch`, below
/// 4.  An event starts when the decoder reaches its timestamp, and ends
/// after its duration, or when the next event is close.  `epou_tone_sample`
/// writes the tone to `out1` and `out2`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn epou_playout_step(
    e: *mut Epou,
    out1: *mut u16,
    out2: *mut u16,
    codch: u16,
) {
    unsafe { playout(e, out1, out2, codch) }
}

/// `epou_playout_step`, which `epou_process` takes in place, to save a
/// call on every tick.  A function per state keeps the idle state, which
/// most ticks run, free of the other states' registers.
#[inline(always)]
unsafe fn playout(e: *mut Epou, out1: *mut u16, out2: *mut u16, codch: u16) {
    unsafe {
        match (*e).state {
            IDLE => playout_idle(e, codch),
            ARMED => playout_armed(e, out1, out2, codch),
            PLAYING => playout_playing(e, out1, out2, codch),
            _ => {}
        }
    }
}

/// Ticks from the decoder's time of coder channel `codch` to `ts`.
unsafe fn ticks_until(ts: U32, codch: u16) -> i32 {
    unsafe {
        let now = (*COD_DEC_TICK_COUNT.cast::<U32>().add(codch as usize)).0;
        ts.0.wrapping_sub(now) as i32
    }
}

/// The event of `word` is DTMF.
fn is_dtmf(word: u16) -> bool {
    word >> 8 < 0x10
}

/// Ticks before its timestamp that an event arms the unit.
fn lead(word: u16) -> u16 {
    if is_dtmf(word) { 0x190 } else { 0xa0 }
}

#[inline(always)]
unsafe fn playout_idle(e: *mut Epou, codch: u16) {
    unsafe {
        (*e).hold.0 = (*e).hold.0.saturating_sub(1);
        let head = &raw const (*e).queue[0];
        let word = (*head).word;
        let lead = lead(word);
        if word & USED != 0 && ticks_until((*head).ts, codch) <= lead as i32 {
            (*e).ticks = lead;
            (*e).state = ARMED;
            *tone(e, TONE_FLAGS) = 0;
        }
    }
}

#[inline(never)]
unsafe fn playout_armed(e: *mut Epou, out1: *mut u16, out2: *mut u16, codch: u16) {
    unsafe {
        let head = &raw const (*e).queue[0];
        let word = (*head).word;
        let until = ticks_until((*head).ts, codch);
        let lead = lead(word);
        let used = word & USED != 0;
        let ticks = &raw mut (*e).ticks;
        (*e).hold.0 = (*e).hold.0.saturating_sub(1);
        let t = *ticks as i16;
        if t > 0 {
            *ticks = if t == 1 { 0xfb40 } else { t as u16 - 1 };
        } else if t < 0 {
            *ticks += 1;
        }
        if *ticks == 0 && (!used || (lead as i32 + 0x320) < until) {
            (*e).state = IDLE;
            return;
        }
        if (*ticks as i16) <= 0 && used && until <= 0 {
            *ticks = 0;
            (*e).hold = U32(HOLD);
            (*e).play_ts = (*head).ts;
            (*e).state = PLAYING;
            let code = word >> 8;
            let volume = word & 0x3f;
            let level = if volume == 0 { 0x13 } else { volume + 3 };
            *tone(e, TONE_LEVEL) = epou_level_to_linear(level);
            let flags = if is_dtmf(word) {
                let [low, high] = *DTMF_FREQ_TABLE.cast::<[u16; 2]>().add(code as usize);
                *tone(e, TONE_STEP[1]) = low;
                *tone(e, TONE_STEP[0]) = high;
                let level = if volume < 6 { 9 } else { volume + 3 };
                *tone(e, TONE_LEVEL) = epou_level_to_linear(level);
                3
            } else if code == EV_CNG {
                *tone(e, TONE_STEP[1]) = 0x2333;
                1
            } else {
                *tone(e, TONE_STEP[1]) = 0x4333;
                *tone(e, TONE_STEP[0]) = 0x7a;
                *tone(e, TONE_LEVEL_ALT) = 0x1999;
                if code == EV_ANS || code == EV_ANS + 1 {
                    9
                } else {
                    0xf
                }
            };
            *tone(e, TONE_FLAGS) = flags;
        }
        epou_tone_sample(e.cast(), out1, out2);
    }
}

#[inline(never)]
unsafe fn playout_playing(e: *mut Epou, out1: *mut u16, out2: *mut u16, codch: u16) {
    unsafe {
        epou_tone_sample(e.cast(), out1, out2);
        let head = &raw const (*e).queue[0];
        let word = (*head).word;
        let code = word >> 8;
        let dtmf = is_dtmf(word);
        let ticks = &raw mut (*e).ticks;
        *ticks = (*ticks).wrapping_add(1);
        if code == EV_CNG {
            if *ticks < 0xe10 {
                return;
            }
        } else if dtmf {
            if *ticks < 0x168 {
                return;
            }
        } else {
            *ticks = (ticks_until((*head).ts, codch) as u16).wrapping_neg();
        }
        let next = &raw const (*e).queue[1];
        let gap = ticks_until((*next).ts, codch);
        let close = if dtmf { 0x180 } else { 1 };
        if *ticks < (*head).duration && ((*next).word & USED == 0 || gap > close) {
            return;
        }
        (*e).hold.0 = (*e).hold.0.wrapping_sub(1);
        *ticks = if dtmf { 0x180 } else { 0xf9c0 };
        (*e).state = ARMED;
        *tone(e, TONE_FLAGS) = 0;
        let q = &raw mut (*e).queue;
        for i in 0..QUEUE - 1 {
            (*q)[i] = (*q)[i + 1];
        }
        (*q)[QUEUE - 1].word = 0;
    }
}

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (H) ROM 0xE2DE: the packet in the inbox if its CMD1 has the type
    /// and channel of `key`, else null.
    fn pkt_inbox_find(key: u16) -> *mut u16;
}

#[cfg(not(target_arch = "msp430"))]
use host::pkt_inbox_find;

/// Hook 0x1DA: the stage of the event play-out unit of
/// signaling channel `sigch`, once per tick.  Takes an event packet from
/// the inbox and plays the queue into `out1` and `out2`, which hold the
/// channel's inputs.  The unit's coder channel must be below 4; with
/// another, the unit refuses every packet and plays nothing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn epou_process(
    task: *mut Task,
    out1: *mut u16,
    out2: *mut u16,
    sigch: u16,
) -> u32 {
    unsafe {
        let e = (*task).epou.get();
        let codch = (*e).cfg >> 4 & 0xf;
        let valid = (codch as usize) < CHANNELS;
        (*e).trig_hold.0 = (*e).trig_hold.0.saturating_sub(1);
        let bit = 1 << codch;
        if *JB_TRACE_RESYNC_MASK & bit != 0 && valid {
            *JB_TRACE_RESYNC_MASK &= !bit;
            epou_reset_playout(e, sigch);
        }
        let pkt = pkt_inbox_find(0x500 | sigch);
        if !is_null(pkt) {
            take_packet(pkt, task, e, sigch, codch);
        }
        // One test for the idle state of a valid channel, which most ticks
        // take.
        if valid & ((*e).state == IDLE) {
            playout_idle(e, codch);
        } else if valid {
            playout(e, out1, out2, codch);
        }
        epou_process as *const () as usize as u32
    }
}

/// Counts the received packet and takes the event; out of line, to keep
/// `epou_process` small on the ticks without a packet.
#[inline(never)]
unsafe fn take_packet(pkt: *mut u16, task: *mut Task, e: *mut Epou, sigch: u16, codch: u16) {
    unsafe {
        let received = &mut *stat32(e, ST_RECEIVED);
        received.0 = received.0.saturating_add(1);
        epou_rx_event_packet(pkt, e, (*task).evtx.get(), sigch, codch);
    }
}

/// What an event is.
#[derive(Clone, Copy, PartialEq)]
enum Class {
    Dtmf,
    /// ANS, /ANS, ANSam, or /ANSam, with the bit of the trigger.
    Answer(u16),
    Cng,
    Dis,
    /// One of the two events of `Evtx::rtp_word3`.
    Other,
    Unknown,
}

/// One RFC 4733 event packet from the inbox for the unit of
/// signaling channel `sigch` and coder channel `codch`.
///
/// The packet must have the length of its header, extension, padding, and
/// one event, or of two events; the first of two is the event that ended
/// before the second, which starts one tick after the first's duration.
/// The unit takes DTMF, the answer tones, CNG, and DIS, and two more
/// events that the channel's `ECMD_SIG_CH_RTP` word 2 names, as `cfg` and
/// `trig_mask` select; a packet must also be version 2 with the unit's
/// payload type, within 8 s before and 4 s after the decoder's time, and
/// within 50 of the last sequence number.  The first packet after a resync
/// of the decoder sets the decoder's time and the source.  A played event
/// goes to the queue, and a selected one sets the trigger.
///
/// Returns `QUEUED`, `TAKEN`, or `REJECTED`; rejected packets in a row
/// lead to a reset of the play-out.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn epou_rx_event_packet(
    pkt: *mut u16,
    e: *mut Epou,
    evtx: *mut Evtx,
    sigch: u16,
    codch: u16,
) -> u16 {
    unsafe {
        let word = |i: u16| *pkt.add(i as usize);
        let refuse = move || epou_count_discard(e, core::ptr::null_mut(), 0, sigch, REFUSED);
        let reject = move || {
            refuse();
            REJECTED
        };
        let tick = COD_DEC_TICK_TCB.cast::<u16>().add(1 + 2 * codch as usize);
        // The decoder of the coder channel must run.  Coder channels 4 to
        // 15 would name words past the decoder table.
        if codch as usize >= CHANNELS || *tick != code_ptr!(cod_dec_tick_run) as u16 {
            return reject();
        }
        let dec = (*COD_DEC_TICK_TCB).obj[codch as usize]
            .get()
            .cast::<crate::data::DecCtrl>();
        let jb = (*dec).jb.get();
        let head = word(1);
        let len = head & 0xff;
        let rtp = word(2);
        let padded = rtp & 0x2000 != 0;
        let cc = rtp >> 8 & 0xf;
        let seq = word(3);
        let mut ts = (word(4) as u32) << 16 | word(5) as u32;
        let ssrc = (word(6) as u32) << 16 | word(7) as u32;
        // The padding in words, and the byte that counts its bytes.
        let mut pad = 0;
        let mut pad_byte = 0;
        if padded {
            let last = word(1 + len);
            if head & 0x2000 != 0 {
                pad_byte = last >> 8;
                pad = (pad_byte >> 1) + 1;
            } else {
                pad_byte = last & 0xff;
                pad = pad_byte >> 1;
            }
        }
        let mut want = 8 + pad as u32 + 2 * cc as u32;
        if rtp & 0x1000 != 0 {
            if len < 8 + 2 * cc {
                return reject();
            }
            want += 2 + 2 * word(9 + 2 * cc) as u32;
        }
        let mut two = false;
        let mut first = QUEUED;
        if len as u32 != want {
            if len as u32 != want + 2 {
                return reject();
            }
            // Hide the second event from the first call: as padding, or
            // by the length.
            two = true;
            let last = pkt.add(1 + len as usize);
            let saved = *last;
            if padded {
                *last = pad_byte.wrapping_mul(0x101).wrapping_add(0x404);
            } else {
                *pkt.add(1) = head & 0xff00 | (len - 2);
            }
            first = epou_rx_event_packet(pkt, e, evtx, sigch, codch);
            *pkt.add(1) = head;
            *last = saved;
            if first == REJECTED {
                return REJECTED;
            }
            ts = ts.wrapping_add(word(len - pad - 1) as u32).wrapping_add(1);
        }
        let event = word(len - pad);
        let code = event >> 8;
        let end = event & END != 0;
        let mut duration = word(len - pad + 1);
        let class = match code {
            0..0x10 => Class::Dtmf,
            0x20..0x24 => Class::Answer(TRIG_ANS << (code - EV_ANS)),
            EV_CNG => Class::Cng,
            EV_DIS => Class::Dis,
            _ => {
                let pair = (*evtx).rtp_word3;
                if code == pair >> 8 || code == pair & 0xff {
                    Class::Other
                } else {
                    Class::Unknown
                }
            }
        };
        let cfg = (*e).cfg;
        let mask = (*e).trig_mask;
        // Packets of events that the unit neither plays nor reports are
        // dropped.
        let drop = move || {
            if first == QUEUED {
                refuse();
            }
            TAKEN
        };
        let selected = match class {
            Class::Other => *SIG_CH_CFG.add(sigch as usize) & 0x4000 != 0,
            Class::Dtmf => cfg & PLAY_DTMF != 0 || mask & TRIG_DTMF != 0,
            Class::Answer(bit) => cfg & PLAY_ANS != 0 || mask & bit != 0,
            Class::Cng => cfg & PLAY_CNG != 0 || mask & TRIG_CNG != 0,
            Class::Dis => mask & TRIG_DIS != 0,
            Class::Unknown => true,
        };
        if !selected {
            return drop();
        }
        if rtp >> 14 != 2 || (*e).pt & 0x7f != rtp & 0x7f {
            return reject();
        }
        let answer = matches!(class, Class::Answer(_));
        if class == Class::Unknown
            || (class != Class::Other && !answer && duration == 0)
            || (class == Class::Other && duration != 0)
        {
            return drop();
        }
        if answer && duration == 0 && !end {
            duration = 0xffff;
        }
        let i = codch as usize;
        let tick_count = COD_DEC_TICK_COUNT.cast::<U32>().add(i);
        let rx_ssrc = RTP_RX_SSRC.cast::<U32>().add(i);
        let last = JB_LAST_SEQ.cast::<u16>().add(i);
        if (*jb).resynced == 1 && (*e).flags & 1 == 0 {
            (*tick_count).0 = ts.wrapping_sub(0x4b0);
            *last = seq;
            let rtcp = &mut (*jb).rtcp;
            if rtcp.received.0 < 10 || (*rx_ssrc).0 != ssrc {
                rtcp.received = U32(0);
                rtcp.ext_max_seq = U32(seq as u32);
                rtcp.base_seq = seq;
                rtcp.jitter = U32(0);
                let arrival = ts.wrapping_add(duration as u32);
                rtcp.transit = U32((*RTP_TIMESTAMP).0.wrapping_sub(arrival));
                rtcp.expected_prior = U32(0);
                rtcp.received_prior = U32(0);
            }
            (*rx_ssrc).0 = ssrc;
        }
        let rejected_in_a_row = move || {
            epou_count_seq_error(e, sigch, codch);
            TAKEN
        };
        if (*rx_ssrc).0 != ssrc {
            refuse();
            rejected_in_a_row();
            return REJECTED;
        }
        let now = (*tick_count).0;
        if class != Class::Other && ((*e).hold.0 == 0 || (*e).play_ts.0 != ts) {
            let early = ts.wrapping_sub(now.wrapping_add(0xfa00)) as i32 > 0;
            let late = (ts.wrapping_sub(now.wrapping_sub(0x7d00)) as i32) < 0;
            if early || late {
                if first != QUEUED {
                    return TAKEN;
                }
                refuse();
                return rejected_in_a_row();
            }
        }
        let from = seq.wrapping_sub(*last) as i16;
        if !(-50..=50).contains(&from) {
            refuse();
            rejected_in_a_row();
            return REJECTED;
        }
        let played = match class {
            Class::Dtmf => cfg & PLAY_DTMF != 0,
            Class::Answer(_) => cfg & PLAY_ANS != 0,
            Class::Cng => cfg & PLAY_CNG != 0,
            _ => false,
        };
        let octets = stat32(e, ST_OCTETS);
        // A second event whose first one was counted already.
        let taken = move || {
            if first == TAKEN {
                add32(&mut *octets, 4);
            }
            TAKEN
        };
        let arrival = ts.wrapping_add(duration as u32);
        if played && (*e).hold.0 != 0 {
            if (ts.wrapping_sub((*e).play_ts.0) as i32) < 0 {
                if first != QUEUED {
                    return taken();
                }
                epou_count_discard(e, jb, arrival, sigch, LATE);
                return rejected_in_a_row();
            }
            if (*e).hold.0 < HOLD && (*e).play_ts.0 == ts {
                // A packet of the event that plays.
                *last = seq;
                if end {
                    add32(&mut (*jb).rtcp.received, 1);
                    add32(&mut *octets, 4);
                    return TAKEN;
                }
                if first != QUEUED {
                    return taken();
                }
                epou_count_discard(e, jb, arrival, sigch, LATE);
                return TAKEN;
            }
        }
        let rel = ts.wrapping_sub(now) as i32;
        let q = &raw mut (*e).queue;
        let mut used = 0;
        let mut slot = 0;
        let mut dup = false;
        for k in (0..QUEUE).rev() {
            let entry = (*q)[k];
            if entry.word & USED == 0 {
                slot = k;
                continue;
            }
            used += 1;
            let at = entry.ts.0.wrapping_sub(now) as i32;
            if rel < at {
                slot = k;
            } else if rel == at {
                slot = k;
                dup = true;
            }
        }
        if used == QUEUE && played {
            if first != QUEUED {
                return taken();
            }
            epou_count_discard(e, jb, arrival, sigch, FULL);
            return rejected_in_a_row();
        }
        if !two || first != QUEUED {
            add32(&mut (*jb).rtcp.received, 1);
            if !end {
                rtcp_update_jitter(jb, if two { ts } else { arrival });
            }
        }
        jb_ext_seq_update(jb, seq);
        *last = seq;
        (*e).errors = 0;
        add32(&mut *octets, 4);
        if (*e).trig_hold.0 == 0 || (*e).trig_ts.0 != ts {
            let trigger = &raw mut (*e).trigger;
            let fired = |bit| {
                if mask & bit == 0 {
                    return false;
                }
                *trigger |= bit;
                true
            };
            let fired = match class {
                Class::Dtmf => {
                    let f = fired(TRIG_DTMF);
                    if f {
                        *trigger = *trigger & 0xf0ff | code << 8;
                    }
                    f
                }
                Class::Answer(bit) => {
                    let f = fired(bit);
                    // A change between ANS and /ANS, or ANSam and /ANSam,
                    // counts as a phase reversal when both are selected.
                    let pair = if code < EV_ANS + 2 { 4 } else { 0x10 };
                    if mask << 1 & mask & pair != 0 {
                        let mut n = *trigger >> 12 & 3;
                        if (*e).trig_code ^ code == 1 {
                            n = (n + 1).min(3);
                        }
                        *trigger = *trigger & 0xcfff | n << 12;
                    }
                    f
                }
                Class::Cng => fired(TRIG_CNG),
                Class::Dis => fired(TRIG_DIS),
                _ => false,
            };
            if fired {
                *COD_CH_STATUS.add(sigch as usize) |= EPOU_TRIG;
                (*e).trig_ts = U32(ts);
                (*e).trig_code = code;
                (*e).trig_hold = U32(HOLD);
            }
        }
        (*e).flags |= 1;
        if !played {
            return QUEUED;
        }
        let q = q.cast::<Entry>();
        if !dup {
            for k in (slot + 1..QUEUE).rev() {
                *q.add(k) = *q.add(k - 1);
            }
        }
        let entry = &mut *q.add(slot);
        entry.ts = U32(ts);
        let longer = (duration as u32 + 0x320).min(0xffff) as u16;
        if dup {
            entry.duration = if end {
                duration
            } else {
                entry.duration.max(longer)
            };
        } else {
            entry.word = event | USED;
            entry.duration = if end { duration } else { longer };
        }
        QUEUED
    }
}

/// Models of the ROM routines, for tests.
#[cfg(not(target_arch = "msp430"))]
pub mod host {
    pub static mut INBOX: u16 = 0;

    /// The packet at `INBOX` for any key, or null without one.
    pub unsafe extern "C" fn pkt_inbox_find(_key: u16) -> *mut u16 {
        crate::mem::at(unsafe { INBOX })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::*;
    use crate::mem::host;

    const EPOU: u16 = 0x3100;
    const CH: u16 = 3;
    const STATUS: u16 = 0x6a7 + CH;

    /// Channel 3 with statistics 1 to 10, and all status bits set.
    fn setup() {
        host::poke(0x268 + 2 * CH, &[0x3000, EPOU]);
        host::poke(EPOU, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        host::poke(0x6a7, &[0xffff; 4]);
    }

    #[test]
    fn statistics_read() {
        let _mem = host::fresh();
        setup();
        run(sig_cmd_evt_stat, READ | CH, 10, &[0; 11]);
        assert_eq!(data(11), [2, 1, 4, 3, 5, 6, 7, 8, 10, 9, 0]);
        assert_eq!(host::peeks(0x6a7, 4), [0xffff, 0xffff, 0xffff, 0xff7f]);
        assert_eq!(host::peeks(EPOU, 3), [1, 2, 3]);
        assert!(!failed());
    }

    #[test]
    fn statistics_write_clears() {
        let _mem = host::fresh();
        setup();
        run(sig_cmd_evt_stat, WRITE | CH, 0, &[]);
        assert_eq!(host::peeks(EPOU, 11), [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 11]);
        assert_eq!(host::peek(STATUS), 0xff7f);
    }

    #[test]
    fn statistics_write_with_words_is_refused() {
        let _mem = host::fresh();
        setup();
        run(sig_cmd_evt_stat, WRITE | CH, 1, &[0]);
        assert_eq!(host::peeks(EPOU, 3), [1, 2, 3]);
        assert!(failed());
    }

    #[test]
    fn statistics_write_with_the_option_bit() {
        let _mem = host::fresh();
        setup();
        host::poke(0x6a, &[4]);
        run(sig_cmd_evt_stat, WRITE | CH, 0, &[]);
        let mut expected = [0xffff; 11];
        expected[..2].copy_from_slice(&[1, 2]);
        expected[10] = 11;
        assert_eq!(host::peeks(EPOU, 11), expected);
        assert_eq!(host::peek(STATUS), 0xffff);
    }

    #[test]
    fn trigger_read_clears() {
        let _mem = host::fresh();
        setup();
        host::poke(EPOU + 0x27, &[0x1111, 0x0301, 0x2222]);
        run(sig_cmd_epou_trig, READ | CH, 1, &[0, 0x7777]);
        assert_eq!(data(2), [0x0301, 0x7777]);
        assert_eq!(host::peeks(EPOU + 0x27, 3), [0x1111, 0, 0x2222]);
        assert_eq!(host::peeks(0x6a7, 4), [0xffff, 0xffff, 0xffff, 0xfffd]);
        assert!(!failed());
    }

    #[test]
    fn oscillator_gives_a_sine() {
        for p in (0..16).map(|k| k * 0x1000) {
            let mut phase = p;
            let sample = unsafe { osc_step(&mut phase, 0x123, 0x7fff) };
            let sine = (p as f64 / 65536.0 * std::f64::consts::TAU).sin() * 32767.0;
            assert!(
                (sample as f64 - sine).abs() < 8.0,
                "{p:#x}: {sample} for {sine}"
            );
            assert_eq!(phase, p + 0x123);
        }
    }

    #[test]
    fn level_takes_the_last_segment_above() {
        let _mem = host::fresh();
        host::poke(0x8089, &[40, 3, 7, 20, 0xfffe, 0x100, 10, 0x0101, 0xffff]);
        let amplitude = |level| unsafe { epou_level_to_linear(level) };
        assert_eq!(amplitude(30), 3 * 2 * 30 + 7);
        assert_eq!(amplitude(15), 0x100 - 2 * 2 * 15);
        assert_eq!(amplitude(9), 0x1211);
        assert_eq!(amplitude(0xffff), 0xfdfd);
        assert_eq!(amplitude(40), 0);
    }

    #[test]
    fn trigger_write_fails() {
        let _mem = host::fresh();
        setup();
        host::poke(EPOU + 0x28, &[0x0301]);
        run(sig_cmd_epou_trig, WRITE | CH, 1, &[5]);
        assert_eq!(
            (host::peek(EPOU + 0x28), host::peek(STATUS)),
            (0x0301, 0xffff)
        );
        assert!(failed());
    }

    /// The unit of signaling channel 0, its task, the decoder of coder
    /// channel 1 at tick `NOW`, and the packet.
    const E: u16 = 0x3100;
    const TASK: u16 = 0x3200;
    const EVTX: u16 = 0x3240;
    const DEC: u16 = 0x3260;
    const JB: u16 = 0x3300;
    const PKT: u16 = 0x3400;
    const NOW: u32 = 0x20000;
    const QUEUE0: u16 = E + 0x12;

    fn unit() -> *mut Epou {
        at(E)
    }

    /// Coder channel 1 runs, last sequence number 0x100, source 0x12345678;
    /// the unit plays DTMF of payload type 101.
    fn decoder() {
        host::poke(0x43e6, &[crate::rom::code_ptr!(cod_dec_tick_run) as u16, 0]);
        host::poke(0x43ed, &[DEC]);
        host::poke(DEC, &[JB]);
        host::poke(0xee9, &[NOW as u16, (NOW >> 16) as u16]);
        host::poke(0xef9, &[0x5678, 0x1234]);
        host::poke(0x42e5, &[0x100]);
        host::poke(TASK + 0x29, &[EVTX, E]);
        host::poke(EVTX + 0xe, &[0x4041]);
        host::poke(E + 0x26, &[PLAY_DTMF | 0x10]);
        host::poke(E + 0x35, &[101]);
    }

    /// An RTP packet with an event of the decoder's source, and the
    /// result of its receipt.
    fn rx(words: &[u16]) -> u16 {
        host::poke(PKT, &[0x500, words.len() as u16]);
        host::poke(PKT + 2, words);
        unsafe { epou_rx_event_packet(at(PKT), unit(), at(EVTX), 0, 1) }
    }

    /// Header of sequence number `seq` and timestamp `NOW + dt`.
    fn header(first: u16, seq: u16, dt: u16) -> [u16; 6] {
        [first, seq, 2, dt, 0x1234, 0x5678]
    }

    fn with(head: [u16; 6], tail: &[u16]) -> Vec<u16> {
        [&head[..], tail].concat()
    }

    fn entry(k: u16) -> Vec<u16> {
        host::peeks(QUEUE0 + 4 * k, 4)
    }

    #[test]
    fn rx_queues_an_event_and_its_end() {
        let _m = host::fresh();
        decoder();
        let dtmf5 = header(0x8065, 0x101, 0);
        assert_eq!(rx(&with(dtmf5, &[0x050a, 160])), QUEUED);
        assert_eq!(entry(0), [0, 2, 0x054a, 160 + 800]);
        assert_eq!(host::peeks(E + 8, 2), [4, 0]);
        assert_eq!(host::peeks(JB + 0x69, 2), [1, 0]);
        assert_eq!(host::peek(0x42e5), 0x101);
        assert_eq!(host::peek(E + 0xe), 1);
        // The end packet sets the duration.
        assert_eq!(rx(&with(dtmf5, &[0x058a, 400])), QUEUED);
        assert_eq!(entry(0), [0, 2, 0x054a, 400]);
        assert_eq!(entry(1)[2], 0);
    }

    #[test]
    fn rx_refuses_lengths_coder_channels_and_wrapped_extensions() {
        let _m = host::fresh();
        decoder();
        let dtmf5 = header(0x8065, 0x101, 0);
        assert_eq!(rx(&with(dtmf5, &[0x050a, 160, 0])), REJECTED);
        host::poke(PKT, &[0x500, 8]);
        let other = unsafe { epou_rx_event_packet(at(PKT), unit(), at(EVTX), 0, 4) };
        assert_eq!(other, REJECTED);
        let wrapped = header(0x9065, 0x101, 0);
        assert_eq!(rx(&with(wrapped, &[0xbede, 0x8000, 0x050a, 160])), REJECTED);
        assert_eq!(host::peek(E + 4), 3);
        assert_eq!(host::peek(0x6a7) & EPOU_ST, EPOU_ST);
        assert_eq!(entry(0)[2], 0);
    }

    #[test]
    fn rx_two_events_in_one_packet() {
        let _m = host::fresh();
        decoder();
        let words = with(header(0x8065, 0x101, 0), &[0x0589, 160, 0x060a, 160]);
        assert_eq!(rx(&words), QUEUED);
        assert_eq!(entry(0), [0, 2, 0x05c9, 160]);
        assert_eq!(entry(1), [161, 2, 0x064a, 960]);
        assert_eq!(host::peeks(PKT + 1, 11)[..], [&[10], &words[..]].concat());
    }

    #[test]
    fn rx_rejects_in_a_row_restart_the_decoder() {
        let _m = host::fresh();
        decoder();
        host::poke(E + 0x26, &[0x10]);
        // Neither played nor a trigger: dropped.
        assert_eq!(rx(&with(header(0x8065, 0x101, 0), &[0x050a, 160])), TAKEN);
        host::poke(E + 0x26, &[PLAY_DTMF | 0x10]);
        // The third resets the count with the play-out.
        for n in [1, 2, 0] {
            assert_eq!(
                rx(&with(header(0x8065, 0x133, 0), &[0x050a, 160])),
                REJECTED
            );
            assert_eq!(host::peek(E + 0xf), n);
        }
        assert_eq!(host::peek(0x42e3), 2);
        assert_eq!(host::peek(E + 7), 1);
    }

    #[test]
    fn rx_triggers_and_counts_phase_reversals() {
        let _m = host::fresh();
        decoder();
        host::poke(E + 0x26, &[0x10]);
        host::poke(E + 0x27, &[TRIG_ANS | TRIG_ANS << 1]);
        assert_eq!(rx(&with(header(0x8065, 0x101, 0), &[0x200a, 0])), QUEUED);
        assert_eq!(host::peek(E + 0x28), TRIG_ANS);
        assert_eq!(host::peek(0x6a7), EPOU_TRIG);
        assert_eq!(rx(&with(header(0x8065, 0x102, 8), &[0x210a, 0])), QUEUED);
        assert_eq!(host::peek(E + 0x28), 0x1000 | 6);
        assert_eq!(host::peek(E + 0x32), 0x21);
    }

    #[test]
    fn playout_arms_plays_and_ends_an_event() {
        let _m = host::fresh();
        decoder();
        host::poke(0x8093 + 10, &[0x1111, 0x2222]);
        host::poke(QUEUE0, &[0x0190, 2, 0x0549, 0x170]);
        host::poke(QUEUE0 + 4, &[0, 3, 0x0649, 100]);
        let step = || unsafe { epou_playout_step(unit(), at(0x3500), at(0x3501), 1) };
        host::poke(E + 0x11, &[IDLE]);
        step();
        assert_eq!(host::peeks(E + 0x10, 2), [0x190, ARMED]);
        host::poke(QUEUE0, &[0]);
        host::poke(E + 0x10, &[0]);
        step();
        assert_eq!(host::peeks(E + 0x10, 2), [0, PLAYING]);
        assert_eq!(host::peeks(E + 0x29, 1), [3]);
        assert_eq!(host::peeks(E + 0x2c, 2), [0x1111, 0x2222]);
        assert_eq!(host::peeks(E + 0xa, 4), [0, 2, HOLD as u16, 1]);
        host::poke(E + 0x10, &[0x16f]);
        step();
        assert_eq!(host::peeks(E + 0x10, 2), [0x180, ARMED]);
        assert_eq!(entry(0), [0, 3, 0x0649, 100]);
        assert_eq!(host::peeks(E + 0xc, 2), [HOLD as u16 - 1, 1]);
    }

    #[test]
    fn process_plays_nothing_for_a_coder_channel_past_four() {
        let _m = host::fresh();
        decoder();
        host::poke(E + 0x26, &[PLAY_DTMF | 0x50]);
        host::poke(E + 0x11, &[IDLE]);
        host::poke(QUEUE0, &[0, 2, 0x0549, 0x170]);
        host::poke(PKT, &[0x500, 8]);
        host::poke(PKT + 2, &with(header(0x8065, 0x101, 0), &[0x050a, 160]));
        unsafe { super::host::INBOX = PKT };
        let next = unsafe { epou_process(at(TASK), at(0x3500), at(0x3501), 0) };
        assert_eq!(next, epou_process as *const () as usize as u32);
        assert_eq!(host::peeks(E + 2, 3), [1, 0, 1]);
        assert_eq!(host::peek(E + 0x11), IDLE);
    }
}
