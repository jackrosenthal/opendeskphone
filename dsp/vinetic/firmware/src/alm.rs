//! Line DC control of the analog line module: the operating mode state
//! machine of each line, run from the periodic interrupt.
//!
//! ROM 0xF1EE reads the SLIC status into `LINE_BITS`, calls
//! `alm_dc_poll_channels`, and writes `CTRL_WORDS` and `RING_IO` to the
//! SLIC.  The functions here touch data memory only.

use crate::mem::{U32, at};

/// Operating modes, `OP_MODE` of the driver's `CMD_OpMode`.
pub const MODE_PDH: u16 = 0;
pub const MODE_ONHOOK: u16 = 1;
pub const MODE_ACT: u16 = 2;
pub const MODE_RING: u16 = 3;
pub const MODE_GR909: u16 = 4;
/// A line through a DAA: the DC control neither rings nor reports the
/// hook.
pub const MODE_FXO: u16 = 5;
/// `DcConfig::mode` after the ring state took a ring request.
pub const MODE_RING_TAKEN: u16 = 6;

/// Sub-states of the ring mode.
pub const SUB_BURST: u16 = 9;
pub const SUB_BURST_END: u16 = 0xa;
pub const SUB_PAUSE: u16 = 0xb;
pub const SUB_WAIT: u16 = 0xc;
pub const SUB_RING_START: u16 = 0xd;

/// Configuration of a line at 0xB54C, from the host commands.  Unnamed
/// words have no reader in this module.
#[repr(C)]
pub struct DcConfig {
    /// Ticks in sub-state 4 after the change to the active mode.
    pub act_delay: u16,
    /// 0 selects line bit 1 as the hook bit in the on-hook mode.
    pub slic_sel: u16,
    /// Ticks in sub-state 1 after the change to the on-hook mode.
    pub onhook_delay: u16,
    /// Ticks that line bit 0 must hold.
    pub bit0_dup: u16,
    /// Requested polarity, `REV_POL`.
    pub rev_pol: u16,
    pub howler: u16,
    /// Requested operating mode.
    pub mode: u16,
    pub ring_f: u16,
    pub w8: [u16; 3],
    /// Ticks to settle before a ring burst, less 0x28 or 0x50.
    pub ring_settle: u16,
    pub wc: [u16; 3],
    /// Ring periods after the first burst and after the caller ID.
    pub cid_start_delay: u16,
    pub cid_end_delay: u16,
    /// Ring periods of burst 1, pause 1, ..., pause 4; 0 ends the list.
    pub cadence: [u16; 8],
    pub w19: [u16; 0x22],
    /// Not 0: the control words come from `held`.
    pub hold: u16,
    /// Control words 3, 2, 0, and 1.
    pub held: [u16; 4],
}

/// State of a line at 0xB5CC.
#[repr(C)]
pub struct DcState {
    /// Operating mode in effect.
    pub mode: u16,
    pub sub: u16,
    /// Sub-state after `SUB_WAIT`.
    pub sub_next: u16,
    pub timer: u16,
    pub w4: u16,
    /// 1 off-hook, 0 on-hook, as reported in the status word.
    pub hook: u16,
    pub cadence_idx: u16,
    /// Polarity in effect.
    pub pol: u16,
    /// Ring periods left of the burst or pause.
    pub cadence_timer: u16,
    /// Set by the ring generator: ring trip, the phase wrapped, and the
    /// phase is in the second half.
    pub trip: u16,
    pub wrapped: u16,
    pub second_half: u16,
    pub wc: u16,
    /// The burst is in its first ring period.
    pub first_period: u16,
    pub cid_timer: u16,
    /// 0 while the caller ID phase of the first pause runs, 0xFFFF after.
    pub cid_phase: u16,
    pub cid_pending: u16,
    /// Bit 1 of control word 3.
    pub cid_active: u16,
    pub in_bit0: u16,
    pub w13: u16,
    pub phase: u16,
    pub w15: u16,
    /// Hook bit of the line bits for the mode.
    pub hook_raw: u16,
    pub w17: u16,
    pub bit0_timer: u16,
    pub bit0_last: u16,
    /// Sum of the line current of a ring period.
    pub trip_sum: U32,
    pub w1c: [u16; 4],
    pub ctrl1_or: [u16; 2],
    pub w22: [u16; 0x10],
    pub ctrl1_bit3: u16,
    pub w33: [u16; 8],
    /// Table word 4 of the sub-state, bits 15..12 of control word 1.
    pub ctrl1_top: u16,
    pub top_hold: u16,
    /// The ring generator's offset, and the step per tick near the end of
    /// a burst.
    pub ramp_step: u16,
    pub ramp: u16,
    pub w3f: [u16; 0x27],
}

pub(crate) const CONFIG: *mut DcConfig = at(0xb54c);
pub(crate) const STATE: *mut DcState = at(0xb5cc);
/// Per line, written by ROM 0xF1C8: bit 0 and bit 1 feed the state.
const LINE_IN: *mut u16 = at(0xb54a);
/// Per line: ring generator sample for the SLIC, and the measured sample.
const RING_IO: *mut [u16; 2] = at(0xb698);
/// Per line, read by the ROM for the status registers.
const LINE_STATUS: *mut u16 = at(0xb6a1);
/// Per line, the four control words that ROM 0xF1EE writes to the SLIC.
const CTRL_WORDS: *mut [u16; 4] = at(0xb6af);
/// Per line, the SLIC status that ROM 0xF1EE read.
const LINE_BITS: *mut u16 = at(0xb6b7);
/// Per sub-state: control words 0 to 3 and `DcState::ctrl1_top`.
const SUB_TABLE: *const u16 = at(0x6e08);

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (H) ROM 0xF41C through the pointer at 0x22C: one tick of the ring
    /// generator.  The result is the sample, 0 with `on` other than 1.
    fn alm_dc_hook_22c(ch: u16, on: u16) -> u16;
    fn alm_dc_state0_step(ch: u16);
    fn alm_dc_state1_step(ch: u16);
    fn alm_dc_state2_step(ch: u16);
    fn alm_dc_state4_step(ch: u16);
    fn alm_dc_state5_step(ch: u16);
}

#[cfg(not(target_arch = "msp430"))]
use host::{
    alm_dc_hook_22c, alm_dc_state0_step, alm_dc_state1_step, alm_dc_state2_step,
    alm_dc_state4_step, alm_dc_state5_step,
};

unsafe fn cadence(cfg: *const DcConfig, idx: u16) -> u16 {
    unsafe {
        (&raw const (*cfg).cadence)
            .cast::<u16>()
            .wrapping_add(idx as usize)
            .read()
    }
}

unsafe fn to_onhook(st: *mut DcState, cfg: *const DcConfig) {
    unsafe {
        (*st).mode = MODE_ONHOOK;
        (*st).sub = 1;
        (*st).timer = (*cfg).onhook_delay;
    }
}

unsafe fn to_active(st: *mut DcState, cfg: *const DcConfig) {
    unsafe {
        (*st).mode = MODE_ACT;
        (*st).sub = 4;
        (*st).timer = (*cfg).act_delay;
    }
}

unsafe fn ring_trip(st: *mut DcState, cfg: *const DcConfig) {
    unsafe {
        (*st).sub = SUB_RING_START;
        (*st).timer = (*cfg).ring_settle.wrapping_add(0x28);
    }
}

unsafe fn restart_burst(st: *mut DcState) {
    unsafe {
        (*st).first_period = 1;
        (*st).phase = 0;
        (*st).trip_sum = U32(0);
    }
}

/// A wrap of the phase ends a ring period and takes a polarity request.
unsafe fn count_period(st: *mut DcState, cfg: *const DcConfig) {
    unsafe {
        (*st).cadence_timer = (*st).cadence_timer.wrapping_sub(1);
    }
    unsafe { take_polarity(st, cfg) }
}

unsafe fn take_polarity(st: *mut DcState, cfg: *const DcConfig) {
    unsafe {
        if (*cfg).rev_pol != (*st).pol {
            (*st).pol = (*cfg).rev_pol;
            (*st).phase = 0x8000;
        }
    }
}

/// Step to the next cadence entry, and to entry 0 at the end of the list.
unsafe fn next_cadence(st: *mut DcState, cfg: *const DcConfig) -> bool {
    unsafe {
        (*st).cadence_idx = (*st).cadence_idx.wrapping_add(1) & 7;
        if cadence(cfg, (*st).cadence_idx) == 0 {
            (*st).cadence_idx = 0;
            return false;
        }
        true
    }
}

unsafe fn load_cadence_timer(st: *mut DcState, cfg: *const DcConfig) {
    unsafe { (*st).cadence_timer = cadence(cfg, (*st).cadence_idx) }
}

unsafe fn burst(ch: u16, st: *mut DcState, cfg: *mut DcConfig) {
    unsafe {
        if (*cfg).mode == (*st).mode {
            (*cfg).mode = MODE_RING_TAKEN;
        }
        (*RING_IO.add(ch as usize))[0] = alm_dc_hook_22c(ch, 1);
        (*st).cid_active = 0;
        if ((*st).cadence_timer as i16) < 4
            && (cadence(cfg, (*st).cadence_idx.wrapping_add(1)) as i16) > 0
        {
            (*st).ramp = (*st).ramp.wrapping_add((*st).ramp_step);
        }
        if (*st).first_period == 0 && (*st).trip == 1 {
            return ring_trip(st, cfg);
        }
        if (*st).wrapped == 1 {
            (*st).cadence_timer = (*st).cadence_timer.wrapping_sub(1);
            (*st).first_period = 0;
            take_polarity(st, cfg);
        }
        if ((*st).wrapped == 1 || (*st).second_half == 1)
            && ((*cfg).mode == MODE_ONHOOK || (*cfg).mode == MODE_ACT)
        {
            (*st).sub = SUB_BURST_END;
        }
        if ((*st).cadence_timer as i16) > 0 {
            return;
        }
        if next_cadence(st, cfg) {
            if ((*st).cid_phase as i16) >= 0 {
                (*st).cid_phase = (*st).cid_phase.wrapping_sub(1);
                (*st).cid_timer = (*cfg).cid_start_delay;
            }
            (*st).sub = SUB_PAUSE;
            (*st).timer = (*cfg).ring_settle.wrapping_add(0x50);
            (*st).first_period = 1;
            (*st).ramp = 0;
        }
        load_cadence_timer(st, cfg);
    }
}

unsafe fn burst_end(ch: u16, st: *mut DcState, cfg: *mut DcConfig) {
    unsafe {
        (*RING_IO.add(ch as usize))[0] = alm_dc_hook_22c(ch, 1);
        if (*st).first_period == 0 && (*st).trip == 1 {
            return ring_trip(st, cfg);
        }
        if (*st).ramp == 0 {
            (*st).cadence_timer = 3;
        }
        if ((*st).cadence_timer as i16) < 4 {
            (*st).ramp = (*st).ramp_step.wrapping_add((*st).ramp);
        }
        if (*st).wrapped == 1 {
            count_period(st, cfg);
        }
        if ((*st).cadence_timer as i16) > 0 {
            return;
        }
        (*st).ramp = 0;
        if (*cfg).mode == MODE_ONHOOK {
            to_onhook(st, cfg)
        } else {
            to_active(st, cfg)
        }
    }
}

unsafe fn pause(ch: u16, st: *mut DcState, cfg: *mut DcConfig) {
    unsafe {
        if (*cfg).mode == (*st).mode {
            (*cfg).mode = MODE_RING_TAKEN;
        }
        (*RING_IO.add(ch as usize))[0] = alm_dc_hook_22c(ch, 0);
        if ((*st).timer as i16) <= 0 && (*st).hook_raw == 1 {
            (*st).sub = SUB_WAIT;
            (*st).sub_next = SUB_PAUSE;
            (*st).timer = (*cfg).ring_settle.wrapping_add(0x50);
            return;
        }
        // The timer stops at 0: a timer that wrapped below 0 would hide an
        // off-hook for 32,768 ticks.
        if ((*st).timer as i16) > 0 {
            (*st).timer -= 1;
        }
        if (*st).cid_phase != 0 {
            if ((*st).cadence_timer as i16) <= 0 {
                next_cadence(st, cfg);
                (*st).sub = SUB_BURST;
                restart_burst(st);
                return load_cadence_timer(st, cfg);
            }
            if (*st).wrapped == 1 {
                (*st).cadence_timer = (*st).cadence_timer.wrapping_sub(1);
            }
        } else if ((*st).cid_timer as i16) > 0 {
            if (*st).wrapped == 1 {
                (*st).cid_timer = (*st).cid_timer.wrapping_sub(1);
            }
        } else if ((*st).cid_pending as i16) > 0 {
            (*st).cid_active = 1;
            if ((*st).in_bit0 as i16) > 0 {
                (*st).cid_pending = 0;
                (*st).cid_active = 0;
                (*st).phase = 0;
                (*st).cid_timer = (*cfg).cid_end_delay;
            }
        } else {
            (*st).cid_phase = 0xffff;
            (*st).sub = SUB_BURST;
            restart_burst(st);
            next_cadence(st, cfg);
            load_cadence_timer(st, cfg);
        }
        match (*cfg).mode {
            MODE_ONHOOK => to_onhook(st, cfg),
            MODE_ACT => to_active(st, cfg),
            _ => {}
        }
    }
}

unsafe fn wait(st: *mut DcState) {
    unsafe {
        if ((*st).timer as i16) > 0 {
            (*st).timer = (*st).timer.wrapping_sub(1);
        } else if (*st).hook_raw == 0 {
            (*st).sub = (*st).sub_next;
            restart_burst(st);
        } else {
            (*st).mode = MODE_ACT;
            (*st).sub = 6;
            (*st).hook = 1;
        }
    }
}

unsafe fn ring_start(ch: u16, st: *mut DcState, cfg: *const DcConfig) {
    unsafe {
        let io = RING_IO.add(ch as usize);
        (*io)[0] = 0;
        (*st).ramp = 0;
        if ((*st).timer as i16) > 0 {
            (*st).timer = (*st).timer.wrapping_sub(1);
        } else if ((*io)[1] as i16) > 3000 || ((*io)[1] as i16) < -3000 {
            (*st).sub = SUB_BURST;
            (*st).cadence_idx = 0;
            restart_burst(st);
            load_cadence_timer(st, cfg);
        } else {
            (*st).sub_next = SUB_BURST;
            (*st).sub = SUB_WAIT;
            (*st).timer = (*cfg).ring_settle.wrapping_add(0x50);
        }
    }
}

/// One tick of a line in the ring mode.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_dc_state3_step(ch: u16) {
    unsafe {
        let st = STATE.add(ch as usize);
        let cfg = CONFIG.add(ch as usize);
        match (*st).sub {
            SUB_BURST => burst(ch, st, cfg),
            SUB_BURST_END => burst_end(ch, st, cfg),
            SUB_PAUSE => pause(ch, st, cfg),
            SUB_WAIT => wait(st),
            SUB_RING_START => ring_start(ch, st, cfg),
            _ => {
                (*st).mode = MODE_PDH;
                (*st).sub = 0;
            }
        }
    }
}

unsafe fn sub_table(st: *const DcState, word: usize) -> u16 {
    unsafe {
        SUB_TABLE
            .wrapping_add(word)
            .wrapping_add((*st).sub.wrapping_mul(5) as usize)
            .read()
    }
}

/// The control words of a line from the table of the sub-state and the
/// state.
unsafe fn control_words(ch: u16, st: *mut DcState, cfg: *mut DcConfig) {
    unsafe {
        let w = CTRL_WORDS.add(ch as usize);
        let line_in = LINE_IN.add(ch as usize).read();
        (*w)[0] = sub_table(st, 0);
        (*w)[1] = sub_table(st, 1)
            | ((*st).ctrl1_or[0] | (*st).ctrl1_top) << 12
            | (*st).ctrl1_or[1]
            | (line_in >> 1 & 1) << 5
            | (*st).ctrl1_bit3 << 3;
        (*w)[2] = sub_table(st, 2);
        (*w)[3] = sub_table(st, 3) | (*st).cid_active << 1;
        let howl = (*st).sub == 6 || (*st).sub == 7;
        if (*cfg).howler == 1 && howl {
            (*w)[2] &= 0xffeb;
            (*w)[1] &= 0xff7f;
            if (*cfg).slic_sel == 1 {
                (*w)[1] &= 0x3fff;
            }
        }
        if (*cfg).slic_sel == 0 {
            if howl {
                (*w)[1] &= 0x3fff;
            }
            (*w)[1] |= 0x800;
        }
        if (*st).pol == 1 {
            (*w)[1] |= 0x400;
        }
        (*cfg).held = [(*w)[3], (*w)[2], (*w)[0], (*w)[1]];
    }
}

/// One tick of the first `count` lines: the line bits into the state, the
/// control words, and the step of the operating mode.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_dc_poll_channels(count: u16) {
    let mut ch = 0;
    while (ch as i16) < (count as i16) {
        unsafe {
            let st = STATE.add(ch as usize);
            let cfg = CONFIG.add(ch as usize);
            let status = LINE_STATUS.add(ch as usize);
            let bits = LINE_BITS.add(ch as usize);
            *status &= !2;
            *status &= !0xc;
            let shift = if (*cfg).slic_sel == 0 && (*st).mode == MODE_ONHOOK {
                1
            } else if (*st).mode == MODE_ONHOOK || (*st).pol == 0 {
                3
            } else {
                2
            };
            (*st).hook_raw = *bits >> shift & 1;
            (*st).in_bit0 = LINE_IN.add(ch as usize).read() & 1;
            if ((*st).mode as i16) > 1 && ((*st).mode as i16) < 4 {
                if *bits & 1 != (*st).bit0_last {
                    (*st).bit0_timer = (*cfg).bit0_dup;
                    (*st).bit0_last = *bits & 1;
                }
                if ((*st).bit0_timer as i16) > 0 {
                    (*st).bit0_timer = (*st).bit0_timer.wrapping_sub(1);
                } else {
                    *status |= (*st).bit0_last << 1;
                }
            }
            if ((*st).top_hold as i16) > 0 {
                (*st).top_hold = (*st).top_hold.wrapping_sub(1);
            } else {
                (*st).ctrl1_top = sub_table(st, 4);
            }
            if (*cfg).hold == 0 {
                control_words(ch, st, cfg);
            } else {
                let h = (*cfg).held;
                *CTRL_WORDS.add(ch as usize) = [h[2], h[3], h[1], h[0]];
            }
            if (*cfg).mode == MODE_PDH {
                (*st).mode = MODE_PDH;
                (*st).sub = 0;
                (*st).ramp = 0;
            }
            match (*st).mode {
                0 => {
                    (*st).ctrl1_or = [0, 0];
                    alm_dc_state0_step(ch)
                }
                1 => alm_dc_state1_step(ch),
                2 => alm_dc_state2_step(ch),
                3 => alm_dc_state3_step(ch),
                4 => alm_dc_state4_step(ch),
                5 => alm_dc_state5_step(ch),
                _ => {}
            }
            *status |= 2u16.wrapping_sub((*st).hook) << 2;
        }
        ch += 1;
    }
}

/// Models of the ROM routines that record the calls, for tests.
#[cfg(not(target_arch = "msp430"))]
pub mod host {
    pub static mut CALLS: Vec<(&str, u16, u16)> = Vec::new();
    pub static mut RING_SAMPLE: u16 = 0;

    pub fn calls() -> Vec<(&'static str, u16, u16)> {
        unsafe { (&raw mut CALLS).replace(Vec::new()) }
    }

    fn record(name: &'static str, ch: u16, arg: u16) {
        let calls = &raw mut CALLS;
        unsafe { (*calls).push((name, ch, arg)) }
    }

    pub unsafe extern "C" fn alm_dc_hook_22c(ch: u16, on: u16) -> u16 {
        record("ring", ch, on);
        unsafe { RING_SAMPLE }
    }
    pub unsafe extern "C" fn alm_dc_state0_step(ch: u16) {
        record("state", ch, 0)
    }
    pub unsafe extern "C" fn alm_dc_state1_step(ch: u16) {
        record("state", ch, 1)
    }
    pub unsafe extern "C" fn alm_dc_state2_step(ch: u16) {
        record("state", ch, 2)
    }
    pub unsafe extern "C" fn alm_dc_state4_step(ch: u16) {
        record("state", ch, 4)
    }
    pub unsafe extern "C" fn alm_dc_state5_step(ch: u16) {
        record("state", ch, 5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::host as mem;

    /// Line 1.
    const C: u16 = 0xb54c + 0x40;
    const S: u16 = 0xb5cc + 0x66;
    const IO: u16 = 0xb698 + 2;
    const W: u16 = 0xb6af + 4;

    fn s(off: u16) -> u16 {
        mem::peek(S + off)
    }

    fn set(pairs: &[(u16, u16)]) {
        for (a, v) in pairs {
            mem::poke(*a, &[*v]);
        }
    }

    /// Ring mode with the cadence 5, 7, 9, 11, the settle time 0x10, and
    /// the delays 0x21 and 0x22.
    fn ring(sub: u16) {
        set(&[(S, 3), (S + 1, sub), (C + 6, 3), (C + 0xb, 0x10)]);
        set(&[(C, 0x31), (C + 2, 0x32), (C + 0xf, 0x21), (C + 0x10, 0x22)]);
        mem::poke(C + 0x11, &[5, 7, 9, 11]);
        unsafe { host::RING_SAMPLE = 0x1234 };
        host::calls();
    }

    fn step() {
        unsafe { alm_dc_state3_step(1) }
    }

    #[test]
    fn burst_takes_the_request_and_ramps_near_the_end() {
        let _m = mem::fresh();
        ring(SUB_BURST);
        set(&[
            (S + 8, 3),
            (S + 0x3d, 0x100),
            (S + 0x3e, 0x20),
            (S + 0x11, 1),
        ]);
        step();
        assert_eq!(host::calls(), [("ring", 1, 1)]);
        assert_eq!(mem::peek(IO), 0x1234);
        assert_eq!(mem::peek(C + 6), MODE_RING_TAKEN);
        assert_eq!([s(1), s(8), s(0x11), s(0x3e)], [SUB_BURST, 3, 0, 0x120]);
        // No ramp with four periods left, or before the last entry.
        set(&[(S + 8, 4)]);
        step();
        set(&[(S + 8, 3), (C + 0x12, 0)]);
        step();
        assert_eq!(s(0x3e), 0x120);
    }

    #[test]
    fn burst_counts_periods_and_goes_to_the_pause() {
        let _m = mem::fresh();
        ring(SUB_BURST);
        set(&[(S + 8, 2), (S + 0xa, 1), (S + 0xd, 1), (C + 4, 1)]);
        step();
        assert_eq!([s(8), s(0xd), s(7), s(0x14)], [1, 0, 1, 0x8000]);
        assert_eq!(s(1), SUB_BURST);
        set(&[(S + 0x3e, 5)]);
        step();
        assert_eq!([s(1), s(6), s(8), s(3)], [SUB_PAUSE, 1, 7, 0x60]);
        assert_eq!([s(0xd), s(0xe), s(0xf), s(0x3e)], [1, 0x21, 0xffff, 0]);
    }

    #[test]
    fn burst_restarts_the_cadence_at_the_end_of_the_list() {
        let _m = mem::fresh();
        ring(SUB_BURST);
        set(&[(S + 6, 3), (S + 0xf, 0xffff)]);
        step();
        assert_eq!([s(1), s(6), s(8), s(0xf)], [SUB_BURST, 0, 5, 0xffff]);
    }

    #[test]
    fn burst_ring_trip_and_mode_request() {
        let _m = mem::fresh();
        ring(SUB_BURST);
        set(&[(S + 9, 1), (S + 8, 9)]);
        step();
        assert_eq!([s(1), s(3)], [SUB_RING_START, 0x38]);
        // The first period ignores the trip.
        set(&[(S + 1, SUB_BURST), (S + 0xd, 1), (S + 0xb, 1), (C + 6, 2)]);
        step();
        assert_eq!(s(1), SUB_BURST_END);
        // A request waits for the wrap or the second half.
        set(&[(S + 1, SUB_BURST), (S + 0xb, 0)]);
        step();
        assert_eq!(s(1), SUB_BURST);
    }

    #[test]
    fn burst_end_ramps_three_periods_and_changes_the_mode() {
        let _m = mem::fresh();
        ring(SUB_BURST_END);
        set(&[(S + 8, 20), (S + 0x3d, 7), (C + 6, 1)]);
        step();
        assert_eq!([s(8), s(0x3e), s(1)], [3, 7, SUB_BURST_END]);
        set(&[(S + 8, 1), (S + 0xa, 1)]);
        step();
        assert_eq!([s(0), s(1), s(3), s(0x3e)], [1, 1, 0x32, 0]);
        set(&[(S, 3), (S + 1, SUB_BURST_END), (C + 6, 2), (S + 0x3e, 1)]);
        step();
        assert_eq!([s(0), s(1), s(3)], [2, 4, 0x31]);
        set(&[(S, 3), (S + 1, SUB_BURST_END), (S + 9, 1), (S + 8, 5)]);
        step();
        assert_eq!([s(0), s(1), s(3)], [3, SUB_RING_START, 0x38]);
    }

    #[test]
    fn pause_off_hook_goes_to_the_wait() {
        let _m = mem::fresh();
        ring(SUB_PAUSE);
        set(&[(S + 3, 1), (S + 0x16, 1), (S + 0xf, 1), (S + 8, 5)]);
        step();
        assert_eq!(host::calls(), [("ring", 1, 0)]);
        assert_eq!([s(1), s(3)], [SUB_PAUSE, 0]);
        step();
        assert_eq!([s(1), s(2), s(3)], [SUB_WAIT, SUB_PAUSE, 0x60]);
    }

    #[test]
    fn pause_caller_id_phase() {
        let _m = mem::fresh();
        ring(SUB_PAUSE);
        set(&[(S + 6, 1), (S + 0xe, 1), (S + 0xa, 1), (S + 0x10, 1)]);
        step();
        assert_eq!(s(0xe), 0);
        step();
        assert_eq!([s(0x10), s(0x11)], [1, 1]);
        set(&[(S + 0x12, 1), (S + 0x14, 9)]);
        step();
        assert_eq!([s(0x10), s(0x11), s(0x14), s(0xe)], [0, 0, 0, 0x22]);
        set(&[(S + 0xe, 0), (S + 0x14, 9)]);
        mem::poke(S + 0x1a, &[1, 1]);
        step();
        assert_eq!([s(0xf), s(1), s(6), s(8)], [0xffff, SUB_BURST, 2, 9]);
        assert_eq!([s(0xd), s(0x14), s(0x1a), s(0x1b)], [1, 0, 0, 0]);
    }

    #[test]
    fn pause_counts_periods_and_starts_the_next_burst() {
        let _m = mem::fresh();
        ring(SUB_PAUSE);
        set(&[(S + 6, 3), (S + 0xf, 0xffff), (S + 8, 1), (S + 0xa, 1)]);
        step();
        assert_eq!([s(1), s(8), s(3)], [SUB_PAUSE, 0, 0]);
        // A mode request does not stop the change to the burst.
        set(&[(C + 6, 1)]);
        step();
        assert_eq!([s(0), s(1), s(6), s(8)], [3, SUB_BURST, 0, 5]);
        set(&[(S + 1, SUB_PAUSE), (S + 8, 4)]);
        step();
        assert_eq!([s(0), s(1), s(3)], [1, 1, 0x32]);
    }

    #[test]
    fn wait_ends_on_hook_or_off_hook() {
        let _m = mem::fresh();
        ring(SUB_WAIT);
        set(&[(S + 3, 1), (S + 2, SUB_PAUSE), (S + 0x14, 5)]);
        step();
        assert_eq!([s(1), s(3)], [SUB_WAIT, 0]);
        step();
        assert_eq!([s(1), s(0xd), s(0x14)], [SUB_PAUSE, 1, 0]);
        set(&[(S + 1, SUB_WAIT), (S + 0x16, 1)]);
        step();
        assert_eq!([s(0), s(1), s(5)], [2, 6, 1]);
    }

    #[test]
    fn ring_start_checks_the_measured_sample() {
        let _m = mem::fresh();
        ring(SUB_RING_START);
        set(&[(S + 3, 1), (S + 0x3e, 9), (IO, 5), (S + 6, 2)]);
        step();
        assert_eq!([s(3), s(0x3e), mem::peek(IO)], [0, 0, 0]);
        for sample in [3000, (-3000i16) as u16] {
            set(&[(S + 1, SUB_RING_START), (S + 3, 0), (IO + 1, sample)]);
            step();
            assert_eq!([s(1), s(2), s(3)], [SUB_WAIT, SUB_BURST, 0x60]);
        }
        for sample in [3001, (-3001i16) as u16] {
            set(&[
                (S + 1, SUB_RING_START),
                (S + 3, 0),
                (IO + 1, sample),
                (S + 6, 2),
            ]);
            step();
            assert_eq!([s(1), s(6), s(8), s(0xd)], [SUB_BURST, 0, 5, 1]);
        }
        assert!(host::calls().is_empty());
    }

    #[test]
    fn other_sub_state_powers_down() {
        let _m = mem::fresh();
        ring(4);
        step();
        assert_eq!([s(0), s(1)], [0, 0]);
    }

    /// The table of sub-state `sub`.
    fn table(sub: u16, words: [u16; 5]) {
        mem::poke(0x6e08 + 5 * sub, &words);
    }

    fn poll() {
        unsafe { alm_dc_poll_channels(2) }
    }

    #[test]
    fn poll_selects_the_hook_bit() {
        let _m = mem::fresh();
        let cases = [(0, 1, 0, 2), (1, 1, 1, 8), (1, 2, 0, 8), (1, 2, 1, 4)];
        for (slic, mode, pol, bit) in cases {
            set(&[(C + 1, slic), (C + 6, 9), (S, mode), (S + 7, pol)]);
            set(&[(0xb6b8, bit)]);
            poll();
            assert_eq!(s(0x16), 1);
            set(&[(0xb6b8, !bit)]);
            poll();
            assert_eq!(s(0x16), 0);
        }
    }

    #[test]
    fn poll_debounces_bit_0_and_reports_the_hook() {
        let _m = mem::fresh();
        set(&[
            (C + 6, 9),
            (C + 3, 1),
            (S, 2),
            (0xb6b8, 1),
            (0xb6a2, 0xffff),
        ]);
        set(&[(0xb54b, 1)]);
        poll();
        assert_eq!([s(0x12), s(0x18), s(0x19)], [1, 0, 1]);
        assert_eq!(mem::peek(0xb6a2), 0xfff9);
        poll();
        assert_eq!(mem::peek(0xb6a2), 0xfffb);
        set(&[(S + 5, 1), (S, 4), (0xb6a2, 0)]);
        poll();
        assert_eq!(mem::peek(0xb6a2), 4);
        assert_eq!(host::calls().last(), Some(&("state", 1, 4)));
    }

    #[test]
    fn poll_builds_the_control_words() {
        let _m = mem::fresh();
        table(6, [0x11, 0x8082, 0x17, 0x40, 3]);
        set(&[(C + 6, 9), (S, 5), (S + 1, 6), (C + 1, 1), (S + 0x3c, 1)]);
        set(&[(S + 0x20, 4), (S + 0x21, 1), (S + 0x32, 1), (S + 0x11, 1)]);
        set(&[(0xb54b, 2), (S + 7, 1)]);
        poll();
        assert_eq!(s(0x3c), 0);
        assert_eq!(mem::peeks(W, 4), [0x11, 0xc4ab, 0x17, 0x42]);
        assert_eq!(mem::peeks(C + 0x3c, 4), [0x42, 0x17, 0x11, 0xc4ab]);
        poll();
        assert_eq!(s(0x3b), 3);
        // The howler clears bits, more with SLIC selection 1.
        set(&[(C + 5, 1), (S + 7, 0)]);
        poll();
        assert_eq!(mem::peeks(W, 3), [0x11, 0x302b, 0x03]);
        // SLIC selection 0 sets bit 11, and clears the top bits in
        // sub-states 6 and 7.
        set(&[(C + 5, 0), (C + 1, 0)]);
        poll();
        assert_eq!(mem::peek(W + 1), 0x38ab);
        table(2, [0, 0x8000, 0, 0, 0]);
        set(&[(S + 1, 2)]);
        poll();
        assert_eq!(mem::peek(W + 1), 0xc829);
    }

    #[test]
    fn poll_holds_the_control_words() {
        let _m = mem::fresh();
        set(&[(C + 6, 9), (S, 7), (C + 0x3b, 1)]);
        mem::poke(C + 0x3c, &[1, 2, 3, 4]);
        poll();
        assert_eq!(mem::peeks(W, 4), [3, 4, 2, 1]);
    }

    #[test]
    fn poll_powers_down_and_steps_each_mode() {
        let _m = mem::fresh();
        host::calls();
        set(&[
            (S, 3),
            (S + 1, 9),
            (S + 0x3e, 5),
            (S + 0x20, 1),
            (S + 0x21, 1),
        ]);
        set(&[(0xb5cc, 1), (0xb552, 1)]);
        poll();
        assert_eq!(host::calls(), [("state", 0, 1), ("state", 1, 0)]);
        assert_eq!([s(0), s(1), s(0x3e), s(0x20), s(0x21)], [0; 5]);
        set(&[(0xb5cc, 2), (S, 5), (C + 6, 1)]);
        poll();
        assert_eq!(host::calls(), [("state", 0, 2), ("state", 1, 5)]);
        set(&[(0xb5cc, 3), (0xb5cd, 4)]);
        unsafe { alm_dc_poll_channels(1) };
        assert_eq!(mem::peek(0xb5cc), 0);
        assert!(host::calls().is_empty());
    }
}
