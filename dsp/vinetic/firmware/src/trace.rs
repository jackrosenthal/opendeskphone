//! The debug trace of the decoders: with bit 7 or 9 of `DBG_FLAGS` set,
//! the decoder tick and the play-out of the jitter buffer send a record of
//! the jitter buffer state to the host as a packet.
//!
//! The packet is three header words and 31 fields of two words, the high
//! word first, at `COD_TRACE_HEADER`.  Field 30 counts the records: the
//! low word goes up by one per record, and the high word is one less.

use crate::data::{
    COD_CH_STATUS, COD_TRACE_FLAGS, COD_TRACE_HEADER, COD_TRACE_RECORD, DecCtrl, JB_TRACE_ACTION,
    JB_TRACE_CODE, JB_TRACE_DECISION, RTP_TIMESTAMP, STAT1_SHADOW,
};
use crate::jb::{JbState, zero_words};
use crate::rom::{pkt_outbox_put, rom_trace_restart};

/// Words of the record that a clear covers: fields 0 to 28.
const CLEARED: u16 = 58;

/// Clears fields 0 to 28 of the record.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_trace_clear() {
    unsafe { zero_words(COD_TRACE_RECORD.cast(), CLEARED) }
}

/// The start of a decoder: clears words 29 and 30 of the
/// record, at 0xC517, and then the record.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_trace_clear_alt() {
    unsafe {
        zero_words(COD_TRACE_RECORD.cast::<u16>().add(0x1d), 2);
        cod_trace_clear();
    }
}

/// Field `i` of the record.
#[inline(never)]
unsafe fn put(i: u16, value: u32) {
    unsafe {
        let field = COD_TRACE_RECORD.cast::<u16>().add(2 * i as usize);
        *field = (value >> 16) as u16;
        *field.add(1) = value as u16;
    }
}

/// Field `i` from the word at `offset` of the jitter buffer state.
#[inline(never)]
unsafe fn word(i: u16, jb: *const JbState, offset: u16) {
    unsafe { put(i, u32::from(*jb.cast::<u16>().add(offset as usize))) }
}

/// Field `i` from the word at `offset`, sign-extended.
#[inline(never)]
unsafe fn signed(i: u16, jb: *const JbState, offset: u16) {
    unsafe {
        put(
            i,
            *jb.cast::<u16>().add(offset as usize) as i16 as i32 as u32,
        )
    }
}

/// Field `i` from the 32-bit value at `offset`, the low word first.
#[inline(never)]
unsafe fn long(i: u16, jb: *const JbState, offset: u16) {
    unsafe {
        let at = jb.cast::<u16>().add(offset as usize);
        put(i, u32::from(*at.add(1)) << 16 | u32::from(*at));
    }
}

/// The eight fields from `first` on that both kinds of record have.
unsafe fn delays(first: u16, jb: *const JbState) {
    unsafe {
        long(first, jb, 0x19);
        word(first + 1, jb, 0x2b);
        long(first + 2, jb, 0x34);
        long(first + 3, jb, 0x2e);
        long(first + 4, jb, 0x30);
        word(first + 5, jb, 0x32);
        word(first + 6, jb, 0x33);
        long(first + 7, jb, 0x36);
    }
}

/// Field 28: the decoder's status word, with bits 3..2 from bits 9..8 of
/// `STAT1_SHADOW`.
unsafe fn status(ctx: *const DecCtrl) {
    unsafe {
        let ch = (*ctx).channel as usize;
        let status = *COD_CH_STATUS.add(ch) & !0xc | *STAT1_SHADOW.add(ch) >> 6 & 0xc;
        put(28, u32::from(status));
    }
}

/// The record of a decoder, and the packet to the host.
///
/// `kind` 0 records a received packet, with the state in `r2` and the
/// control block in `r6`.  The state's word 0x1C selects the trace: 0
/// stops the trace through ROM 0xE018 and sends no packet, 1 sets bit 1 of
/// `COD_TRACE_FLAGS`, and another value bit 0.  Another `kind` records the
/// play-out, with the state in `jb` and the control block in `r2`.
/// `bindings.toml` has the registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_trace_send(kind: u16, jb: *mut JbState, r2: *mut u16, r6: *mut u16) {
    unsafe {
        cod_trace_clear();
        if kind == 0 {
            let (jb, ctx) = (r2.cast::<JbState>().cast_const(), r6.cast::<DecCtrl>());
            match *jb.cast::<u16>().add(0x1c) {
                0 => {
                    rom_trace_restart();
                    *COD_TRACE_FLAGS &= !3;
                    return;
                }
                1 => *COD_TRACE_FLAGS |= 2,
                _ => *COD_TRACE_FLAGS |= 1,
            }
            put(0, u32::from(*JB_TRACE_DECISION));
            put(1, u32::from(*JB_TRACE_ACTION));
            word(2, jb, 0x24);
            long(3, jb, 0x25);
            long(4, jb, 0x63);
            word(5, jb, 0x29);
            word(6, jb, 0x27);
            word(7, jb, 0x21);
            word(8, jb, 0x16);
            long(9, jb, 0x17);
            word(11, jb, 0x1f);
            word(12, jb, 0x1c);
            word(13, jb, 0x1e);
            word(14, jb, 0x1d);
            word(15, jb, 0x20);
            delays(16, jb);
            status(ctx);
            // Beyond the clear.
            put(29, 0);
        } else {
            let jb = jb.cast_const();
            let packet = (*jb).packet.get().cast::<u16>();
            put(0, u32::from(*JB_TRACE_CODE));
            word(1, jb, 0x3d);
            signed(2, jb, 0x1b);
            put(3, *JB_TRACE_DECISION as i16 as i32 as u32);
            put(4, u32::from(*JB_TRACE_ACTION));
            delays(5, jb);
            word(13, jb, 0x20);
            long(14, jb, 0x6e);
            long(15, jb, 0x5a);
            long(16, jb, 0x5c);
            long(17, jb, 0x5e);
            word(18, jb, 0x24);
            long(19, jb, 0x25);
            word(20, jb, 0x29);
            signed(21, jb, 0x3a);
            signed(22, jb, 0x2d);
            put(25, *packet.add(3) as i16 as i32 as u32);
            put(26, (*RTP_TIMESTAMP).0);
            put(
                27,
                u32::from(*packet.add(4)) << 16 | u32::from(*packet.add(5)),
            );
            status(r2.cast::<DecCtrl>());
            long(29, jb, 0x38);
        }
        let count = COD_TRACE_RECORD.cast::<u16>().add(61);
        put(
            30,
            u32::from(*count) << 16 | u32::from((*count).wrapping_add(1)),
        );
        let header = COD_TRACE_HEADER.cast::<u16>();
        *header = 0x401;
        *header.add(1) = 0x3f;
        *header.add(2) = 0x8000;
        pkt_outbox_put(header, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::{at, host};
    use crate::rom::host::{Call, take};

    const JB: u16 = 0x3000;
    const CTX: u16 = 0x3100;
    const PACKET: u16 = 0x3200;

    fn field(i: u16) -> [u16; 2] {
        let w = host::peeks(0xc4fa + 2 * i, 2);
        [w[0], w[1]]
    }

    fn setup() {
        let words: Vec<u16> = (0..0x70).map(|i| 0x9000 + i).collect();
        host::poke(JB, &words);
        host::poke(JB + 9, &[PACKET]);
        host::poke(CTX + 0x13, &[2]);
        host::poke(0x69f + 2, &[0x0d00]);
        host::poke(0x6a7 + 2, &[0x66a9]);
        host::poke(0xc4fa, &[0x5a5a; 64]);
    }

    #[test]
    fn received_packet_record() {
        let _mem = host::fresh();
        setup();
        host::poke(JB + 0x1c, &[2]);
        take();
        unsafe { cod_trace_send(0, at(0x6000), at(JB), at(CTX)) };
        assert_eq!((field(3), field(10)), ([0x9026, 0x9025], [0, 0]));
        assert_eq!((field(28), field(29)), ([0, 0x66a5], [0, 0]));
        // The count, and the header.
        assert_eq!(field(30), [0x5a5a, 0x5a5b]);
        assert_eq!(host::peeks(0xc4f7, 3), [0x401, 0x3f, 0x8000]);
        assert_eq!(
            (host::peek(0xfff5) & 3, take()),
            (1, vec![Call::Outbox(0xc4f7, 1)])
        );
    }

    #[test]
    fn received_packet_without_trace() {
        let _mem = host::fresh();
        setup();
        host::poke(JB + 0x1c, &[0]);
        host::poke(0xfff5, &[0xffff]);
        take();
        unsafe { cod_trace_send(0, at(0x6000), at(JB), at(CTX)) };
        assert_eq!(field(0), [0, 0]);
        assert_eq!(take(), vec![Call::Routine("rom_trace_restart")]);
        assert_eq!(host::peek(0xfff5), 0xfffc);
    }

    #[test]
    fn play_out_record() {
        let _mem = host::fresh();
        setup();
        host::poke(PACKET + 3, &[0xa203, 0x2204, 0x2205]);
        unsafe { cod_trace_send(1, at(JB), at(CTX), at(0x6000)) };
        assert_eq!((field(2), field(22)), ([0xffff, 0x901b], [0xffff, 0x902d]));
        assert_eq!((field(25), field(27)), ([0xffff, 0xa203], [0x2204, 0x2205]));
        assert_eq!(field(29), [0x9039, 0x9038]);
    }
}
