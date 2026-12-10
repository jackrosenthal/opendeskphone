//! Coder glue.

use core::ptr::null_mut;

use crate::cmd::{Cmd, command_error};
use crate::data::{DecCtrl, FRAME_SCRATCH, VAD_COEFS};
use crate::jb_put::jb_node_alloc;
use crate::jb_store::jb_frame_store_write;
use crate::mem::{addr, at};
use crate::rom::{cng_init, cng_run, vad_init, vad_run};
use crate::rtp::EncCtrl;
use crate::sample_coders::{coder_inst, dec_plc_init_once, learn, pcm};
use crate::tick::{EncTick, NO_SID};

/// `ECMD_VAD_COEFF`, RES 0x1B.
///
/// The four coefficient words, written or read.  A write of another
/// length, or a read of more words, is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn res_cmd_vad_coef(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let coefs = VAD_COEFS.cast::<u16>();
        // The command buffer is apart from the coefficients, which lets
        // the compiler move the words without a wait between them.
        if c.is_read() {
            if !c.read_fits(4) {
                return;
            }
            core::ptr::copy_nonoverlapping(coefs, cmd.add(2), 4);
        } else if c.len() != 4 {
            command_error();
        } else {
            core::ptr::copy_nonoverlapping(cmd.add(2), coefs, 4);
        }
    }
}

/// The coefficients of `ECMD_VAD_COEFF` at boot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vad_coef_init() {
    unsafe { *VAD_COEFS = [0x102a, 0x7f06, 0x8882, 0x8528] }
}

/// Set up the VAD instance `inst` with its history at
/// `history`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vad_inst_init(inst: *mut u16, history: *mut u16) {
    unsafe {
        let state = addr(inst) + 0xd;
        *inst = state;
        *inst.add(1) = addr(history);
        *inst.add(2) = state + 0x138;
        *inst.add(3) = addr(history) + 0xd;
        *inst.add(9) = 0xa;
        *inst.add(0xa) = 0x280;
        *inst.add(0xb) = 0;
        vad_init(inst);
    }
}

/// Set up the comfort noise generator in the decoder's
/// coder instance.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cng_inst_init(ctx: *mut DecCtrl) {
    unsafe {
        let inst = coder_inst(ctx);
        *inst = addr(inst) + 3;
        *inst.add(1) = addr(inst) + 3 + 0x1b;
        cng_init(inst);
    }
}

/// Bit 0 of `EncTick::options`: silence compression.  Bit 2: the VAD's
/// option word 9 is 10, else 0.
const VAD: u16 = 1;
const VAD_OPTION: u16 = 4;

/// The VAD and SID step of a G.711 or G.726 frame, with the
/// instance `inst`, its history at `history`, and the frame's payload at
/// `out`.  The instance starts over when silence compression is off and
/// when the encoder type comes from another family.  Without silence
/// compression, and after a silent frame, `NO_SID` is set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_g711_vad_frame(
    ctx: *mut EncCtrl,
    inst: *mut u16,
    out: *mut u16,
    history: *mut u16,
) {
    unsafe {
        let enc = at::<EncTick>((*ctx).mem);
        if (*enc).options & VAD == 0 {
            vad_inst_init(inst, history);
            (*enc).flags |= NO_SID;
            return;
        }
        let prev = (*enc).last_type;
        if prev as i16 >> 1 == 0 || prev >> 2 != (*enc).enc_type >> 2 {
            vad_inst_init(inst, history);
        }
        *inst.add(9) = if (*enc).options & VAD_OPTION != 0 {
            0xa
        } else {
            0
        };
        *inst.add(8) = (*enc).frame_samples;
        vad_run(inst, (*enc).frame.get(), out);
        if *inst.add(0xc) == 0 {
            (*enc).flags |= NO_SID;
        }
    }
}

/// Bytes of a comfort noise payload that the receiver takes.
const NOISE_BYTES: core::ops::RangeInclusive<u16> = 1..=20;

/// The packet function of comfort noise.  Stores a payload
/// of 1 to 20 bytes as a frame of one node: the byte count less one, then
/// the payload.  Reports in `rx_error`: 3 for another length, 1 without a
/// free node.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cn_put_frame(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let len = (*jb).payload_len;
        if !NOISE_BYTES.contains(&len) {
            (*jb).rx_error = 3;
            return;
        }
        if jb_node_alloc(jb, (*jb).free.get()) != 0 {
            (*jb).rx_error = 1;
            return;
        }
        let node = (*jb).free.get();
        (*jb).free.set((*node).next.get());
        (*jb).frame_samples = 0;
        (*node).slot_len = (*node).slot_len & 0xff00 | 0x28;
        (*node).next.set(null_mut());
        let scratch = FRAME_SCRATCH.cast::<u16>();
        let words = len.div_ceil(2);
        *scratch = len - 1;
        core::ptr::copy_nonoverlapping((*jb).payload.get(), scratch.add(1), words as usize);
        jb_frame_store_write(scratch, (*node).slot_len >> 8, (*ctx).channel, words + 1);
        (*jb).frame_kind = 0;
    }
}

/// Comfort noise from the SID frame: the count of
/// coefficients (10 at most), then the payload.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cn_decode_frame(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let frame = (*jb).frame.get();
        dec_plc_init_once(ctx);
        if (*jb).after_noise == 0 || (*frame).prev_coder != (*frame).coder {
            cng_inst_init(ctx);
        }
        let inst = coder_inst(ctx);
        let sid = (&raw const (*frame).payload).cast::<u16>();
        *inst.add(2) = (*sid as i16).min(10) as u16;
        cng_run(inst, sid.add(1), pcm(frame), (*frame).samples);
        learn(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::*;
    use crate::mem::host;

    #[test]
    fn round_trip() {
        let _mem = host::fresh();
        run(res_cmd_vad_coef, WRITE, 4, &[1, 2, 3, 4]);
        assert_eq!(host::peeks(0xc75, 5), [1, 2, 3, 4, 0]);
        run(res_cmd_vad_coef, READ, 4, &[0; 4]);
        assert_eq!(data(5), [1, 2, 3, 4, 0]);
    }

    #[test]
    fn short_write_is_refused() {
        let _mem = host::fresh();
        run(res_cmd_vad_coef, WRITE | 1, 3, &[0x8001; 8]);
        assert!(failed());
    }
}
