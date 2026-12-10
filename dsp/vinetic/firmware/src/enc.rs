//! The encoder task's frame function for G.726: the samples of a frame go
//! through the ROM's ADPCM encoder, and the codes into the packet buffer.

use crate::mem::{addr, at};
use crate::rtp::EncCtrl;
use crate::tick::EncTick;

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// (H) ROM 0xDA5C: encodes the sample at `sample` with the state at
    /// `state`, whose word 4 holds the bits of a code, into the word at
    /// `code`.
    fn g726_encode_sample(state: *mut u16, sample: *mut u16, code: *mut u16);
    /// (H) ROM 0xD8E8: resets the encoder state that `state` describes.
    fn g726_init(state: *mut u16);
    /// (H) The VAD of the frame, with the VAD's state and
    /// work area; the routine passes `unused` on to the ROM, which does not
    /// read the register.
    fn cod_g711_vad_frame(enc: *mut EncCtrl, vad: *mut u16, unused: *mut u16, work: *mut u16);
}

/// The calls of the host's tests: the encoder returns the sample's top
/// bits as the code.
#[cfg(not(target_arch = "msp430"))]
pub mod host {
    pub static mut INITS: u16 = 0;
    pub static mut VADS: u16 = 0;
}

#[cfg(not(target_arch = "msp430"))]
unsafe fn g726_encode_sample(state: *mut u16, sample: *mut u16, code: *mut u16) {
    unsafe {
        let bits = *state.add(4);
        *code = (*sample >> (14 - bits)) & ((1 << bits) - 1);
    }
}

#[cfg(not(target_arch = "msp430"))]
unsafe fn g726_init(_state: *mut u16) {
    unsafe { host::INITS += 1 }
}

#[cfg(not(target_arch = "msp430"))]
unsafe fn cod_g711_vad_frame(
    _enc: *mut EncCtrl,
    _vad: *mut u16,
    _unused: *mut u16,
    _work: *mut u16,
) {
    unsafe { host::VADS += 1 }
}

/// Bits of a code: 2 to 5 for 16 to 40 kbit/s.
fn code_bits(st: *mut EncTick) -> u16 {
    unsafe { ((*st).enc_type & 3) + 2 }
}

/// The packet buffer behind the ring, and a fresh encoder
/// state in the first memory block.
unsafe fn setup(enc: *mut EncCtrl, st: *mut EncTick) {
    unsafe {
        (*st).packet = 0x110u16.wrapping_add((*enc).res_mem[1]);
        let state = at::<u16>((*enc).res_mem[0]);
        *state = addr(state.add(8));
        *state.add(1) = 0xa4u16.wrapping_add((*st).packet);
        *state.add(2) = 0x5900;
        *state.add(3) = 0x81b3;
        *state.add(4) = code_bits(st);
        *state.add(5) = 0;
        *state.add(6) = 1;
        g726_init(state);
    }
}

/// The frame function of G.726 at all four rates.  The
/// samples, scaled to 14 bits, give one code each, which go into the
/// packet buffer from the bit position that the packetizer left: by
/// default the first code in the low bits and the bytes of each word
/// swapped, with bit 4 of the options the first code in the high bits
/// (I.366.2).  The frame's count of bits goes to the tick's state.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn enc_g726_frame(enc: *mut EncCtrl, st: *mut EncTick) {
    unsafe {
        if (*st).last_type >> 2 != (*st).enc_type >> 2 {
            setup(enc, st);
        }
        let state = at::<u16>((*enc).res_mem[0]);
        let work = at::<u16>(0xaeu16.wrapping_add((*st).packet));
        cod_g711_vad_frame(enc, state.add(0x31), core::ptr::null_mut(), work);
        if (*st).flags & 2 != 0 {
            setup(enc, st);
            (*st).flags &= !2;
        }
        let aal2 = (*st).options & 0x10 != 0;
        let pos = (*st).bit_pos;
        let first = (*st)
            .packet
            .wrapping_add(0xe)
            .wrapping_add((pos as i16 >> 4) as u16);
        let mut out = at::<u16>(first);
        // 32 bits hold every bit that goes out.
        let mut bits = u32::from(pos & 0xf);
        let mut packed: i32 = 0;
        if bits != 0 {
            let word = *out;
            packed = match aal2 {
                true => i32::from(word >> (16 - bits)),
                false => i32::from(word.swap_bytes()),
            };
        }
        let width = code_bits(st);
        let n = (*st).frame_samples;
        let samples = (*st).frame.get();
        for i in 0..usize::from(n) {
            *samples.add(i) = (*samples.add(i) as i16 >> 2) as u16;
        }
        (*st).frame_bits = n.wrapping_mul(width);
        let code = state.add(7);
        for i in 0..usize::from(n) {
            *state.add(4) = width;
            g726_encode_sample(state, samples.add(i), code);
            let mut c = i32::from(*code as i16);
            match aal2 {
                true => packed = packed.wrapping_shl(u32::from(width)),
                false => c <<= bits,
            }
            bits += u32::from(width);
            packed |= c;
            if bits > 15 {
                bits -= 16;
                let word = match aal2 {
                    true => (packed >> bits) as u16,
                    false => {
                        let word = (packed as u16).swap_bytes();
                        packed >>= 16;
                        word
                    }
                };
                *out = word;
                out = out.add(1);
            }
        }
        *out = match aal2 {
            true => (packed as u16).checked_shl(16 - bits).unwrap_or(0),
            false => (packed as u16).swap_bytes(),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::host;

    const ENC: u16 = 0x43f1;
    const ST: u16 = 0x5000;
    const STATE: u16 = 0x5100;
    const RING: u16 = 0x5200;
    const FRAME: u16 = 0x5400;

    /// 40 kbit/s, the same rate as the last frame, four samples, and the
    /// bits 0b011 at the start of the packet's second word.
    fn setup_frame(options: u16, partial: u16) -> (*mut EncCtrl, *mut EncTick) {
        host::poke(ENC, &[ST, STATE, RING]);
        host::poke(
            ST + 0xa,
            &[3, 0, 4, options, FRAME, 0, 3, 0, 0, RING + 0x110],
        );
        host::poke(ST + 0x16, &[0x13]);
        host::poke(FRAME, &[0x4000, 0x8000, 0x7ffc, 0x0000]);
        host::poke(RING + 0x110 + 0xf, &[partial]);
        (at(ENC), at(ST))
    }

    #[test]
    fn codes_pack_from_the_low_bits_in_swapped_bytes() {
        let _mem = host::fresh();
        let (enc, st) = setup_frame(0, 0x0300);
        unsafe { enc_g726_frame(enc, st) };
        // Codes 8, 16, 15, and 0 behind the three bits.
        assert_eq!(host::peek(ST + 0xf), 20);
        assert_eq!(host::peeks(RING + 0x11f, 2), [0x43f0, 0x0100]);
    }

    #[test]
    fn codes_pack_from_the_high_bits_for_aal2() {
        let _mem = host::fresh();
        let (enc, st) = setup_frame(0x10, 0x6000);
        unsafe { enc_g726_frame(enc, st) };
        assert_eq!(host::peeks(RING + 0x11f, 2), [0x6883, 0xc000]);
    }
}
