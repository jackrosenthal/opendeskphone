//! System: version and capability commands, and shared helpers.

use crate::cmd::{Cmd, command_error};
use crate::data::SYS_FLAGS0;
use crate::mem::{U32, ext_7e};
use crate::rom::{
    rom_alm_tick, rom_ctx_restore_switch, rom_run_module_list, rom_sys_read_chip_config,
    rom_task_select, rom_tick_a1f4, rom_tick_a19a, rom_tick_a254, rom_tick_e2ea, rom_tick_mailbox,
};

/// Version 17.104.
const VERSION: [u16; 2] = [0x11, 0x68];
const INTERNAL: u16 = 0x17;

/// `ECMD_VERS`, TST 0x06.
///
/// A read of one to three words gets the version.  A write or another
/// length is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tst_cmd_vers(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let len = c.len();
        if !c.is_read() || !(1..=3).contains(&len) {
            return command_error();
        }
        c.set(0, VERSION[0]);
        if len == 1 {
            return;
        }
        c.set(1, VERSION[1]);
        if len == 2 {
            return;
        }
        c.set(2, INTERNAL);
    }
}

/// `ECMD_CAPS`, TST 0x08.
///
/// A read of 1 to 18 words gets all 18 capability words in the buffer;
/// the mailbox sends as many as the host asked for.  A write or another
/// length is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tst_cmd_caps(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        if !c.is_read() || !(1..=18).contains(&c.len()) {
            return command_error();
        }
        // Bits 9..8 of the chip register scale the channel counts.
        let n = (ext_7e() >> 8) & 3;
        let hi = n << 9;
        c.set(0, 0x112);
        c.set(1, n + 0x800);
        c.set(2, 2 * n + 0x400);
        c.set(3, hi);
        c.set(4, 4);
        c.set(5, 0);
        c.set(6, 0x804);
        c.set(7, 0x404);
        c.set(8, 0x404);
        c.set(9, hi);
        c.set(10, 0);
        // The ROM routine has 0x8e0d here.
        c.set(11, 0x8e4c);
        c.set(12, hi + 2 * n);
        c.set(13, hi + 0xd);
        c.set(14, 0x1000);
        c.set(15, 0xfff);
        c.set(16, 0x100);
        c.set(17, 0x101);
    }
}

/// DC control command 0x0B, entry 11 of the table at 0x1A2:
/// no such command, so a command error, which keeps a read from answering
/// with stale words of the command buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_stub_return(_cmd: *mut u16) {
    unsafe { command_error() }
}

/// Add to a counter that sticks at the maximum.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn util_add32_sat(counter: *mut U32, n: u32) {
    unsafe {
        let old = (*counter).0;
        let new = old.wrapping_add(n);
        (*counter).0 = if new < old { u32::MAX } else { new };
    }
}

/// Hook 0x1C6: the periodic interrupt after ROM 0xA174 saved
/// the context.  The call of ROM 0xA7FC at the end does not return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_tick_isr_body() {
    unsafe {
        rom_tick_a19a();
        rom_tick_mailbox();
        rom_tick_a254();
        if *SYS_FLAGS0 & 0x8000 != 0 {
            rom_tick_a1f4();
        }
        rom_sys_read_chip_config();
        rom_alm_tick();
        rom_run_module_list();
        rom_tick_e2ea();
        rom_task_select();
        rom_ctx_restore_switch();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::*;
    use crate::mem::{at, host};

    #[test]
    fn version_by_length() {
        let _mem = host::fresh();
        run(tst_cmd_vers, READ, 1, &[]);
        assert_eq!((data(3), failed()), (vec![0x11, 0, 0], false));
        run(tst_cmd_vers, READ, 3, &[]);
        assert_eq!(
            (data(3), failed()),
            (vec![0x11, VERSION[1], INTERNAL], false)
        );
    }

    #[test]
    fn version_rejects_write_and_length() {
        for (cmd1, len) in [(WRITE, 2), (READ, 0), (READ, 4)] {
            let _mem = host::fresh();
            run(tst_cmd_vers, cmd1, len, &[]);
            assert_eq!((data(1), failed()), (vec![0], true));
        }
    }

    #[test]
    fn capabilities_scale_with_the_chip_register() {
        let _mem = host::fresh();
        unsafe { host::EXT_7E = 0xf2ff };
        run(tst_cmd_caps, READ, 18, &[]);
        assert!(!failed());
        assert_eq!(
            data(19),
            [
                0x112, 0x802, 0x404, 0x400, 4, 0, 0x804, 0x404, 0x404, 0x400, 0, 0x8e4c, 0x404,
                0x40d, 0x1000, 0xfff, 0x100, 0x101, 0
            ]
        );
    }

    #[test]
    fn capabilities_reject_write_and_length() {
        for (cmd1, len) in [(WRITE, 18), (READ, 0), (READ, 19)] {
            let _mem = host::fresh();
            run(tst_cmd_caps, cmd1, len, &[]);
            assert_eq!((data(1), failed()), (vec![0], true));
        }
    }

    #[test]
    fn counter_sticks_at_the_maximum() {
        let _mem = host::fresh();
        let p = at::<U32>(0x4501);
        host::poke(0x4501, &[0xfffe, 0xffff]);
        unsafe { util_add32_sat(p, 1) };
        assert_eq!(host::peeks(0x4501, 2), [0xffff, 0xffff]);
        unsafe { util_add32_sat(p, 5) };
        assert_eq!(host::peeks(0x4501, 2), [0xffff, 0xffff]);
        host::poke(0x4501, &[0xffff, 0x0001]);
        unsafe { util_add32_sat(p, 3) };
        assert_eq!(host::peeks(0x4501, 2), [2, 2]);
    }

    #[test]
    fn interrupt_body_runs_the_test_routine_with_bit_15() {
        use crate::rom::host::{Call, take};
        let _mem = host::fresh();
        for flags in [0x7fff, 0x8000] {
            take();
            host::poke(0x6a, &[flags]);
            unsafe { sys_tick_isr_body() };
            let test = take().contains(&Call::Routine("rom_tick_a1f4"));
            assert_eq!(test, flags == 0x8000);
        }
    }
}
