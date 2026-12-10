//! DC control commands (CMD1 type 1): the dispatcher in front of the
//! ROM's, and the mode command.

use crate::alm::{
    CONFIG, DcConfig, DcState, MODE_FXO, MODE_GR909, MODE_ONHOOK, MODE_PDH, MODE_RING, STATE,
};
use crate::cmd::{Cmd, command_error};
use crate::dispatch::CMD1_TYPE_HIGH;

/// Entries of the DC control table at 0x1A2; the ROM dispatcher calls no
/// handler for a higher ECMD.
const COMMANDS: u16 = 12;
const LINES: u16 = 2;
const CMD1_READ: u16 = 0x8000;
const CMD1_BROADCAST: u16 = 0x2000;

const _: () = assert!(size_of::<DcConfig>() == 2 * 0x40 && size_of::<DcState>() == 2 * 0x66);

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (H) ROM 0xEF4A: entry ECMD of the table at 0x1A2, once per line for
    /// a broadcast write; no call for a length of 0 or an ECMD of 12 or
    /// more.
    fn rom_sop_dispatch(cmd: *mut u16);
}

#[cfg(not(target_arch = "msp430"))]
use crate::dispatch::stub::rom_sop_dispatch;

/// CMD1 type 1, in place of the ROM dispatcher 0xEF4A: type 0x11, an ECMD
/// without a table entry, and a line other than 0 and 1 are command
/// errors.  The ROM handlers take the line from CMD1
/// bit 0, so line 2 would reach line 0.  A broadcast write names no line.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sop_dispatch(cmd: *mut u16) {
    unsafe {
        let cmd1 = Cmd(cmd).cmd1();
        let ecmd = *cmd.add(1) >> 8;
        let broadcast = cmd1 & (CMD1_READ | CMD1_BROADCAST) == CMD1_BROADCAST;
        if cmd1 & CMD1_TYPE_HIGH != 0 || ecmd >= COMMANDS || !broadcast && cmd1 & 0xf >= LINES {
            return command_error();
        }
        rom_sop_dispatch(cmd)
    }
}

/// `SOP_OPMOD`, entry 0 of the DC control table, ROM 0x10102: the mode
/// request of the line in CMD1 bit 0.
///
/// A write stores REV_POL (bit 15), HOWLER (bit 14), and the mode (bits
/// 3..0) for the DC control; a request of the on-hook mode also asks for
/// normal polarity.  A read answers with REV_POL and HOWLER as stored and
/// with the mode that the line is in, e.g., 2 after a ring trip, whatever
/// the request word holds.
///
/// The FXO mode is entered from power down and left only to power down,
/// so a host switches a line between FXS and FXO by writing power down
/// first.  The mailbox serves one command per tick, and the DC control
/// applies power down in the same tick, so the next command finds the
/// line in power down.
///
/// Command errors: a length other than 1, a mode above FXO, and a mode
/// that the line, or for a broadcast write either line, would leave
/// pending: GR909 while ringing, FXO outside power down and FXO, and any
/// mode but power down and FXO in FXO.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dc_cmd_opmod(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        if c.len() != 1 {
            return command_error();
        }
        let line = (c.cmd1() & 1) as usize;
        let cfg = CONFIG.add(line);
        if c.is_read() {
            let flags = ((*cfg).rev_pol & 1) << 15 | ((*cfg).howler & 1) << 14;
            return c.set(0, flags | (*STATE.add(line)).mode & 0xf);
        }
        let word = c.get(0);
        let mode = word & 0xf;
        let takes = |l: usize| {
            let now = (*STATE.add(l)).mode;
            match mode {
                MODE_PDH => true,
                MODE_FXO => now == MODE_PDH || now == MODE_FXO,
                MODE_GR909 => now != MODE_RING && now != MODE_FXO,
                _ => now != MODE_FXO,
            }
        };
        let taken = match c.cmd1() & CMD1_BROADCAST != 0 {
            true => takes(0) && takes(1),
            false => takes(line),
        };
        if mode > MODE_FXO || !taken {
            return command_error();
        }
        (*cfg).rev_pol = match mode {
            MODE_ONHOOK => 0,
            _ => word >> 15,
        };
        (*cfg).howler = word >> 14 & 1;
        (*cfg).mode = mode;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::{BUF, failed};
    use crate::dispatch::stub;
    use crate::mem::{at, host};

    /// Line 0 rings, and line 1 is in standby.
    fn lines() {
        host::poke(0xb5cc, &[MODE_RING]);
        host::poke(0xb5cc + 0x66, &[MODE_ONHOOK]);
    }

    /// Runs `handler` and gives whether the ROM dispatcher ran and whether
    /// the command error is set.
    fn run(handler: unsafe extern "C" fn(*mut u16), words: &[u16]) -> (bool, bool) {
        host::poke(0x6af, &[0]);
        host::poke(BUF, words);
        stub::CALLS.with(|c| c.set(0));
        unsafe { handler(at(BUF)) };
        (stub::CALLS.with(|c| c.get()) == 1, failed())
    }

    #[test]
    fn dispatcher_refuses_commands_and_lines() {
        let _mem = host::fresh();
        assert_eq!(run(sop_dispatch, &[0x8100, 0x0a05]), (true, false));
        assert_eq!(run(sop_dispatch, &[0x8100, 0x0c01]), (false, true));
        assert_eq!(run(sop_dispatch, &[0x0101, 0xff01, 0]), (false, true));
        assert_eq!(run(sop_dispatch, &[0x8102, 0x0001]), (false, true));
        assert_eq!(run(sop_dispatch, &[0x010f, 0x0101, 0]), (false, true));
        assert_eq!(run(sop_dispatch, &[0x210f, 0x0001, 1]), (true, false));
        assert_eq!(run(sop_dispatch, &[0x9100, 0x0001]), (false, true));
    }

    /// The request word, REV_POL, and HOWLER of a line after a write, and
    /// whether the write failed.
    fn write(cmd1: u16, len: u16, word: u16) -> ([u16; 3], bool) {
        host::poke(0xb550, &[7, 7, 7]);
        host::poke(0xb590, &[7, 7, 7]);
        run(dc_cmd_opmod, &[cmd1, len, word]);
        let base = 0xb550 + 0x40 * (cmd1 & 1);
        let w = host::peeks(base, 3);
        ([w[2], w[0], w[1]], failed())
    }

    #[test]
    fn mode_requests() {
        let _mem = host::fresh();
        lines();
        assert_eq!(write(0x0100, 1, 0xc002), ([2, 1, 1], false));
        // The on-hook mode asks for normal polarity.
        assert_eq!(write(0x0101, 1, 0x8001), ([1, 0, 0], false));
        assert_eq!(write(0x0101, 1, 0x0004), ([4, 0, 0], false));
        assert_eq!(write(0x0100, 1, 0x0004), ([7, 7, 7], true));
        assert_eq!(write(0x2101, 1, 0x0004), ([7, 7, 7], true));
        for mode in [6, 0xf] {
            assert_eq!(write(0x0101, 1, mode), ([7, 7, 7], true));
        }
        assert_eq!(write(0x0101, 2, 0x0002), ([7, 7, 7], true));
    }

    #[test]
    fn fxo_requests() {
        let _mem = host::fresh();
        lines();
        assert_eq!(write(0x0100, 1, 0x0005), ([7, 7, 7], true));
        assert_eq!(write(0x0101, 1, 0x0005), ([7, 7, 7], true));
        host::poke(0xb5cc + 0x66, &[MODE_PDH]);
        assert_eq!(write(0x0101, 1, 0x8005), ([5, 1, 0], false));
        assert_eq!(write(0x2101, 1, 0x0005), ([7, 7, 7], true));
        host::poke(0xb5cc + 0x66, &[MODE_FXO]);
        for mode in 1..=4 {
            assert_eq!(write(0x0101, 1, mode), ([7, 7, 7], true));
        }
        assert_eq!(write(0x0101, 1, 0x0005), ([5, 0, 0], false));
        assert_eq!(write(0x0101, 1, 0x0000), ([0, 0, 0], false));
        host::poke(0xb5cc, &[MODE_ONHOOK]);
        assert_eq!(write(0x2100, 1, 0x0001), ([7, 7, 7], true));
        assert_eq!(write(0x2100, 1, 0x0000), ([0, 0, 0], false));
    }

    #[test]
    fn mode_read_shows_the_mode_in_effect() {
        let _mem = host::fresh();
        lines();
        // After a ring trip the request word holds 6 and the line is
        // active.
        host::poke(0xb590, &[1, 1, 6]);
        host::poke(0xb5cc + 0x66, &[2]);
        run(dc_cmd_opmod, &[0x8101, 0x0001, 0]);
        assert_eq!((host::peek(BUF + 2), failed()), (0xc002, false));
        run(dc_cmd_opmod, &[0x8101, 0x0002, 0]);
        assert!(failed());
    }
}
