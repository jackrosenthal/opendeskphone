//! Host commands without a handler, and the front ends of the ROM
//! dispatchers of the command mailbox.
//!
//! A command that the firmware has no handler for is a command error, so
//! that a read gets no answer.  The mailbox (ROM 0xA9B6)
//! takes the handler from CMD1 bits 11..8 only, so the types 0x10 to 0x1F
//! of the 5-bit field, which are packets or reserved, would reach the
//! handlers of types 0 to 0xF; each front end refuses them.

use crate::cmd::{Cmd, command_error};
use crate::mem::at;

/// Per EOP module (bits 15..13 of CMD2): the data address of the handler
/// table, 0 without a table, and the number of entries.
const EOP_TABLES: *const u16 = at(0x019a);
const EOP_COUNTS: *const u16 = at(0x01ba);
/// Bit 4 of the CMD1 type, which the mailbox does not look at.
pub(crate) const CMD1_TYPE_HIGH: u16 = 0x1000;

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (H) ROM 0xAB7E: the handler of table entry ECMD of module MOD,
    /// without a call when the module has no table or ECMD is at or above
    /// the count.
    fn rom_eop_dispatch(cmd: *mut u16);
    /// (H) ROM 0xAAA0: coefficient writes (COP).
    fn rom_cop_dispatch(cmd: *mut u16);
    /// (H) ROM 0xAADA and 0xAAFC: reads and writes of the AC processor's
    /// memory (CMD1 types 9 and 0xA).
    fn rom_aop_dispatch(cmd: *mut u16);
    fn rom_aopw_dispatch(cmd: *mut u16);
}

#[cfg(not(target_arch = "msp430"))]
use stub::{rom_aop_dispatch, rom_aopw_dispatch, rom_cop_dispatch, rom_eop_dispatch};

/// A CMD1 type or an EOP table entry without a handler, in place of the
/// ROM's bare return 0xAB9C.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cmd_unhandled(_cmd: *mut u16) {
    unsafe { command_error() }
}

/// `ECMD_CMDERR_ACK`, CTL 0, in place of the bare return.  The mailbox
/// takes the acknowledge itself while a command error stands; a table
/// call means that none stands, so a write of no words has nothing to
/// do.  A read, which would answer with stale words, and data words are
/// command errors.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ctl_cmd_cmderr_ack(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        if c.is_read() || c.len() != 0 {
            command_error();
        }
    }
}

/// CMD1 type 6, in place of the ROM dispatcher 0xAB7E: module 4, which
/// has no table, and an ECMD at or above a table's count are command
/// errors.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn eop_dispatch(cmd: *mut u16) {
    unsafe {
        let cmd2 = *cmd.add(1);
        let module = cmd2 >> 13;
        let ecmd = cmd2 >> 8 & 0x1f;
        let table = *EOP_TABLES.add(module as usize);
        let count = *EOP_COUNTS.add(module as usize);
        if *cmd & CMD1_TYPE_HIGH != 0 || table == 0 || ecmd >= count {
            return command_error();
        }
        rom_eop_dispatch(cmd)
    }
}

/// CMD1 type 2, in place of ROM 0xAAA0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cop_dispatch(cmd: *mut u16) {
    unsafe {
        if *cmd & CMD1_TYPE_HIGH != 0 {
            return command_error();
        }
        rom_cop_dispatch(cmd)
    }
}

/// CMD1 type 9, in place of ROM 0xAADA.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aop_dispatch(cmd: *mut u16) {
    unsafe {
        if *cmd & CMD1_TYPE_HIGH != 0 {
            return command_error();
        }
        rom_aop_dispatch(cmd)
    }
}

/// CMD1 type 0xA, in place of ROM 0xAAFC.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aopw_dispatch(cmd: *mut u16) {
    unsafe {
        if *cmd & CMD1_TYPE_HIGH != 0 {
            return command_error();
        }
        rom_aopw_dispatch(cmd)
    }
}

/// The ROM routines on a host: each call counts.
#[cfg(not(target_arch = "msp430"))]
pub(crate) mod stub {
    use std::cell::Cell;

    thread_local!(pub static CALLS: Cell<u16> = const { Cell::new(0) });

    fn count() {
        CALLS.with(|c| c.set(c.get() + 1));
    }

    pub unsafe fn rom_eop_dispatch(_cmd: *mut u16) {
        count()
    }

    pub unsafe fn rom_sop_dispatch(_cmd: *mut u16) {
        count()
    }

    pub unsafe fn rom_cop_dispatch(_cmd: *mut u16) {
        count()
    }

    pub unsafe fn rom_aop_dispatch(_cmd: *mut u16) {
        count()
    }

    pub unsafe fn rom_aopw_dispatch(_cmd: *mut u16) {
        count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::{BUF, failed};
    use crate::mem::host;

    /// Runs `handler` on a command and gives whether the ROM routine ran
    /// and whether the command error is set.
    fn run(handler: unsafe extern "C" fn(*mut u16), words: &[u16]) -> (bool, bool) {
        host::poke(0x6af, &[0]);
        host::poke(BUF, words);
        stub::CALLS.with(|c| c.set(0));
        unsafe { handler(at(BUF)) };
        (stub::CALLS.with(|c| c.get()) == 1, failed())
    }

    #[test]
    fn eop_commands_without_a_table_entry() {
        let _mem = host::fresh();
        // ALM has 8 entries, module 4 none.
        host::poke(0x19a, &[0x98, 0xac, 0xbc, 0xe4, 0, 0x11c, 0x12a, 0x168]);
        host::poke(0x1ba, &[10, 8, 20, 28, 0, 7, 31, 25]);
        assert_eq!(run(eop_dispatch, &[0x8600, 0x2701]), (true, false));
        assert_eq!(run(eop_dispatch, &[0x8600, 0x2801]), (false, true));
        assert_eq!(run(eop_dispatch, &[0x8600, 0x8001]), (false, true));
        assert_eq!(run(eop_dispatch, &[0x8600, 0x5c01]), (false, true));
        assert_eq!(run(eop_dispatch, &[0x0600, 0xf901]), (false, true));
        // Type 0x16, which the mailbox takes for type 6.
        assert_eq!(run(eop_dispatch, &[0x9600, 0x2701]), (false, true));
    }

    #[test]
    fn types_with_bit_4() {
        let _mem = host::fresh();
        for handler in [cop_dispatch, aop_dispatch, aopw_dispatch] {
            assert_eq!(run(handler, &[0x0200, 0x0001, 0]), (true, false));
            assert_eq!(run(handler, &[0x9200, 0x0001]), (false, true));
        }
    }

    #[test]
    fn acknowledge_without_an_error() {
        let _mem = host::fresh();
        run(ctl_cmd_cmderr_ack, &[0x0600, 0xa000]);
        assert!(!failed());
        run(ctl_cmd_cmderr_ack, &[0x8600, 0xa001]);
        assert!(failed());
        run(ctl_cmd_cmderr_ack, &[0x0600, 0xa001, 0]);
        assert!(failed());
    }
}
