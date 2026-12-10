//! The coder channels' sample ticks: stage functions that the tick tasks
//! call once per sample in the periodic interrupt.  A stage returns the
//! code pointer of the stage for the next sample.

use core::ptr::copy_nonoverlapping;

use crate::data::{
    COD_DEC_RESTART_MASK, COD_TICK_COUNT, DBG_FLAGS, DecCtrl, RTP_TIMESTAMP, SIG_ARRAY,
};
use crate::jb::{JbState, jb_resync};
use crate::jb_play::cod_trace_send;
use crate::jb_put::{jb_put_packet, jb_put_packet_unsynced};
use crate::mem::{Ptr, at};
use crate::rom::{os_task_resume, os_task_state, pkt_in_flush_channel, pkt_in_peek_channel};
use crate::rtp::EncCtrl;

/// Bit 11: an encoder task did not finish a frame in time.
const SYS_ERROR_FLAGS: u16 = 0x06b0;
/// The packet at the head of the inbox.
const PKT_IN: u16 = 0x0f2e;
/// Words of the encoder's sample ring, from the second memory block, and
/// of the decoder's play-out ring.
const RING_WORDS: u16 = 250;
/// `os_task_state` of a task that waits to be resumed.
const TASK_WAITING: u16 = 4;

/// The encoder task's memory block, as far as the tick uses the block.
#[repr(C)]
pub struct EncTick {
    /// Ring position of the next sample in and of the next frame out.
    pub ring_in: Ptr<u16>,
    pub ring_out: Ptr<u16>,
    /// Samples counted toward the frame, two per second tick.
    pub count: u16,
    /// Samples in the ring that no frame took yet.
    pub pending: u16,
    /// Samples to wait for beyond a frame while the task is late.
    pub slack: u16,
    /// Nonzero while samples go into the ring.
    pub running: u16,
    _6: u16,
    /// 0 keeps the parameters below; another value takes them from the
    /// channel at each frame, and 2 flushes the channel's packets.
    pub state: u16,
    /// RTP timestamp of the frame's first sample.
    pub timestamp: crate::mem::U32,
    /// Copies of the encoder type, packet samples, frame samples, and
    /// option bits for the task.
    pub enc_type: u16,
    pub packet_samples: u16,
    pub frame_samples: u16,
    pub options: u16,
    /// The frame for the encoder task.
    pub frame: Ptr<u16>,
    /// Bits of the frame's codes, for the packetizer.
    pub frame_bits: u16,
    /// The encoder type of the last frame.
    pub last_type: u16,
    /// The first payload word of the last SID frame of G.723.1.
    pub sid_word: u16,
    /// Bit 1 asks the frame function to start the encoder afresh; see
    /// `MORE` and the bits that follow.
    pub flags: u16,
    /// Data address of the packet buffer: the payload starts at word 0xE,
    /// and the header ends in front of the payload.
    pub packet: u16,
    /// Where the packetizer's header starts.
    pub header: u16,
    /// Samples in the packet so far.
    pub packed_samples: u16,
    /// Where the next code goes: the word behind the packet buffer's 14
    /// header words in bits 15..4, and the bits of that word taken; the
    /// bits of the packet so far.
    pub bit_pos: u16,
    /// Bits of the packet that goes out.
    pub send_bits: u16,
    /// Samples of frames without bits; 720 send a packet.
    pub silence: u16,
}

const _: () =
    assert!(core::mem::offset_of!(EncTick, flags) == 2 * 0x12 && size_of::<EncTick>() == 2 * 0x19);

/// `EncTick::flags`: the packet waits for more frames.
pub const MORE: u16 = 1 << 0;
/// The encoder starts over at the next frame.
pub const RESTART: u16 = 1 << 1;
/// A SID frame goes out even when the noise did not change.
pub const SID_ALWAYS: u16 = 1 << 2;
/// No SID frame for this frame.
pub const NO_SID: u16 = 1 << 3;
/// The packet holds a SID frame.
pub const SID: u16 = 1 << 7;

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// A call of the stage at the 32-bit program address `stage`.
    #[link_name = "__carmel_call_tick_stage"]
    fn call_stage(stage: u32, arg: *mut u16, sample: *mut u16, sample_too: *mut u16) -> u32;
}

/// The stage that the host's tests run: the stage stays.
#[cfg(not(target_arch = "msp430"))]
unsafe fn call_stage(stage: u32, _arg: *mut u16, _sample: *mut u16, _too: *mut u16) -> u32 {
    stage
}

/// Copies `n` words of the ring at data address `base`, from address `from`
/// on, to `to`, and returns the address behind the last word.  Whole runs
/// of words compile to repeated moves.
unsafe fn ring_read(to: *mut u16, from: u16, base: u16, n: u16) -> u16 {
    unsafe {
        let left = base.wrapping_add(RING_WORDS).wrapping_sub(from);
        if n < left {
            copy_nonoverlapping(at::<u16>(from), to, usize::from(n));
            return from.wrapping_add(n);
        }
        copy_nonoverlapping(at::<u16>(from), to, usize::from(left));
        let rest = n - left;
        copy_nonoverlapping(
            at::<u16>(base),
            to.add(usize::from(left)),
            usize::from(rest),
        );
        base.wrapping_add(rest)
    }
}

/// Copies `n` words from `from` into the ring at data address `base`, from
/// address `to` on, and returns the address behind the last word.
unsafe fn ring_write(to: u16, base: u16, from: *const u16, n: u16) -> u16 {
    unsafe {
        let left = base.wrapping_add(RING_WORDS).wrapping_sub(to);
        if n < left {
            copy_nonoverlapping(from, at::<u16>(to), usize::from(n));
            return to.wrapping_add(n);
        }
        copy_nonoverlapping(from, at::<u16>(to), usize::from(left));
        let rest = n - left;
        copy_nonoverlapping(
            from.add(usize::from(left)),
            at::<u16>(base),
            usize::from(rest),
        );
        base.wrapping_add(rest)
    }
}

/// Runs the AGC stage `s`, which `stage` holds, on `sample`, keeps the
/// next stage, and returns the sample.  The bypass stage, which does no work and stays,
/// takes no call: a call and its return cost more than the test.
#[inline(always)]
unsafe fn agc_stage(stage: *mut crate::mem::U32, s: u32, arg: *mut u16, sample: *mut u16) -> u16 {
    unsafe {
        if s == crate::rom::stage_bypass() {
            return *sample;
        }
        let next = call_stage(s, arg, sample, sample);
        // Read before the store, which may alias the sample for the
        // compiler.
        let x = *sample;
        *stage = crate::mem::U32(next);
        x
    }
}

/// The data address behind `addr` in the ring at `base`.  In data
/// addresses, the wrap is a select of accumulators, not a branch.
fn ring_next(addr: u16, base: u16) -> u16 {
    let next = addr.wrapping_add(1);
    if next == base.wrapping_add(RING_WORDS) {
        base
    } else {
        next
    }
}

/// One sample of the encoder side.  The sum of the five
/// inputs from the signal array, saturated, goes to the channel's input
/// sample, through the AGC stage and the gain, and into the sample ring.
/// On every second tick the frame count moves by two samples; a full
/// frame goes from the ring to the encoder task's frame and resumes the
/// task, and a task still busy with the last frame is an overrun.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_enc_tick_run(enc: *mut EncCtrl) -> u32 {
    unsafe {
        let signals = SIG_ARRAY.cast::<i16>();
        let [i1, i2, i3, i4, i5] = (*enc).inputs;
        let signal = |i: u16| *signals.wrapping_add(i as usize) as i32;
        let sum = signal(i1) + signal(i2) + signal(i3) + signal(i4) + signal(i5);
        // Read before the AGC stage, which leaves both words alone, so that
        // the pointers stay in registers across the call.  The words hold
        // data addresses, which `Ptr` turns into pointers.
        let sample = (*enc).in_sample.get();
        let st = (*(&raw const (*enc).mem).cast::<Ptr<EncTick>>()).get();
        let (agc, arg) = ((*enc).agc_stage.0, (*enc).agc_arg.get().cast());
        *sample = sum.clamp(-0x8000, 0x7fff) as u16;
        let x = agc_stage(&raw mut (*enc).agc_stage, agc, arg, sample);
        // GAIN1 is 0x800 for 0 dB.
        let gained = (x as i16 as i32 * (*enc).gain as i16 as i32) >> 11;
        let out = gained.clamp(-0x8000, 0x7fff) as u16;
        // Read before the stores, which may alias them for the compiler,
        // which then waits behind each store.
        let (running, at_in, base) = ((*st).running, (*st).ring_in.word(), (*enc).res_mem[1]);
        let tick = *COD_TICK_COUNT;
        *sample = out;
        if running != 0 {
            *at::<u16>(at_in) = out;
            (*st).ring_in.set_word(ring_next(at_in, base));
        }
        (*st).pending = (*st).pending.wrapping_add(1);
        if tick & 1 == 0 {
            return self_stage();
        }
        frame_step(enc, st);
        self_stage()
    }
}

/// The stage itself, for the next sample.
fn self_stage() -> u32 {
    crate::rom::code_ptr!(cod_enc_tick_run)
}

/// The work of every second tick.
unsafe fn frame_step(enc: *mut EncCtrl, st: *mut EncTick) {
    unsafe {
        let count = (*st).count;
        if count < (*st).frame_samples {
            (*st).count = count.wrapping_add(2);
        }
        let flush = (*enc).channel | 0x400;
        if (*enc).saved_cmd[1] & 1 << 10 != 0 && (*st).state == 2 {
            pkt_in_flush_channel(flush);
        }
        let mut due = (*st).frame_samples;
        if (*st).slack != 0 {
            due = due.wrapping_sub(2);
        }
        if (*st).count < due {
            return;
        }
        if (*st).state == 2 {
            pkt_in_flush_channel(flush);
        }
        if (*st).pending < (*st).frame_samples {
            (*st).slack = 0;
            (*st).running = 1;
            return;
        }
        if os_task_state((*enc).task) == TASK_WAITING {
            // The task still works on the last frame.
            if (*st).count < (*st).frame_samples {
                return;
            }
            *at::<u16>(SYS_ERROR_FLAGS) |= 1 << 11;
            if (*st).slack < 8 {
                (*st).slack = (*st).slack.wrapping_add(2);
            } else {
                (*st).running = 0;
            }
            return;
        }
        (*st).running = 1;
        if (*st).count < (*st).frame_samples {
            (*st).slack = ((*st).slack.wrapping_sub(2) as i16).max(0) as u16;
        }
        if (*st).state != 0 {
            (*st).enc_type = (*enc).enc_type;
            (*st).packet_samples = (*enc).packet_samples;
            (*st).options = (*enc).options;
            (*st).count = (*enc).frame_samples;
            (*st).frame_samples = (*enc).frame_samples;
            if (*st).pending < (*st).frame_samples {
                (*st).slack = 0;
                return;
            }
        }
        let ts = (*RTP_TIMESTAMP).0;
        (*st).timestamp = crate::mem::U32(ts.wrapping_sub((*st).pending as i16 as i32 as u32));
        let words = (((*st).frame_samples as i16 >> 1) as u16).wrapping_mul(2);
        let out = ring_read(
            (*st).frame.get(),
            (*st).ring_out.word(),
            (*enc).res_mem[1],
            words,
        );
        (*st).ring_out.set_word(out);
        (*st).pending = (*st).pending.wrapping_sub((*st).frame_samples);
        (*st).count = 0;
        os_task_resume((*enc).task);
    }
}

/// The data address in front of `addr` in the ring at `base`.
fn ring_prev(addr: u16, base: u16) -> u16 {
    if addr == base {
        base.wrapping_add(RING_WORDS - 1)
    } else {
        addr.wrapping_sub(1)
    }
}

/// One sample of the decoder side.  The tick takes a
/// packet of the channel from the inbox into the jitter buffer, hands the
/// decoder task's frame to the play-out ring at the end of a frame and
/// resumes the task, and plays a sample of the ring through the high-pass
/// filter, the AGC stage, and the gain to the channel's output.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_dec_tick_run(dec: *mut DecCtrl) -> u32 {
    unsafe {
        let jb = (*dec).jb.get();
        let bit = 1 << (*dec).channel;
        if *COD_DEC_RESTART_MASK & bit != 0 {
            *COD_DEC_RESTART_MASK &= !bit;
            jb_resync(dec);
        }
        // The reads go first: the stores may alias them for the compiler,
        // which then waits a word behind each store.
        let mut state = (*jb).sync_state;
        let ts = (*dec).dec_ts.get();
        (*jb).play_wait = (*jb).play_wait.wrapping_sub(1);
        (*ts).0 = (*ts).0.wrapping_add(1);
        if state == 1 {
            let wait = (*jb).start_wait;
            (*jb).start_wait = wait.wrapping_sub(1);
            if wait < 2 {
                // The reference packet plays.
                let read = (*jb).descs.get().add(usize::from((*jb).ref_seq & 0x1f));
                (*jb).read.set(read);
                state = 2;
                (*jb).sync_state = 2;
                (*jb).last_kind = ((*read).kind as i16 >> 8) as u16;
                if os_task_state((*dec).task) != TASK_WAITING && (*jb).play_len == 0xffff {
                    (*jb).play_len = 0;
                }
            }
        }
        if pkt_in_peek_channel(0x400 | (*dec).channel) as i16 >= 0 {
            (*jb).packet.set(at(PKT_IN));
            if *DBG_FLAGS & 1 << 7 != 0 {
                cod_trace_send(0, core::ptr::null_mut(), jb.cast(), dec.cast());
            }
            match state {
                0 => {
                    (*jb).start_wait = (*dec).jb_initial_size;
                    (*jb).play_wait = (*dec).jb_initial_size;
                    if jb_put_packet_unsynced(dec) == 1 {
                        (*jb).sync_state = 1;
                    }
                }
                1 => {
                    jb_put_packet_unsynced(dec);
                }
                _ => jb_put_packet(dec),
            }
        }
        frame_end(dec, jb);
        play(dec, jb);
        crate::rom::code_ptr!(cod_dec_tick_run)
    }
}

/// At the end of a frame, the decoder task's next frame goes to the ring
/// and the task decodes the one after; a task still busy is an overrun.
unsafe fn frame_end(dec: *mut DecCtrl, jb: *mut JbState) {
    unsafe {
        let len = (*jb).play_len;
        let mut pos = (*jb).play_pos;
        // len + 4 > pos without a wrap.
        if pos.saturating_sub(3) <= len {
            pos = pos.wrapping_add(1);
        }
        (*jb).play_pos = pos;
        let end = match (*jb).lead < 4 {
            true => len.wrapping_sub(4),
            false => len,
        };
        if pos < end {
            return;
        }
        if os_task_state((*dec).task) == TASK_WAITING {
            if len < pos {
                *at::<u16>(SYS_ERROR_FLAGS) |= 1 << 11;
            }
            (*jb).lead = 4;
            (*jb).play_pos = len.wrapping_sub(4);
            return;
        }
        (*jb).lead = (*jb).ring_fill.wrapping_sub(1);
        let n = (*jb).frame_ready;
        if n != 0 {
            let from = (*jb).frame.get().cast::<u16>().add(0x2c);
            let to = ring_write((*jb).ring_write.word(), (*jb).ring.word(), from, n);
            (*jb).ring_fill = (*jb).ring_fill.wrapping_add(n);
            (*jb).ring_write.set_word(to);
        }
        (*jb).frame_ready = 0;
        (*jb).play_pos = 0;
        (*jb).play_len = 0xffff;
        if (*jb).sync_state == 2 {
            os_task_resume((*dec).task);
        } else {
            (*jb).lead = 4;
        }
    }
}

/// The sample before the ring's read position, which moves on while the
/// ring has more; with HP set, minus the correction that follows the
/// signal's mean, in steps of 1/64 that round alternately down and up.
unsafe fn play(dec: *mut DecCtrl, jb: *mut JbState) {
    unsafe {
        // Read before the stores, which may alias them for the compiler.
        let (agc, arg) = ((*dec).agc_stage.0, (*dec).agc_arg.get().cast());
        let base = (*jb).ring.word();
        let read = (*jb).ring_read.word();
        let raw = *at::<u16>(ring_prev(read, base)) as i16;
        let fill = (*jb).ring_fill as i16 as i32 - 1;
        (*jb).ring_read.set_word(if fill > 0 {
            ring_next(read, base)
        } else {
            read
        });
        (*jb).ring_fill = fill.max(1) as u16;
        if (*dec).cmd_word1 & 0x8000 != 0 {
            let hp = i32::from((*jb).hp as i16);
            let x = i32::from(raw) + hp;
            (*jb).sample = x.clamp(-0x8000, 0x7fff) as u16;
            // -x >> 6 on even ticks and -(x >> 6) on odd ones.
            let round = if *COD_TICK_COUNT & 1 == 0 { 63 } else { 0 };
            let step = -((x + round) >> 6);
            (*jb).hp = (hp + step).clamp(-0x8000, 0x7fff) as u16;
        } else {
            (*jb).sample = raw as u16;
            (*jb).hp = 0;
        }
        let sample = &raw mut (*jb).sample;
        let x = agc_stage(&raw mut (*dec).agc_stage, agc, arg, sample);
        // GAIN2 is 0x800 for 0 dB.
        let gained = (i32::from(x as i16) * i32::from((*dec).gain as i16)) >> 11;
        let out = gained.clamp(-0x8000, 0x7fff) as u16;
        *(*dec).out_sample.get() = out;
        (*jb).sample = out;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::COD_ENC_CTRL;
    use crate::mem::host;
    use crate::rom::host::{Call, TASK_STATE, take};

    const ENC: u16 = 0x43f1;
    const MEM: u16 = 0x5000;
    const RING: u16 = 0x5100;
    const FRAME: u16 = 0x5300;

    /// Channel 0 with inputs 0 to 4 and a gain of 0 dB, its task 9, a
    /// ring whose next frame of 8 samples wraps, and an odd tick.
    fn setup() -> *mut EncCtrl {
        host::poke(ENC, &[MEM, 0, RING]);
        host::poke(ENC + 0xb, &[0x4591, 9, 0, 1, 2, 3, 4, 0, 8, 8, 1, 0x800]);
        host::poke(0xa020, &[100, 200, 300, 400, 500]);
        host::poke(MEM, &[RING + 3, RING + 246, 6, 8, 0, 1, 0, 0]);
        host::poke(MEM + 0xc, &[8, 0, FRAME]);
        for i in 0..RING_WORDS {
            host::poke(RING + i, &[i]);
        }
        host::poke(crate::mem::addr(COD_TICK_COUNT), &[1]);
        take();
        unsafe { (&raw mut (*COD_ENC_CTRL)[0]).cast() }
    }

    #[test]
    fn a_full_frame_goes_to_the_task() {
        let _mem = host::fresh();
        let enc = setup();
        unsafe { TASK_STATE = 2 };
        unsafe { cod_enc_tick_run(enc) };
        assert_eq!(host::peek(0x4591), 1500);
        assert_eq!(host::peek(RING + 3), 1500);
        assert_eq!(
            host::peeks(FRAME, 9),
            [246, 247, 248, 249, 0, 1, 2, 1500, 0]
        );
        // Both ring positions at 4, the count at 0, one sample left.
        assert_eq!(host::peeks(MEM, 4), [RING + 4, RING + 4, 0, 1]);
        assert_eq!(take(), [Call::Resume(9)]);
    }

    #[test]
    fn a_busy_task_is_an_overrun() {
        let _mem = host::fresh();
        let enc = setup();
        unsafe { TASK_STATE = TASK_WAITING };
        unsafe { cod_enc_tick_run(enc) };
        assert_eq!(host::peek(SYS_ERROR_FLAGS), 0x800);
        assert_eq!(host::peeks(MEM + 2, 4), [8, 9, 2, 1]);
        assert_eq!(take(), []);
    }

    const DEC: u16 = 0x4491;
    const JB: u16 = 0x5400;
    const DEC_RING: u16 = 0x5500;
    const DEC_FRAME: u16 = 0x5700;
    const TS: u16 = 0x5800;
    const OUT: u16 = 0x5801;

    /// Channel 0 with task 7, a gain of 0 dB, and HP set; the buffer plays
    /// the last sample of a frame, with no packet in the inbox and the
    /// task's next frame of three samples, which wraps the ring.
    fn dec_setup() -> *mut DecCtrl {
        host::poke(DEC, &[JB]);
        host::poke(DEC + 7, &[0x8000]);
        host::poke(DEC + 0x11, &[OUT, 0, 0, 0x800, TS, 7]);
        host::poke(
            JB,
            &[9, 10, 4, 2, 0, 0, DEC_RING, DEC_RING + 5, DEC_RING + 249],
        );
        host::poke(JB + 0x11, &[DEC_FRAME]);
        host::poke(JB + 0x1c, &[2]);
        host::poke(JB + 0x22, &[3]);
        host::poke(DEC_FRAME + 0x2c, &[100, 200, 300]);
        host::poke(DEC_RING + 4, &[40]);
        host::poke(crate::mem::addr(COD_TICK_COUNT), &[1]);
        take();
        unsafe { (&raw mut (*crate::data::COD_DEC_CTRL)[0]).cast() }
    }

    #[test]
    fn a_frame_end_fills_the_ring_and_resumes_the_task() {
        let _mem = host::fresh();
        let dec = dec_setup();
        unsafe { TASK_STATE = 2 };
        unsafe { cod_dec_tick_run(dec) };
        assert_eq!(host::peek(DEC_RING + 249), 100);
        assert_eq!(host::peeks(DEC_RING, 2), [200, 300]);
        // The frame's three samples in the ring, one played; HP subtracts
        // nothing from 40 yet.
        assert_eq!(
            host::peeks(JB, 9),
            [0, 0xffff, 1, 4, 0, 40, DEC_RING, DEC_RING + 6, DEC_RING + 2]
        );
        assert_eq!((host::peek(OUT), host::peek(TS)), (40, 1));
        assert_eq!(take(), [Call::Resume(7)]);
    }

    #[test]
    fn a_late_decoder_task_is_an_overrun() {
        let _mem = host::fresh();
        let dec = dec_setup();
        unsafe { TASK_STATE = TASK_WAITING };
        host::poke(JB, &[11]);
        unsafe { cod_dec_tick_run(dec) };
        assert_eq!(host::peek(SYS_ERROR_FLAGS), 0x800);
        assert_eq!(host::peeks(JB, 3), [6, 10, 4]);
        assert_eq!(take(), []);
    }
}
