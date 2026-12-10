//! The coder tasks: the two tick tasks, which run in the periodic
//! interrupt and call each channel's tick function, the start states of
//! those tick functions, and the encoder and decoder tasks of a channel.
//!
//! An encoder or decoder task runs on the channel's task stack from the
//! table at 0xB4D6.  Each activation starts at the task's entry with the
//! control block in `r0`, and ends when the task suspends itself; the
//! kernel then switches to the next task, and the next resume starts at
//! the entry again.

use crate::cod::TickTcb;
use crate::data::{
    CHANNELS, COD_DEC_RESTART_MASK, COD_TICK_COUNT, DBG_FLAGS, DecCtrl, EVTX_VOICE_MUTE,
    JB_TRACE_RESYNC_MASK, RTP_RX_SSRC, RTP_TIMESTAMP, SYS_FLAGS0,
};
use crate::jb::{JbState, jb_reset};
use crate::jb_play::jb_playout_tick;
use crate::mem::{Ptr, U32, at};
use crate::rom::{code_ptr, os_task_resume, os_task_set_entry};
use crate::rtp::{EncCtrl, rtp_tx_packetize_frame};
use crate::tick::EncTick;

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (H) ROM 0xA654 on the running task: the kernel switches to the
    /// next task, and the call does not return.
    #[allow(clashing_extern_declarations)]
    #[link_name = "os_task_suspend"]
    fn suspend_self(task: u16) -> !;
    /// A tick function of a channel, which returns the next one.
    #[link_name = "__carmel_call_coder_tick"]
    fn call_tick(tick: u32, obj: *mut u16) -> u32;
    /// A function of the encoder table at 0x431D; `bindings.toml` has the
    /// registers.
    #[link_name = "__carmel_call_enc_frame"]
    fn call_enc_frame(code: u32, enc: *mut EncCtrl, enc_too: *mut EncCtrl, st: *mut EncTick);
    /// A function of the decoder table at 0x433D; `bindings.toml` has the
    /// registers.
    #[link_name = "__carmel_call_dec_frame"]
    fn call_dec_frame(
        code: u32,
        ctx: *mut DecCtrl,
        ctx_too: *mut DecCtrl,
        jb: *mut JbState,
        frame: *mut u16,
    );
    /// Clears the trace cells at 0xC4FA to 0xC518.
    fn cod_trace_clear_alt();
}

#[cfg(not(target_arch = "msp430"))]
use host::*;

/// Models of the calls, for tests.
#[cfg(not(target_arch = "msp430"))]
pub mod host {
    use super::*;

    pub unsafe fn suspend_self(task: u16) -> ! {
        panic!("task {task} suspends itself")
    }
    pub unsafe fn call_tick(tick: u32, _obj: *mut u16) -> u32 {
        tick + 1
    }
    pub unsafe fn call_enc_frame(_: u32, _: *mut EncCtrl, _: *mut EncCtrl, _: *mut EncTick) {}
    pub unsafe fn call_dec_frame(
        _: u32,
        _: *mut DecCtrl,
        _: *mut DecCtrl,
        _: *mut JbState,
        _: *mut u16,
    ) {
    }
    pub unsafe fn cod_trace_clear_alt() {}
}

/// Frame functions per coder: code pointers of two words, indexed by the
/// coder without bit 0.
const ENC_FRAME_TBL: u16 = 0x431d;
const DEC_FRAME_TBL: u16 = 0x433d;

/// The first run of the encoder tick task; the task's next
/// runs go to `cod_enc_tick_task`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_enc_tick_task_entry(tcb: *mut TickTcb) {
    unsafe { os_task_set_entry((*tcb).task, code_ptr!(cod_enc_tick_task)) }
}

/// As `cod_enc_tick_task_entry` for the decoder tick task.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_dec_tick_task_entry(tcb: *mut TickTcb) {
    unsafe { os_task_set_entry((*tcb).task, code_ptr!(cod_dec_tick_task)) }
}

/// Each channel's tick function, which returns the channel's next one.
unsafe fn run_ticks(tcb: *mut TickTcb) {
    unsafe {
        let tick = (&raw mut (*tcb).tick_fn).cast::<U32>();
        let obj = (&raw const (*tcb).obj).cast::<Ptr<u16>>();
        // Unrolled: a loop takes twice the time of the calls' own words.
        let run = |ch: usize| {
            let tick = tick.add(ch);
            (*tick).0 = call_tick((*tick).0, (*obj.add(ch)).get());
        };
        const { assert!(CHANNELS == 4) };
        run(0);
        run(1);
        run(2);
        run(3);
    }
}

/// The encoder tick task, once per sample: the RTP
/// timestamp and the tick count go up, and the channels tick.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_enc_tick_task(tcb: *mut TickTcb) {
    unsafe {
        (*RTP_TIMESTAMP).0 = (*RTP_TIMESTAMP).0.wrapping_add(1);
        *COD_TICK_COUNT = (*COD_TICK_COUNT).wrapping_add(1);
        run_ticks(tcb);
    }
}

/// The decoder tick task, once per sample.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_dec_tick_task(tcb: *mut TickTcb) {
    unsafe { run_ticks(tcb) }
}

/// The encoder's tick function until the channel starts, on
/// a tick of the channel's parity, or at once with bit 14 of
/// `SYS_FLAGS0`.  The start sets the sample ring and the parameters of
/// the encoder task, lets the channel send voice packets, and resumes the
/// task.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_enc_tick_start(enc: *mut EncCtrl) -> u32 {
    unsafe {
        if *SYS_FLAGS0 & 1 << 14 == 0 && (*COD_TICK_COUNT ^ (*enc).channel) & 1 != 0 {
            return code_ptr!(cod_enc_tick_start);
        }
        let st = at::<EncTick>((*enc).mem);
        let w = st.cast::<u16>();
        let ring = (*enc).res_mem[1];
        *w.add(1) = ring;
        *w = ring;
        *w.add(0xe) = ring.wrapping_add(0xfa);
        *w.add(7) = 1;
        *w.add(2) = 0;
        *w.add(3) = 0;
        *w.add(4) = 0;
        *w.add(5) = 1;
        *w.add(0xa) = (*enc).enc_type;
        *w.add(0xb) = (*enc).packet_samples;
        *w.add(0xc) = (*enc).frame_samples;
        *w.add(0xd) = (*enc).options;
        *EVTX_VOICE_MUTE
            .cast::<u16>()
            .wrapping_add((*enc).channel as usize) = 0;
        os_task_resume((*enc).task);
        code_ptr!(cod_enc_tick_run)
    }
}

/// The decoder's tick function until the channel starts:
/// the start values of the jitter buffer state, of the play-out ring in
/// the second memory block, and of the channel's received SSRC and
/// resync bits, then `jb_reset` and the resume of the decoder task.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_dec_tick_start(ctx: *mut DecCtrl) -> u32 {
    unsafe {
        let jb = (*ctx).jb.get().cast::<u16>();
        let ring = (*ctx).mem2;
        *jb.add(6) = ring;
        *jb.add(7) = ring;
        *jb.add(8) = ring;
        *at::<u16>(ring.wrapping_add(0xf9)) = 0;
        (*ctx).rx_unsynced = 1;
        *jb = 0;
        *jb.add(1) = 0xffff;
        *jb.add(2) = 4;
        *jb.add(3) = 1;
        *jb.add(0x1c) = 0;
        *jb.add(0x1e) = 0;
        for i in 0x40..0x46 {
            *jb.add(i) = 0;
        }
        (*ctx).frame_samples = 0x14;
        let zero = |i: usize| *jb.add(i) = 0;
        zero(0x69);
        zero(0x6a);
        zero(0x60);
        zero(0x61);
        zero(4);
        zero(5);
        zero(0x46);
        zero(0x48);
        zero(0x2c);
        *jb.add(0x3d) = 1;
        *jb.add(0x14) = 1;
        *jb.add(0x47) = 0xffff;
        *jb.add(0x49) = 0xffff;
        for i in 0x4a..0x5a {
            *jb.add(i) = 0;
        }
        let descs = ring.wrapping_add(0xfa);
        *jb.add(0xa) = descs;
        *jb.add(0xd) = descs.wrapping_add(0xa0);
        *jb.add(0x11) = descs.wrapping_add(0xa0 + 0x26);
        let ch = (*ctx).channel;
        *RTP_RX_SSRC.cast::<U32>().wrapping_add(ch as usize) = U32(0);
        let bit = 1u16.wrapping_shl(ch as u32);
        *JB_TRACE_RESYNC_MASK &= !bit;
        *COD_DEC_RESTART_MASK &= !bit;
        jb_reset(ctx);
        os_task_resume((*ctx).task);
        if *DBG_FLAGS & 1 << 7 != 0 {
            cod_trace_clear_alt();
        }
        if *DBG_FLAGS & 1 << 9 != 0 {
            cod_trace_clear_alt();
        }
        if *SYS_FLAGS0 & 1 << 13 != 0 {
            // One word per channel, 0xC11 apart.
            let mut addr: u16 = 0xc07a;
            for _ in 0..CHANNELS {
                *at::<u16>(addr) = 0x8000;
                addr = addr.wrapping_add(0xc11);
            }
        }
        code_ptr!(cod_dec_tick_run)
    }
}

/// The first run of the encoder task: clears the counters
/// of the channel and of the packetizer, takes the start sequence number,
/// and suspends with `cod_enc_task_loop` as the entry.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_enc_task_entry(enc: *mut EncCtrl) -> ! {
    unsafe {
        let w = at::<u16>((*enc).mem);
        (*enc).packets_sent = U32(0);
        (*enc).octets_sent = U32(0);
        *w.add(0xf) = 0;
        *w.add(0x10) = 0;
        *w.add(0x11) = 0;
        *w.add(0x15) = 0;
        *w.add(0x16) = 0;
        *w.add(0x17) = 0;
        *w.add(0x12) = 7;
        (*enc).seq = (*enc).seq_start;
        os_task_set_entry((*enc).task, code_ptr!(cod_enc_task_loop));
        suspend_self((*enc).task)
    }
}

/// The encoder table's function for a coder without an
/// encoder: no packet, and the task suspends.  `bindings.toml` has the
/// registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_enc_unsupported_and_task_loop(
    enc: *mut EncCtrl,
    st: *mut EncTick,
) -> ! {
    unsafe {
        (*st).state = 1;
        suspend_self((*enc).task)
    }
}

/// One run of the encoder task: the frame through the
/// coder's function of the table at 0x431D, then the packetizer, again
/// while the packetizer asks for it.  Option bit 3 skips the coder.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_enc_task_loop(enc: *mut EncCtrl) -> ! {
    unsafe {
        let st = at::<EncTick>((*enc).mem);
        let w = st.cast::<u16>();
        if (*st).packet_samples != 0 {
            if (*st).options & 1 << 3 != 0 {
                *w.add(0x10) = 0;
            } else {
                let entry = at::<U32>(ENC_FRAME_TBL.wrapping_add((*st).enc_type & !1));
                call_enc_frame((*entry).0, enc, enc, st);
                *w.add(0x10) = (*st).enc_type;
            }
            loop {
                rtp_tx_packetize_frame(enc);
                if (*st).flags & 1 << 6 == 0 {
                    break;
                }
            }
        }
        suspend_self((*enc).task)
    }
}

/// The first run of the decoder task: clears the play-out
/// counts and the frame's coder, `jb_reset`, and suspends with
/// `cod_dec_task_loop` as the entry.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_dec_task(ctx: *mut DecCtrl) -> ! {
    unsafe {
        let jb = (*ctx).jb.get().cast::<u16>();
        let frame = at::<u16>(*jb.add(0x11));
        *jb.add(0x22) = 0;
        *jb.add(0x2a) = 0;
        *jb.add(0xc) = 0;
        *jb.add(0x12) = 0;
        *jb.add(0x13) = 0;
        *frame.add(3) = 0;
        jb_reset(ctx);
        os_task_set_entry((*ctx).task, code_ptr!(cod_dec_task_loop));
        suspend_self((*ctx).task)
    }
}

/// One run of the decoder task: the play-out of the jitter
/// buffer, then the frame through the coder's function of the table at
/// 0x433D; the frame's kind sets word 0x13 of the jitter buffer state.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_dec_task_loop(ctx: *mut DecCtrl) -> ! {
    unsafe {
        let jbs = (*ctx).jb.get();
        let jb = jbs.cast::<u16>();
        let frame = at::<u16>(*jb.add(0x11));
        jb_playout_tick(ctx);
        let entry = at::<U32>(DEC_FRAME_TBL.wrapping_add(*frame.add(2) & !1));
        call_dec_frame((*entry).0, ctx, ctx, jbs, frame);
        *jb.add(0x22) = *frame;
        let kind = *frame.add(1);
        if kind <= 2 {
            *jb.add(0x13) = (kind == 0) as u16;
        }
        *frame.add(3) = *frame.add(2);
        suspend_self((*ctx).task)
    }
}
