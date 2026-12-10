//! Fax data pump (T.38): the configuration commands.

use crate::cmd::{Cmd, command_error};
use crate::data::{CHANNELS, COD_CTL_WORD, COD_ENC_CTRL, FAX_DP_CFG, past_signals};
use crate::fax_dp::{fax_dp_start, fax_dp_stop};

/// Data pump configuration of a coder channel.  `fax_dp_start` reads the
/// record; a running pump works on copies.
#[repr(C)]
pub struct DpCfg {
    /// `ECMD_COD_CHFAXDP`: the control word (bit 15 EN, bit 14 MD with 1
    /// for the demodulator, bits 11..8 DPNR, bits 5..0 the input), the
    /// gains, and the levels for modulator start, modulator data request,
    /// and demodulator send.
    pub dp: [u16; 5],
    /// `ECMD_COD_CHFAXMOD`: standard, training, TEP, and level; then the
    /// signal length.
    pub modulator: [u16; 2],
    /// `ECMD_COD_CHFAXDEMOD`: standards, equalizer, and training.
    pub demod: u16,
}

const EN: u16 = 0x8000;
const MD: u16 = 0x4000;

/// `ECMD_COD_CHFAXDP`, COD 0x08.
///
/// A read returns one to five words of the configuration.  A write needs
/// the coder module enabled and an input up to signal 0x2F, and looks at
/// EN of the stored and of the new control word:
///
/// - **New EN 0:** stores the words, and stops a running pump.
/// - **Stored EN 0, new EN 1:** starts the pump.
/// - **Both 1, MD changed:** stops the pump and starts the other one.
/// - **Both 1, same MD:** stores no word.  A difference in bits 11..8 or
///   5..0, or in one of the words after the control word that the write
///   has, is a command error.
///
/// A start is a command error while the channel's coder runs, whose tick
/// tasks the pump takes; while an enabled coder channel or the pump of
/// another channel uses the resource of DPNR, whose memory the pump takes;
/// and while coder channel DPNR runs, whose task stacks lie on the pump's.
/// The pump's memory and stacks come by DPNR, the coder's memory by CODNR
/// and its stacks by channel.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_chfaxdp(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let channel = c.cmd1() & 0xf;
        let len = c.len();
        if channel as usize >= CHANNELS || !(1..=5).contains(&len) {
            return command_error();
        }
        let cfg = (&raw mut (*FAX_DP_CFG)[channel as usize].dp).cast::<u16>();
        let data = cmd.add(2);
        if c.is_read() {
            return copy(data, cfg, len);
        }
        if *COD_CTL_WORD & EN == 0 || past_signals(*data, 0x20) {
            return command_error();
        }
        let old = *cfg;
        let new = *data;
        if new & EN == 0 {
            copy(cfg, data, len);
            if old & EN != 0 {
                fax_dp_stop(old, channel);
            }
            return;
        }
        if old & EN != 0 && (old ^ new) & MD == 0 {
            if (old ^ new) & 0xf3f != 0 || (1..len as usize).any(|i| *data.add(i) != *cfg.add(i)) {
                command_error();
            }
            return;
        }
        if resource_taken(channel as usize, new) {
            return command_error();
        }
        if old & EN != 0 {
            fax_dp_stop(old, channel);
        }
        fax_dp_start(channel, cmd);
    }
}

/// Whether a pump with the control word `word` cannot start on `channel`:
/// the coder of the channel or of channel DPNR runs, or an enabled coder
/// channel or the running pump of another channel has the resource of
/// DPNR.
#[inline(never)]
unsafe fn resource_taken(channel: usize, word: u16) -> bool {
    unsafe {
        let dpnr = (word >> 8 & 0xf) as usize;
        for other in 0..CHANNELS {
            let coder = (*COD_ENC_CTRL)[other].saved_cmd[0];
            if coder & EN != 0 && (other == channel || other == dpnr || (coder ^ word) & 0xf00 == 0)
            {
                return true;
            }
            let pump = (*FAX_DP_CFG)[other].dp[0];
            if other != channel && pump & EN != 0 && (pump ^ word) & 0xf00 == 0 {
                return true;
            }
        }
        false
    }
}

/// Stop the data pump of `channel` if the pump runs, as a write with EN 0
/// would.
pub unsafe fn fax_dp_halt(channel: usize) {
    unsafe {
        let control = &raw mut (*FAX_DP_CFG)[channel].dp[0];
        let old = *control;
        if old & EN != 0 {
            *control = old & !EN;
            fax_dp_stop(old, channel as u16);
        }
    }
}

/// `ECMD_COD_CHFAXMOD`, COD 0x1A.
///
/// One or two modulator words of the channel, written or read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_chfaxmod(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let channel = c.cmd1() & 0xf;
        let len = c.len();
        if channel as usize >= CHANNELS || !(1..=2).contains(&len) {
            return command_error();
        }
        let words = (&raw mut (*FAX_DP_CFG)[channel as usize].modulator).cast::<u16>();
        let data = cmd.add(2);
        if c.is_read() {
            copy(data, words, len);
        } else {
            copy(words, data, len);
        }
    }
}

/// `ECMD_COD_CHFAXDEMOD`, COD 0x1B.
///
/// The demodulator word of the channel, written or read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_chfaxdemod(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let channel = c.cmd1() & 0xf;
        if channel as usize >= CHANNELS || c.len() != 1 {
            return command_error();
        }
        let word = &raw mut (*FAX_DP_CFG)[channel as usize].demod;
        if c.is_read() {
            c.set(0, *word);
        } else {
            *word = c.get(0);
        }
    }
}

/// Copy `len` words, 1 or more.
unsafe fn copy(mut dst: *mut u16, mut src: *const u16, mut len: u16) {
    unsafe {
        loop {
            *dst = *src;
            dst = dst.add(1);
            src = src.add(1);
            len -= 1;
            if len == 0 {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::*;
    use crate::mem::host as mem;

    /// Channel 2's configuration.
    const CFG: u16 = 0xb7be + 2 * 8;
    const COD_CTL: u16 = 0x42e8;
    const RUNNING: [u16; 5] = [0x8205, 0x6060, 0x28, 10, 10];
    /// The tick blocks' code pointers, and the tick states.
    const DEMOD_TICK_FN: u16 = 0x43d6;
    const MOD_TICK_FN: u16 = 0x43e4;
    const DEMOD_TICK_START: u32 = crate::rom::code_ptr!(fax_demod_tick_start);
    const MOD_TICK_START: u32 = crate::rom::code_ptr!(fax_mod_tick_start);
    const TICK_IDLE: u32 = 0xb516;

    fn tick(table: u16, channel: u16) -> u32 {
        let w = mem::peeks(table + 2 * channel, 2);
        u32::from(w[1]) << 16 | u32::from(w[0])
    }

    #[test]
    fn dp_read_stops_at_the_length() {
        let _mem = mem::fresh();
        mem::poke(CFG, &[1, 2, 3, 4, 5, 6]);
        run(cod_cmd_chfaxdp, READ | 2, 3, &[9; 6]);
        assert_eq!((data(4), failed()), (vec![1, 2, 3, 9], false));
        run(cod_cmd_chfaxdp, READ | 2, 5, &[9; 6]);
        assert_eq!(data(6), [1, 2, 3, 4, 5, 9]);
    }

    #[test]
    fn dp_rejects_channel_and_length() {
        for (cmd1, len) in [(READ | 4, 1), (READ, 0), (READ, 6), (WRITE | 5, 1)] {
            let _mem = mem::fresh();
            mem::poke(COD_CTL, &[0x8000]);
            run(cod_cmd_chfaxdp, cmd1, len, &[9; 6]);
            assert_eq!((data(1), failed()), (vec![9], true));
        }
    }

    #[test]
    fn dp_input_past_the_signals() {
        let _mem = mem::fresh();
        mem::poke(COD_CTL, &[0x8000]);
        run(cod_cmd_chfaxdp, WRITE | 2, 1, &[0x8230]);
        assert_eq!((mem::peek(CFG), failed()), (0, true));
    }

    #[test]
    fn dp_write_needs_the_coder_module() {
        let _mem = mem::fresh();
        run(cod_cmd_chfaxdp, WRITE | 2, 1, &[0x0205]);
        assert_eq!((mem::peek(CFG), failed()), (0, true));
    }

    #[test]
    fn dp_write_while_stopped_stores_the_words() {
        let _mem = mem::fresh();
        mem::poke(COD_CTL, &[0x8000]);
        mem::poke(CFG, &[0, 0x6060, 0x28]);
        run(cod_cmd_chfaxdp, WRITE | 2, 2, &[0x0205, 0x5050, 7]);
        assert_eq!(mem::peeks(CFG, 3), [0x0205, 0x5050, 0x28]);
        assert_eq!((tick(MOD_TICK_FN, 2), failed()), (0, false));
    }

    #[test]
    fn dp_enable_starts_and_disable_stops() {
        let _mem = mem::fresh();
        mem::poke(COD_CTL, &[0x8000]);
        run(cod_cmd_chfaxdp, WRITE | 2, 5, &RUNNING);
        assert_eq!(mem::peeks(CFG, 5), RUNNING);
        assert_eq!(tick(MOD_TICK_FN, 2), MOD_TICK_START);
        run(cod_cmd_chfaxdp, WRITE | 2, 1, &[0x0205]);
        assert_eq!(mem::peeks(CFG, 2), [0x0205, 0x6060]);
        assert_eq!((tick(MOD_TICK_FN, 2), failed()), (TICK_IDLE, false));
    }

    #[test]
    fn dp_start_needs_a_free_resource() {
        // Channel 2's coder, a coder on resource 2, channel 1's pump on DPNR
        // 2, and with DPNR 3, channel 3's coder on resource 0.
        for (at, word, start) in [
            (0x43f7 + 2 * 0x28, 0x8305, RUNNING[0]),
            (0x43f7, 0x8205, RUNNING[0]),
            (0xb7be + 8, 0xc205, RUNNING[0]),
            (0x43f7 + 3 * 0x28, 0x8005, 0x8305),
        ] {
            let _mem = mem::fresh();
            mem::poke(COD_CTL, &[0x8000]);
            mem::poke(at, &[word]);
            let mut words = RUNNING;
            words[0] = start;
            run(cod_cmd_chfaxdp, WRITE | 2, 5, &words);
            assert_eq!((mem::peek(CFG), failed()), (0, true));
            assert_eq!(tick(MOD_TICK_FN, 2), 0);
        }
        // Resource 3, and a stopped coder and pump.
        let _mem = mem::fresh();
        mem::poke(COD_CTL, &[0x8000]);
        mem::poke(0x43f7, &[0x8305]);
        mem::poke(0x43f7 + 2 * 0x28, &[0x0205]);
        mem::poke(0xb7be + 8, &[0x4205]);
        run(cod_cmd_chfaxdp, WRITE | 2, 5, &RUNNING);
        assert_eq!((tick(MOD_TICK_FN, 2), failed()), (MOD_TICK_START, false));
    }

    #[test]
    fn dp_running_pump_takes_the_same_words_only() {
        let _mem = mem::fresh();
        mem::poke(COD_CTL, &[0x8000]);
        mem::poke(CFG, &RUNNING);
        // Bits 13, 12, 7, and 6 are free, and no word is stored.
        run(
            cod_cmd_chfaxdp,
            WRITE | 2,
            5,
            &[0xb2c5, 0x6060, 0x28, 10, 10],
        );
        assert_eq!((mem::peek(CFG), failed()), (0x8205, false));
        assert_eq!(tick(MOD_TICK_FN, 2), 0);
        for (i, w) in [(0, 0x8305), (0, 0x8204), (1, 0x6061), (4, 11)] {
            mem::poke(0x6af, &[0]);
            let mut words = RUNNING;
            words[i] = w;
            run(cod_cmd_chfaxdp, WRITE | 2, 5, &words);
            assert!(failed());
        }
        // A short write compares the words it has.
        mem::poke(0x6af, &[0]);
        run(cod_cmd_chfaxdp, WRITE | 2, 2, &[0x8205, 0x6060, 0, 0, 0]);
        assert!(!failed());
        assert_eq!(mem::peeks(CFG, 5), RUNNING);
    }

    #[test]
    fn dp_change_of_direction_restarts() {
        let _mem = mem::fresh();
        mem::poke(COD_CTL, &[0x8000]);
        mem::poke(CFG, &RUNNING);
        let demod = [0xc205, 0x6060, 0x28, 10, 12];
        run(cod_cmd_chfaxdp, WRITE | 2, 5, &demod);
        assert_eq!((tick(MOD_TICK_FN, 2), failed()), (TICK_IDLE, false));
        let started = 2;
        assert_eq!(tick(DEMOD_TICK_FN, started), DEMOD_TICK_START);
        assert_eq!(mem::peeks(0xb7be + 8 * started, 5), demod);
    }

    #[test]
    fn mod_round_trip() {
        let _mem = mem::fresh();
        run(cod_cmd_chfaxmod, WRITE | 2, 2, &[0x1234, 0x5678]);
        assert_eq!(mem::peeks(CFG + 4, 4), [0, 0x1234, 0x5678, 0]);
        run(cod_cmd_chfaxmod, WRITE | 2, 1, &[0x4321, 0x9999]);
        assert_eq!(mem::peeks(CFG + 5, 2), [0x4321, 0x5678]);
        run(cod_cmd_chfaxmod, READ | 2, 2, &[0; 3]);
        assert_eq!((data(3), failed()), (vec![0x4321, 0x5678, 0], false));
        run(cod_cmd_chfaxmod, READ | 2, 1, &[0; 3]);
        assert_eq!(data(2), [0x4321, 0]);
    }

    #[test]
    fn mod_rejects_channel_and_length() {
        for (cmd1, len) in [(WRITE | 4, 1), (WRITE, 0), (READ, 3)] {
            let _mem = mem::fresh();
            run(cod_cmd_chfaxmod, cmd1, len, &[9; 3]);
            assert_eq!((data(1), failed()), (vec![9], true));
            assert_eq!(mem::peeks(0xb7be + 5, 2), [0, 0]);
        }
    }

    #[test]
    fn demod_round_trip() {
        let _mem = mem::fresh();
        run(cod_cmd_chfaxdemod, WRITE | 2, 1, &[0xc0a5]);
        assert_eq!(mem::peeks(CFG + 6, 3), [0, 0xc0a5, 0]);
        run(cod_cmd_chfaxdemod, READ | 2, 1, &[0; 2]);
        assert_eq!((data(2), failed()), (vec![0xc0a5, 0], false));
    }

    #[test]
    fn demod_rejects_channel_and_length() {
        for (cmd1, len) in [(WRITE | 4, 1), (WRITE, 2), (READ, 0)] {
            let _mem = mem::fresh();
            run(cod_cmd_chfaxdemod, cmd1, len, &[9; 2]);
            assert_eq!((data(1), failed()), (vec![9], true));
            assert_eq!(mem::peek(0xb7be + 7), 0);
        }
    }
}
