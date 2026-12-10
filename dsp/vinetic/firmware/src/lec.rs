//! Line echo canceller: the near-end LEC commands.

use core::mem::offset_of;
use core::ptr::null_mut;

use crate::cmd::{Cmd, command_error};
use crate::data::{
    ALM_CH, ALM_CH_CMD, ALM_NEARLEC_SHADOW, CHANNELS, CMD_ERR_FLAGS, LEC_MEM_PTR_TBL, LEC_RES,
    LEC_START_TICK, PCM_CH, PCM_CH_CMD, PCM_NEARLEC_SHADOW, SYS_FLAGS0,
};
use crate::mem::{Ptr, U32, at};
use crate::rom::{cmd_check_channel_resource, code_ptr, stage_bypass};

/// A LEC resource.
#[repr(C)]
pub struct Lec {
    _0: [u16; 3],
    /// Addresses of the two memory blocks, from `LEC_MEM_PTR_TBL`.
    pub mem: [u16; 2],
    /// 0x5800 from every command for an enabled LEC.
    pub word5: u16,
    /// Bits 12..4 are the command word's.
    pub cfg: u16,
    /// The number of the resource.
    pub number: u16,
    _8: [u16; 0x35],
}

const _: () = assert!(offset_of!(Lec, cfg) == 2 * 6 && size_of::<Lec>() == 2 * 0x3d);

const EN: u16 = 0x8000;
/// A gain of 1.0.
const GAIN_ONE: u16 = 0x800;
/// The LEC resource.
const RES: u16 = 3;
/// Word of a PCM or analog channel's record with the LEC stage, a code
/// pointer.
const REC_STAGE: usize = 3;
/// Word of the record that points at the channel's `Lec`.
const PCM_REC_LEC: usize = 6;
const ALM_REC_LEC: usize = 7;

/// As a code pointer.
#[cfg(target_arch = "msp430")]
fn lec_stage() -> u32 {
    unsafe extern "C" {
        fn lec_stage_start();
    }
    lec_stage_start as usize as u32
}

#[cfg(not(target_arch = "msp430"))]
fn lec_stage() -> u32 {
    0x5da8
}

/// `ECMD_PCM_NEARLEC`, PCM 0x02.
///
/// The data word has EN in bit 15 and the LEC resource in bits 1..0.  A
/// read returns the word.  The ROM's check makes a command error of a
/// write that enables the LEC with the channel disabled, and of one that
/// changes the resource of an enabled LEC.
///
/// - **EN changes:** the channel's record gets the LEC stage and the
///   resource, or the bypass stage and 0.
/// - **EN 1, also on a read:** the resource gets its memory blocks, 0x5800
///   in word 5, bits 12..4 of the data word, and its number.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pcm_cmd_nearlec(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        if c.len() != 1 {
            return command_error();
        }
        let rec = cmd_check_channel_resource(
            cmd,
            PCM_CH,
            PCM_NEARLEC_SHADOW,
            PCM_CH_CMD,
            4,
            8,
            3,
            5,
            7,
            11,
        );
        // For a read, the ROM made the stored word the data word.
        if c.is_read() {
            return;
        }
        let shadow = PCM_NEARLEC_SHADOW.add((*cmd & 7) as usize);
        apply(cmd, rec, shadow, rec.add(PCM_REC_LEC).cast())
    }
}

/// `ECMD_ALM_NEARLEC`, ALM 0x02: as `pcm_cmd_nearlec` for
/// the two analog channels.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn alm_cmd_nearlec(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        if c.len() != 1 {
            return command_error();
        }
        let rec = cmd_check_channel_resource(
            cmd,
            ALM_CH,
            ALM_NEARLEC_SHADOW,
            ALM_CH_CMD,
            4,
            2,
            3,
            4,
            1,
            10,
        );
        // For a read, the ROM made the stored word the data word.
        if c.is_read() {
            return;
        }
        let shadow = ALM_NEARLEC_SHADOW.add((*cmd & 1) as usize);
        apply(cmd, rec, shadow, rec.add(ALM_REC_LEC).cast())
    }
}

/// The part after the ROM's check: `rec` is the channel's record,
/// `shadow` its stored word, and `rec_lec` the record's word for the LEC.
#[inline(never)]
unsafe fn apply(cmd: *mut u16, rec: *mut u16, shadow: *mut u16, rec_lec: *mut Ptr<Lec>) {
    unsafe {
        if *CMD_ERR_FLAGS & 0x100 != 0 {
            return;
        }
        let word = *cmd.add(2);
        let resource = (word & RES) as usize;
        if (word ^ *shadow) & EN != 0 {
            let (lec, stage) = if word & EN != 0 {
                (LEC_RES.cast::<Lec>().add(resource), lec_stage())
            } else {
                (null_mut(), stage_bypass())
            };
            (*rec_lec).set(lec);
            *rec.add(REC_STAGE).cast::<U32>() = U32(stage);
        }
        *shadow = word;
        if word & EN == 0 {
            return;
        }
        let lec = (*rec_lec).get();
        (*lec).mem = *LEC_MEM_PTR_TBL.cast::<[u16; 2]>().add(resource);
        (*lec).word5 = 0x5800;
        (*lec).cfg = (*lec).cfg & 0xe00f | word & 0x1ff0;
        (*lec).number = resource as u16;
    }
}

// The ROM routines and the kernels take the canceller's state from word 3
// of `Lec` on: the two memory blocks, word 5, `cfg`, and `number`.
#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (H) ROM 0x1E296: the default parameters of the state.
    fn lec_set_default_params(state: *mut u16);
    /// (H) ROM 0x1E538: the first run of a canceller, in data page 2.
    fn lec_first_run_init(state: *mut u16);
    /// (M) ROM 0x1E3FC: clears the delay lines.
    fn lec_clear_delay_lines(state: *mut u16);
    /// (M) ROM 0x1E57A: the non-linear processor on the canceller's output
    /// `out`, with words 0x4E and 0x13 of the second memory block; the
    /// result is the output sample.
    fn lec_nlp(state: *mut u16, near: u16, mem_4e: u16, far: u16, out: u16, mem_13: u16) -> u16;
    /// The near-end FIR and the adaptation.
    fn lec_nlec_fir_adapt(state: *mut u16, near: u16) -> u16;
    /// The window-based canceller's sample.
    fn lec_wlec_sample_kernel(state: *mut u16, near: u16, far: u16, flag: u16, fir: u16) -> u16;
}

#[cfg(not(target_arch = "msp430"))]
use host::*;

/// Models that record the calls, for tests.
#[cfg(not(target_arch = "msp430"))]
pub mod host {
    use std::sync::Mutex;

    pub static CALLS: Mutex<Vec<(&str, u16)>> = Mutex::new(Vec::new());

    fn record(name: &'static str, state: *mut u16) {
        let addr = crate::mem::addr(state);
        CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((name, addr));
    }

    pub unsafe fn lec_set_default_params(state: *mut u16) {
        record("defaults", state);
    }
    pub unsafe fn lec_first_run_init(state: *mut u16) {
        record("first run", state);
    }
    pub unsafe fn lec_clear_delay_lines(state: *mut u16) {
        record("clear", state);
    }
    pub unsafe fn lec_nlp(state: *mut u16, near: u16, _: u16, _: u16, out: u16, _: u16) -> u16 {
        record("nlp", state);
        near ^ out
    }
    pub unsafe fn lec_nlec_fir_adapt(state: *mut u16, near: u16) -> u16 {
        record("fir", state);
        near.wrapping_add(1)
    }
    pub unsafe fn lec_wlec_sample_kernel(
        state: *mut u16,
        near: u16,
        _: u16,
        _: u16,
        fir: u16,
    ) -> u16 {
        record("wlec", state);
        near.wrapping_add(fir)
    }
}

/// From the firmware's start: the defaults of the four
/// cancellers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lec_init_all() {
    unsafe {
        for n in 0..CHANNELS {
            lec_init_one(LEC_RES.cast::<Lec>().add(n));
        }
    }
}

/// The defaults of one canceller: the three gains 1.0, the
/// ROM's parameters, and 0xFD00 in word 0x24, where the ROM puts 0x8000.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lec_init_one(lec: *mut Lec) {
    unsafe {
        let w = lec.cast::<u16>();
        *w = GAIN_ONE;
        *w.add(1) = GAIN_ONE;
        *w.add(2) = GAIN_ONE;
        lec_set_default_params(w.add(3));
        *w.add(0x24) = 0xfd00;
    }
}

/// The LEC stage of a PCM or analog channel until the
/// canceller's first run.  The cancellers start one per tick of
/// `LEC_START_TICK`, by their numbers modulo 4, or all at once with bit
/// 14 of `SYS_FLAGS0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lec_stage_start(lec: *mut Lec) -> u32 {
    unsafe {
        if *SYS_FLAGS0 & 1 << 14 == 0 {
            let tick = (*LEC_START_TICK).0;
            (*LEC_START_TICK).0 = tick.wrapping_add(1);
            if tick as u16 & 3 != (*lec).number {
                return lec_stage();
            }
        }
        lec_first_run_init(lec.cast::<u16>().add(3));
        code_ptr!(lec_stage_run)
    }
}

/// A sample times a gain of `GAIN_ONE` for 1.0, saturated.
fn apply_gain(sample: u16, gain: u16) -> u16 {
    // The product of a signed and an unsigned word fits 32 bits; bits 26
    // to 11 are the result, saturated.
    let product = (sample as i16 as i32) * (gain as i32);
    (product >> 11).clamp(-0x8000, 0x7fff) as u16
}

/// The LEC stage after the first run, on the near-end
/// sample at `near` and the far-end sample at `far`, whose word gets the
/// canceller's output.  The three gains of `Lec` scale the two inputs and
/// the output.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lec_stage_run(lec: *mut Lec, near: *mut u16, far: *mut u16) -> u32 {
    unsafe {
        let w = lec.cast::<u16>();
        *near = apply_gain(*near, *w);
        *far = apply_gain(*far, *w.add(1));
        lec_process_sample(w.add(3), near, far);
        *far = apply_gain(*far, *w.add(2));
        code_ptr!(lec_stage_run)
    }
}

/// One sample of the canceller with the state at `state`,
/// in data page 2 (`bindings.toml`): the near-end FIR, the window-based
/// canceller, and with bit 6 of `cfg` the non-linear processor.  The
/// output goes to `far`.  The delay lines start over after 0x320 in word
/// 13 of the second memory block.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lec_process_sample(state: *mut u16, near: *mut u16, far: *mut u16) {
    unsafe {
        let mem = at::<u16>(*state.add(1));
        let far_in = *far;
        let near_in = *near;
        if *mem.add(13) as i16 > 0x320 {
            lec_clear_delay_lines(state);
        }
        let fir = lec_nlec_fir_adapt(state, near_in);
        let flag = *state.add(3) & 0x80;
        let out = lec_wlec_sample_kernel(state, near_in, far_in, flag, fir);
        let result = if *state.add(3) & 0x40 == 0 {
            out
        } else {
            let near = if *state.add(0x18) == 0 { 0 } else { near_in };
            lec_nlp(state, near, *mem.add(0x4e), far_in, out, *mem.add(0x13))
        };
        *far = result;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::*;
    use crate::mem::host;

    const PCM_SHADOW: u16 = 0x53;
    /// Record of PCM channel 5.
    const REC: u16 = 0x8c5 + 5 * 11;
    /// LEC resource 2.
    const LEC: u16 = 0x73b + 2 * 0x3d;

    /// Enable PCM channel 5 and name the memory of resource 2.
    fn setup() {
        host::poke(0x2b + 5 * 5, &[0x8000]);
        host::poke(0x28c + 2 * 2, &[0x1111, 0x2222]);
    }

    fn stage(rec: u16) -> u32 {
        let w = host::peeks(rec + 3, 2);
        u32::from(w[1]) << 16 | u32::from(w[0])
    }

    #[test]
    fn write_without_enable_stores_the_word_only() {
        let _mem = host::fresh();
        run(pcm_cmd_nearlec, WRITE | 5, 1, &[0x1232]);
        assert_eq!((host::peek(PCM_SHADOW + 5), failed()), (0x1232, false));
        assert_eq!(host::peeks(REC, 11), [0; 11]);
        assert_eq!(host::peeks(LEC, 8), [0; 8]);
        run(pcm_cmd_nearlec, READ | 5, 1, &[0]);
        assert_eq!((data(1), failed()), (vec![0x1232], false));
        assert_eq!(host::peeks(REC, 11), [0; 11]);
    }

    #[test]
    fn enable_and_disable() {
        let _mem = host::fresh();
        setup();
        host::poke(LEC + 6, &[0xffff]);
        run(pcm_cmd_nearlec, WRITE | 5, 1, &[0x9552]);
        assert!(!failed());
        assert_eq!(host::peek(PCM_SHADOW + 5), 0x9552);
        assert_eq!((stage(REC), host::peek(REC + 6)), (0x5da8, LEC));
        assert_eq!(host::peeks(LEC + 3, 5), [0x1111, 0x2222, 0x5800, 0xf55f, 2]);
        // A read leaves the resource alone.
        host::poke(LEC + 3, &[0, 0, 0, 0x155f, 0]);
        run(pcm_cmd_nearlec, READ | 5, 1, &[0]);
        assert_eq!((data(1), failed()), (vec![0x9552], false));
        assert_eq!(host::peeks(LEC + 3, 5), [0, 0, 0, 0x155f, 0]);
        // Disabling takes another resource number.
        host::poke(LEC + 3, &[0; 5]);
        run(pcm_cmd_nearlec, WRITE | 5, 1, &[0x0001]);
        assert_eq!((host::peek(PCM_SHADOW + 5), failed()), (1, false));
        assert_eq!((stage(REC), host::peek(REC + 6)), (0xb51c, 0));
        assert_eq!(host::peeks(LEC + 3, 5), [0; 5]);
    }

    #[test]
    fn enable_needs_the_channel() {
        let _mem = host::fresh();
        run(pcm_cmd_nearlec, WRITE | 5, 1, &[0x8002]);
        assert!(failed());
        assert_eq!((host::peek(PCM_SHADOW + 5), stage(REC)), (0, 0));
    }

    #[test]
    fn running_lec_keeps_its_resource() {
        let _mem = host::fresh();
        setup();
        run(pcm_cmd_nearlec, WRITE | 5, 1, &[0x8002]);
        run(pcm_cmd_nearlec, WRITE | 5, 1, &[0x8003]);
        assert!(failed());
        assert_eq!(
            (host::peek(PCM_SHADOW + 5), host::peek(REC + 6)),
            (0x8002, LEC)
        );
    }

    #[test]
    fn analog_channel() {
        let _mem = host::fresh();
        host::poke(0x5c + 4, &[0x8000]);
        host::poke(0x28c + 2 * 3, &[0x3333, 0x4444]);
        let rec = 0x92d + 10;
        let lec = 0x73b + 3 * 0x3d;
        run(alm_cmd_nearlec, WRITE | 1, 1, &[0x8013]);
        assert!(!failed());
        assert_eq!(host::peeks(0x64, 2), [0, 0x8013]);
        assert_eq!((stage(rec), host::peek(rec + 7)), (0x5da8, lec));
        assert_eq!(host::peeks(lec + 3, 5), [0x3333, 0x4444, 0x5800, 0x10, 3]);
        run(alm_cmd_nearlec, READ | 1, 1, &[0]);
        assert_eq!(data(1), [0x8013]);
    }

    #[test]
    fn short_write_is_refused() {
        for (handler, len) in [
            (pcm_cmd_nearlec as unsafe extern "C" fn(*mut u16), 0),
            (alm_cmd_nearlec, 0),
        ] {
            let _mem = host::fresh();
            run(handler, WRITE | 1, len, &[0x8001; 8]);
            assert!(failed());
        }
    }
}
