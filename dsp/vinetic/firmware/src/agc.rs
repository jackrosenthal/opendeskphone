//! AGC.

use core::mem::offset_of;
use core::ptr::null_mut;

use crate::cmd::{Cmd, command_error};
use crate::data::{
    AGC_CMD_WORD, AGC_COEF, AGC_MEM_TBL, AgcCoef, CHANNELS, COD_OBJ_A_PTRS, COD_OBJ_B_PTRS,
};
use crate::mem::{Ptr, U32};
use crate::rom::{agc_coef_init, agc_init, agc_process, stage_bypass};

/// A coder channel's object of the encoder or the decoder tick, as far as
/// the AGC command goes.
#[repr(C)]
pub struct CodObj {
    _0: [u16; 3],
    /// The AGC's stage, a code pointer.
    pub agc_stage: U32,
    /// The channel's `AgcCoef` while the AGC runs, else null.
    pub agc_arg: Ptr<AgcCoef>,
    /// Bit 15: the coder channel is enabled.
    pub ctrl: u16,
}

const _: () = assert!(offset_of!(CodObj, agc_arg) == 2 * 5);

const EN: u16 = 0x8000;
/// The AGC works on the decoder's side.
const DEC: u16 = 0x4000;
/// The AGC resource.
const RES: u16 = 0xf;

/// The first AGC stage, as a code pointer.
#[cfg(target_arch = "msp430")]
fn agc_stage() -> u32 {
    agc_stage_first as *const () as usize as u32
}

#[cfg(not(target_arch = "msp430"))]
fn agc_stage() -> u32 {
    0x238e
}

/// The first AGC stage after the enable, which starts the
/// AGC from the record and lets the sample pass.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn agc_stage_first(
    record: *mut AgcCoef,
    _input: *mut u16,
    _output: *mut u16,
) -> u32 {
    unsafe { agc_init(record) };
    agc_stage_run as *const () as usize as u32
}

/// The AGC stage that takes the sample at `input` to
/// `output`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn agc_stage_run(
    record: *mut AgcCoef,
    input: *mut u16,
    output: *mut u16,
) -> u32 {
    unsafe { agc_process(record, input, output) };
    agc_stage_run as *const () as usize as u32
}

unsafe fn set_stage(obj: *mut CodObj, stage: u32, arg: *mut AgcCoef) {
    unsafe {
        (*obj).agc_stage = U32(stage);
        (*obj).agc_arg.set(arg);
    }
}

/// At the start: every AGC disabled.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn agc_clear_cfg() {
    unsafe { crate::jb::zero_words(AGC_CMD_WORD.cast(), CHANNELS as u16) }
}

/// At the start: the default coefficients of every channel.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn agc_init_coef_records() {
    unsafe {
        for ch in 0..CHANNELS {
            agc_coef_init((&raw mut (*AGC_COEF)[ch]).cast());
        }
    }
}

/// `ECMD_COD_AGC`, COD 0x03; `cod_cmd_ch` calls the handler
/// too, to stop the AGC of a channel.
///
/// A read returns the stored word.  A write stores the word, after acting
/// on EN of the stored and of the new word:
///
/// - **Both 0:** no more.
/// - **1 to 0:** puts the bypass stage into both objects of the channel.
///   A resource other than the stored one is a command error.
/// - **0 to 1:** needs the coder channel running and enabled, and a
///   resource of 0 to 3.  Puts the AGC stage into the encoder's object,
///   or with bit 14 the decoder's, and the address of the resource's
///   memory into the channel's `AgcCoef`.
/// - **Both 1:** needs the coder channel enabled and the same resource
///   and side.
///
/// A write of another length than one, or a read of more than one word,
/// is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_agc(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let ch = c.channel();
        let stored = &raw mut (*AGC_CMD_WORD)[ch];
        if c.is_read() {
            if !c.read_fits(1) {
                return;
            }
            return c.set(0, *stored);
        }
        if c.len() != 1 {
            return command_error();
        }
        let new = c.get(0);
        let old = *stored;
        let enc = (*COD_OBJ_A_PTRS)[ch].get();
        if new & EN == 0 {
            if old & EN != 0 {
                if (new ^ old) & RES != 0 {
                    return command_error();
                }
                set_stage(enc, stage_bypass(), null_mut());
                set_stage((*COD_OBJ_B_PTRS)[ch].get(), stage_bypass(), null_mut());
            }
        } else {
            if (*COD_OBJ_A_PTRS)[ch].is_null() || (*enc).ctrl & EN == 0 {
                return command_error();
            }
            if old & EN != 0 {
                if (new ^ old) & (DEC | RES) != 0 {
                    return command_error();
                }
            } else {
                let res = new & RES;
                if res >= 4 {
                    return command_error();
                }
                let coef = &raw mut (*AGC_COEF)[ch];
                let obj = if new & DEC != 0 {
                    (*COD_OBJ_B_PTRS)[ch].get()
                } else {
                    enc
                };
                set_stage(obj, agc_stage(), coef);
                (*coef).state = *AGC_MEM_TBL.add(res as usize);
            }
        }
        *stored = new;
    }
}

/// `ECMD_AGC_COEF`, RES 0x0F.
///
/// Five coefficient words of the channel, written or read.  A write of
/// another length, or a read of more words, is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn res_cmd_agc_coef(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let coef = (&raw mut (*AGC_COEF)[c.channel()].coef).cast::<u16>();
        // The command buffer is apart from the coefficients, which lets
        // the compiler move the words without a wait between them.
        if c.is_read() {
            if !c.read_fits(5) {
                return;
            }
            core::ptr::copy_nonoverlapping(coef, cmd.add(2), 5);
        } else if c.len() != 5 {
            command_error();
        } else {
            core::ptr::copy_nonoverlapping(cmd.add(2), coef, 5);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::*;
    use crate::mem::host;

    /// Channel 2: the stored word, the record, and the two objects.
    const WORD: u16 = 0x42e9 + 2;
    const COEF: u16 = 0x43bd + 12;
    const ENC: u16 = 0x3100;
    const DEC_OBJ: u16 = 0x3200;

    /// Objects of an enabled coder channel 2, and the memory table.
    fn setup() {
        host::poke(0x43de + 2, &[ENC]);
        host::poke(0x43ec + 2, &[DEC_OBJ]);
        host::poke(ENC + 6, &[0x8000]);
        host::poke(0xb4a2, &[0x4e57, 0x4e63, 0x4e6f, 0x4e7b]);
    }

    /// Stage and argument of an object.
    fn stage(obj: u16) -> (u32, u16) {
        let w = host::peeks(obj + 3, 3);
        (u32::from(w[1]) << 16 | u32::from(w[0]), w[2])
    }

    #[test]
    fn round_trip_on_one_channel() {
        let _mem = host::fresh();
        run(res_cmd_agc_coef, WRITE | 2, 5, &[1, 2, 3, 4, 5]);
        assert_eq!(host::peeks(0x43bd + 12, 7), [0, 1, 2, 3, 4, 5, 0]);
        run(res_cmd_agc_coef, READ | 2, 5, &[0; 5]);
        assert_eq!(data(6), [1, 2, 3, 4, 5, 0]);
    }

    #[test]
    fn disabled_word_is_stored_and_read() {
        let _mem = host::fresh();
        setup();
        run(cod_cmd_agc, WRITE | 2, 1, &[0x4003]);
        assert_eq!(host::peeks(WORD - 1, 3), [0, 0x4003, 0]);
        assert_eq!(
            (stage(ENC), stage(DEC_OBJ), failed()),
            ((0, 0), (0, 0), false)
        );
        assert_eq!(host::peek(COEF), 0);
        run(cod_cmd_agc, READ | 2, 1, &[0]);
        assert_eq!(data(1), [0x4003]);
    }

    #[test]
    fn enable_on_the_encoder_side() {
        let _mem = host::fresh();
        setup();
        run(cod_cmd_agc, WRITE | 2, 1, &[0x8001]);
        assert_eq!((host::peek(WORD), failed()), (0x8001, false));
        assert_eq!((stage(ENC), stage(DEC_OBJ)), ((0x238e, COEF), (0, 0)));
        assert_eq!(host::peek(COEF), 0x4e63);
    }

    #[test]
    fn enable_on_the_decoder_side() {
        let _mem = host::fresh();
        setup();
        run(cod_cmd_agc, WRITE | 2, 1, &[0xc003]);
        assert_eq!((host::peek(WORD), failed()), (0xc003, false));
        assert_eq!((stage(ENC), stage(DEC_OBJ)), ((0, 0), (0x238e, COEF)));
        assert_eq!(host::peek(COEF), 0x4e7b);
    }

    #[test]
    fn enable_needs_the_coder_channel() {
        let _mem = host::fresh();
        setup();
        host::poke(ENC + 6, &[0x7fff]);
        run(cod_cmd_agc, WRITE | 2, 1, &[0x8001]);
        assert_eq!((host::peek(WORD), stage(ENC), failed()), (0, (0, 0), true));
    }

    #[test]
    fn enable_needs_a_running_channel() {
        let _mem = host::fresh();
        setup();
        host::poke(0x43de + 2, &[0]);
        host::poke(6, &[0x8000]);
        run(cod_cmd_agc, WRITE | 2, 1, &[0x8001]);
        assert_eq!((host::peek(WORD), failed()), (0, true));
    }

    #[test]
    fn enable_takes_a_resource_past_the_table() {
        let _mem = host::fresh();
        setup();
        host::poke(0xb4a2 + 9, &[0x1234]);
        run(cod_cmd_agc, WRITE | 2, 1, &[0x8009]);
        assert!(failed());
        assert_eq!(host::peek(COEF), 0);
    }

    #[test]
    fn running_agc_keeps_resource_and_side() {
        let _mem = host::fresh();
        setup();
        host::poke(WORD, &[0x8001]);
        run(cod_cmd_agc, WRITE | 2, 1, &[0xa031]);
        assert_eq!(
            (host::peek(WORD), stage(ENC), failed()),
            (0xa031, (0, 0), false)
        );
        for word in [0x8002, 0xc001] {
            host::poke(0x6af, &[0]);
            run(cod_cmd_agc, WRITE | 2, 1, &[word]);
            assert_eq!((host::peek(WORD), failed()), (0xa031, true));
        }
        host::poke(0x6af, &[0]);
        host::poke(ENC + 6, &[0]);
        run(cod_cmd_agc, WRITE | 2, 1, &[0xa031]);
        assert!(failed());
    }

    #[test]
    fn disable_bypasses_both_sides() {
        let _mem = host::fresh();
        setup();
        host::poke(WORD, &[0xc001]);
        host::poke(ENC + 3, &[1, 1, 1]);
        host::poke(DEC_OBJ + 3, &[0x238e, 0, COEF]);
        // The side bit may differ; the resource may not.
        run(cod_cmd_agc, WRITE | 2, 1, &[0x0002]);
        assert_eq!(
            (host::peek(WORD), stage(DEC_OBJ), failed()),
            (0xc001, (0x238e, COEF), true)
        );
        host::poke(0x6af, &[0]);
        run(cod_cmd_agc, WRITE | 2, 1, &[0x0001]);
        assert_eq!((host::peek(WORD), failed()), (1, false));
        assert_eq!((stage(ENC), stage(DEC_OBJ)), ((0xb51c, 0), (0xb51c, 0)));
    }

    #[test]
    fn write_of_another_length_is_refused() {
        for (handler, len) in [
            (cod_cmd_agc as unsafe extern "C" fn(*mut u16), 0),
            (cod_cmd_agc, 2),
            (res_cmd_agc_coef, 4),
            (res_cmd_agc_coef, 6),
        ] {
            let _mem = host::fresh();
            run(handler, WRITE | 1, len, &[0x8001; 8]);
            assert!(failed());
        }
    }
}
