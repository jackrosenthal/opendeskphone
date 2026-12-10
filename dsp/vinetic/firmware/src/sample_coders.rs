//! Glue of the sample coders G.711 and G.726, and the decoder's packet
//! loss concealment.
//!
//! The decoder's frame functions take the decoder control block; the
//! decoder writes linear samples behind the frame, at `pcm`.  The decoder
//! memory block holds the concealment's block of addresses at word 0, its
//! state at word 4, and the instance of the current coder at word 0x19E.

use crate::data::DecCtrl;
use crate::glue::{cng_inst_init, cod_cn_decode_frame, cod_g711_vad_frame};
use crate::jb::DecFrame;
use crate::mem::{addr, at};
use crate::rom::{
    g711_compress, g711_expand, g711_expand_one, g726_decode_block, g726_init, plc_add_frame,
    plc_conceal, plc_init,
};
use crate::rtp::EncCtrl;
use crate::tick::{EncTick, MORE, NO_SID, RESTART, SID, SID_ALWAYS};

/// Bit 12 of `DecCtrl::cmd_word1`: packet loss concealment.
pub const PLC: u16 = 0x1000;
/// Bit 13 of `DecCtrl::cmd_word1`: comfort noise from SID frames.
pub const CNG: u16 = 0x2000;
/// `DecFrame::kind` of a lost frame and of a comfort noise frame.
pub const LOST: u16 = 0xffff;
pub const NOISE: u16 = 0;
/// The concealment makes this many samples at a time.
const CONCEAL: u16 = 40;
/// Address of the expansion table of G.711 in data memory; u-law starts
/// 0x80 words in.
const EXPAND_TABLE: u16 = 0x80b3;

/// The decoder's output samples.
pub fn pcm(frame: *mut DecFrame) -> *mut u16 {
    unsafe { frame.cast::<u16>().add(0x2c) }
}

/// Concealed samples that wait to be played, behind the output.
fn concealed(frame: *mut DecFrame) -> *mut u16 {
    unsafe { pcm(frame).add(0x1f4) }
}

/// The instance of the decoder's coder in the decoder memory block.
pub unsafe fn coder_inst(ctx: *mut DecCtrl) -> *mut u16 {
    unsafe { (*ctx).mem.get().cast::<u16>().add(0x19e) }
}

/// `count` silent samples.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dec_zero_pcm_buf(ctx: *mut DecCtrl, count: u16) {
    unsafe { pcm((*(*ctx).jb.get()).frame.get()).write_bytes(0, count as usize) }
}

/// Set up the concealment once per channel start: the
/// jitter buffer state then holds the block's address.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dec_plc_init_once(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        if !(*jb).plc.is_null() {
            return;
        }
        let block = (*ctx).mem.get().cast::<u16>();
        (*jb).plc.set(block);
        let history = addr(pcm((*jb).frame.get())) + 0x28;
        *block = addr(block) + 4;
        *block.add(1) = history;
        *block.add(2) = history + 0x1a4;
        plc_init(block);
    }
}

/// The samples of a lost frame from the concealment, which
/// makes 40 at a time and keeps the samples that a frame leaves.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dec_plc_conceal(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let frame = (*jb).frame.get();
        let side = concealed(frame);
        let mut out = pcm(frame);
        let mut need = (*frame).samples;
        let mut left = (*jb).plc_left;
        loop {
            let take = need.min(left);
            core::ptr::copy_nonoverlapping(side.add((CONCEAL - left) as usize), out, take as usize);
            out = out.add(take as usize);
            need -= take;
            left -= take;
            if need == 0 {
                break;
            }
            let block = (*jb).plc.get();
            *block.add(3) = CONCEAL;
            plc_conceal(block, side);
            left = CONCEAL;
        }
        (*jb).plc_left = left;
    }
}

/// Set up the G.711 expansion for the frame's coder: 2
/// A-law, 3 u-law.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dec_g711_init(ctx: *mut DecCtrl) {
    unsafe {
        let inst = coder_inst(ctx);
        let frame = (*(*ctx).jb.get()).frame.get();
        *inst = EXPAND_TABLE;
        *inst.add(1) = if (*frame).coder & 1 != 0 { 0x80 } else { 0 };
    }
}

/// Expand the frame's codes to samples.  The last code of
/// an odd count is the low byte of its word, as `dec_g711_store_frame`
/// stores the code, and a frame of 0 samples writes none.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dec_g711_expand(ctx: *mut DecCtrl) {
    unsafe {
        let frame = (*(*ctx).jb.get()).frame.get();
        let inst = coder_inst(ctx);
        let samples = (*frame).samples;
        let out = pcm(frame);
        *inst.add(2) = samples;
        // The ROM routine's block loops run once for a count below 2.
        if samples >= 2 {
            g711_expand(inst, (&raw const (*frame).payload).cast(), out);
        }
        if samples & 1 != 0 {
            let last = (&raw const (*frame).payload).cast::<u16>();
            g711_expand_one(
                inst,
                last.add((samples / 2) as usize),
                out.add(samples as usize - 1),
            );
        }
    }
}

/// Entries 1 and 15 of the decoder table at 0x433D: the
/// output of a G.711 frame, a lost frame, or a comfort noise frame.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dec_g711_frame(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let frame = (*jb).frame.get();
        dec_plc_init_once(ctx);
        let options = (*ctx).cmd_word1;
        match (*frame).kind {
            LOST if options & PLC != 0 => dec_plc_conceal(ctx),
            LOST => dec_zero_pcm_buf(ctx, (*frame).samples),
            kind => {
                (*jb).plc_left = 0;
                if kind == NOISE {
                    if options & CNG != 0 {
                        cod_cn_decode_frame(ctx);
                    } else {
                        cng_inst_init(ctx);
                        dec_zero_pcm_buf(ctx, (*frame).samples);
                    }
                    return;
                }
                if (*frame).prev_coder != (*frame).coder || (*jb).after_noise != 0 {
                    dec_g711_init(ctx);
                }
                dec_g711_expand(ctx);
                learn(ctx);
            }
        }
    }
}

/// With concealment on, the concealment learns the frame's samples.
pub unsafe fn learn(ctx: *mut DecCtrl) {
    unsafe {
        if (*ctx).cmd_word1 & PLC == 0 {
            return;
        }
        let jb = (*ctx).jb.get();
        let frame = (*jb).frame.get();
        let block = (*jb).plc.get();
        *block.add(3) = (*frame).samples;
        plc_add_frame(block, pcm(frame));
    }
}

/// The encoder memory block of an encoder's control block.
pub unsafe fn enc_mem(ctx: *mut EncCtrl) -> *mut EncTick {
    unsafe { at((*ctx).mem) }
}

/// The encoder instance in the encoder's first resource block; the VAD
/// instance follows at word 4.
pub unsafe fn enc_inst(ctx: *mut EncCtrl) -> *mut u16 {
    unsafe { at((*ctx).res_mem[0]) }
}

/// Set up the G.711 compression for the encoder type: 2
/// A-law, 3 u-law.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn enc_g711_init(ctx: *mut EncCtrl) {
    unsafe {
        let enc = enc_mem(ctx);
        let inst = enc_inst(ctx);
        (*enc).packet = (*ctx).res_mem[1].wrapping_add(0x110);
        *inst = EXPAND_TABLE;
        *inst.add(1) = if (*enc).enc_type & 1 != 0 { 0x80 } else { 0 };
        *inst.add(2) = (*enc).frame_samples;
    }
}

/// Entries 1 and 15 of the encoder table at 0x431D: compress
/// the frame into the packet behind the bits so far, and run the VAD.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn enc_g711_frame(ctx: *mut EncCtrl) {
    unsafe {
        let enc = enc_mem(ctx);
        if (*enc).last_type != (*enc).enc_type || (*enc).flags & RESTART != 0 {
            enc_g711_init(ctx);
        }
        (*enc).flags &= !RESTART;
        let inst = enc_inst(ctx);
        let packet = at::<u16>((*enc).packet);
        let out = packet.add(0xe + ((*enc).bit_pos as i16 >> 4) as usize);
        *inst.add(2) = (*enc).frame_samples;
        g711_compress(inst, (*enc).frame.get(), out);
        (*enc).frame_bits = (*enc).frame_samples << 3;
        cod_g711_vad_frame(ctx, inst.add(4), out, packet.add(0x109));
    }
}

/// Entries 1, 2, 3, and 15 of the packet table at 0x435D:
/// once the packet has its samples, a SID frame at a silence: the noise
/// level and the VAD's coefficients, a byte each.  The SID frame counts
/// only when the level moved by 4 or more since the last one, or with
/// `SID_ALWAYS`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn enc_pcm_sid_pack(ctx: *mut EncCtrl) {
    unsafe {
        let enc = enc_mem(ctx);
        if (*enc).packed_samples < (*enc).packet_samples {
            (*enc).flags |= MORE;
            return;
        }
        if (*enc).options & 1 == 0 || (*enc).flags & NO_SID != 0 {
            return;
        }
        (*enc).flags = ((*enc).flags | SID | RESTART) & !MORE;
        // G.726 keeps the VAD instance at word 0x31.
        let vad = enc_inst(ctx).add(if (*enc).enc_type > 3 { 0x31 } else { 4 });
        let state = at::<u16>(*vad);
        let mut level = state.add(0x11e);
        let mut saved = state.add(0x12b);
        if *level == 0x5c {
            *level = 0x7f;
        }
        let bytes = (*vad.add(9)).wrapping_add(1);
        let moved = (*enc).flags & SID_ALWAYS != 0
            || ((*level).wrapping_sub(*saved) as i16).unsigned_abs() >= 4;
        let mut out = at::<u16>((*enc).packet).add(0xe);
        for _ in 0..bytes.wrapping_add(1) >> 1 {
            let (a, b) = (*level, *level.add(1));
            if moved {
                *saved = a;
                *saved.add(1) = b;
                saved = saved.add(2);
            }
            *out = a << 8 | b & 0xff;
            out = out.add(1);
            level = level.add(2);
        }
        (*enc).bit_pos = if moved { bytes << 3 } else { 0 };
    }
}

/// The rate code of a G.726 coder type for the ROM routines: 2 to 5 for
/// 16 to 40 kbit/s.
fn g726_rate(coder: u16) -> u16 {
    (coder & 3) + 2
}

/// Set up the G.726 decoder in the coder instance.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dec_g726_init(ctx: *mut DecCtrl) {
    unsafe {
        let inst = coder_inst(ctx);
        let frame = (*(*ctx).jb.get()).frame.get();
        *inst = addr(inst) + 7;
        *inst.add(1) = addr(frame) + 0x248;
        *inst.add(2) = 0x5900;
        *inst.add(3) = 0x81b3;
        *inst.add(4) = g726_rate((*frame).coder);
        *inst.add(5) = 0;
        *inst.add(6) = 1;
        g726_init(inst);
    }
}

/// Decode the frame's codes, two to a word with the first
/// in the low byte, to samples.  Each word keeps the code that the
/// decoder read last in its low byte.  A count below 2 decodes no code.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_g726_decode_packet(ctx: *mut DecCtrl) {
    unsafe {
        let frame = (*(*ctx).jb.get()).frame.get();
        let inst = coder_inst(ctx);
        *inst.add(4) = g726_rate((*frame).coder);
        let mut code = (&raw mut (*frame).payload).cast::<u16>();
        let mut out = pcm(frame);
        let mut words = (*frame).samples >> 1;
        while words != 0 {
            let second = *code >> 8;
            *code &= 0xff;
            g726_decode_block(inst, code, out);
            *out <<= 2;
            *code = second;
            g726_decode_block(inst, code, out.add(1));
            *out.add(1) <<= 2;
            out = out.add(2);
            code = code.add(1);
            words -= 1;
        }
    }
}

/// Entries 2 and 3 of the decoder table at 0x433D: the
/// output of a G.726 frame or a lost frame.  The decoder starts over when
/// the frame before came from another coder family.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dec_g726_frame(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let frame = (*jb).frame.get();
        dec_plc_init_once(ctx);
        if (*frame).kind == LOST {
            if (*ctx).cmd_word1 & PLC != 0 {
                dec_plc_conceal(ctx);
            } else {
                dec_zero_pcm_buf(ctx, (*frame).samples);
            }
            return;
        }
        (*jb).plc_left = 0;
        if (*frame).prev_coder as i16 >> 2 != (*frame).coder as i16 >> 2 {
            dec_g726_init(ctx);
        }
        cod_g726_decode_packet(ctx);
        learn(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::host;
    use crate::rom::host::{Call, take};

    const CTX: u16 = 0x5000;
    const JB: u16 = 0x5100;
    const FRAME: u16 = 0x5200;
    const MEM: u16 = 0x5600;

    #[test]
    fn a_long_lost_frame_conceals_40_samples_at_a_time() {
        let _mem = host::fresh();
        host::poke(CTX, &[JB, MEM]);
        host::poke(JB + 0x11, &[FRAME, MEM]);
        host::poke(JB + 0x2a, &[10]);
        host::poke(FRAME, &[60]);
        let side = FRAME + 0x2c + 0x1f4;
        let concealed: Vec<u16> = (100..140).collect();
        host::poke(side, &concealed);
        take();
        unsafe { dec_plc_conceal(at(CTX)) };
        let calls = take()
            .into_iter()
            .filter(|c| *c == Call::Codec("plc_conceal"));
        assert_eq!(calls.count(), 2);
        assert_eq!(host::peek(JB + 0x2a), 30);
        let expected = [&concealed[30..], &concealed[..], &concealed[..10]].concat();
        assert_eq!(host::peeks(FRAME + 0x2c, 60), expected);
    }
}
