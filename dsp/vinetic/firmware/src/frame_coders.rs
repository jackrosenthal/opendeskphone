//! Glue of the frame coders G.729, G.723.1, and iLBC: the encoder's set
//! up and frame functions (table 0x431D), the packet stage after a frame
//! that does not go out (table 0x435D), and the packet functions (table
//! 0x437D) that store a received payload's frames in the jitter buffer.
//!
//! The packet functions take the payload as untrusted: a length that does
//! not divide into whole frames is refused before any frame is stored.

use core::ptr::null_mut;

use crate::data::{DecCtrl, FRAME_SCRATCH};
use crate::jb::{JbState, Node};
use crate::jb_put::jb_node_alloc;
use crate::jb_store::{jb_frame_store_write, take_node};
use crate::mem::at;
use crate::rom::{
    g723_enc_init, g723_encode, g729_enc_init, g729_encode, ilbc_enc_init, ilbc_encode,
};
use crate::rtp::EncCtrl;
use crate::sample_coders::{enc_inst, enc_mem};

/// `EncTick::flags` bit 0 after a frame of a frame coder: the frame is
/// speech, which goes out.
const SPEECH: u16 = 1;
/// Bit 0 of `EncTick::options`: silence compression.
const VAD: u16 = 1;

/// The payload position behind the bits of the packet so far.
unsafe fn packet_end(ctx: *mut EncCtrl) -> *mut u16 {
    unsafe {
        let enc = enc_mem(ctx);
        at::<u16>((*enc).packet).add(0xe + ((*enc).bit_pos as i16 >> 4) as usize)
    }
}

/// The head of the free list after `jb_node_alloc`, which takes the nodes
/// of played frames when the free list is empty; a packet that runs out
/// of nodes puts the head back.
unsafe fn free_head(jb: *mut JbState) -> *mut Node {
    unsafe {
        if (*jb).free.is_null() {
            (*jb).released.get()
        } else {
            (*jb).free.get()
        }
    }
}

/// Write `bytes` bytes at `src` to the node's slot; the packet's last
/// frame ends the node chain.
unsafe fn store(ctx: *mut DecCtrl, node: *mut Node, src: *const u16, bytes: u16, rest: u16) {
    unsafe {
        jb_frame_store_write(src, (*node).slot_len >> 8, (*ctx).channel, (bytes + 1) >> 1);
        if rest == bytes {
            (*node).next.set(null_mut());
        }
    }
}

// G.729

/// Set up the G.729 encoder instance in the first resource
/// block; type 0x12 is G.729 (Annex B), 0x13 G.729 Annex E.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_g729_enc_init(ctx: *mut EncCtrl) {
    unsafe {
        let enc = enc_mem(ctx);
        let inst = enc_inst(ctx);
        let base = (*ctx).res_mem[0];
        *inst.add(2) = base.wrapping_add(0x12) | 1;
        *inst = (*inst.add(2)).wrapping_add(0x312) | 1;
        let packet = (*ctx).res_mem[1].wrapping_add(0x14a);
        (*enc).packet = packet;
        *inst.add(3) = packet.wrapping_add(0x3b) | 1;
        *inst.add(1) = (*inst.add(3)).wrapping_add(0x1f6) | 1;
        *inst.add(4) = 0x5a92;
        *inst.add(5) = 0x83b6;
        let annex_e = (*enc).enc_type & 1 != 0;
        *inst.add(7) = annex_e as u16;
        *inst.add(6) = if annex_e { 2 } else { 1 };
        *inst.add(8) = 1;
        g729_enc_init(inst);
    }
}

/// Entry 9 of the encoder table: encode a G.729 frame and
/// append its bytes to the packet, behind a frame of an odd byte count
/// from the middle of a word.  The encoder's VAD follows the option bit;
/// the encoder reports the frame's bytes: 10 or 15 for speech, 2 for a
/// SID frame, 0 for none.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_g729_encode_frame(ctx: *mut EncCtrl) {
    unsafe {
        let enc = enc_mem(ctx);
        if (*enc).enc_type != (*enc).last_type {
            cod_g729_enc_init(ctx);
        }
        let inst = enc_inst(ctx);
        if (*enc).enc_type & 1 == 0 {
            let state = at::<u16>(*inst.add(2));
            let vad = (*enc).options & VAD != 0;
            if *state.add(0x223) != 0 {
                if !vad {
                    *state.add(0x223) = 0;
                }
            } else if vad {
                *state.add(0x225) = 1;
                *state.add(0x226) = 1;
                *state.add(0x223) = 1;
            }
        }
        let bits = inst.add(0xa);
        g729_encode(inst, (*enc).frame.get(), bits);
        let bytes = *inst.add(9);
        (*enc).frame_bits = bytes << 3;
        let out = packet_end(ctx);
        if (bytes as i16) < 10 {
            (*enc).flags &= !SPEECH;
            if bytes == 2 {
                *out = *bits;
            }
            return;
        }
        (*enc).flags |= SPEECH;
        if bytes == 10 {
            core::ptr::copy_nonoverlapping(bits, out, 5);
        } else if (*enc).bit_pos & 0xf == 0 {
            core::ptr::copy_nonoverlapping(bits, out, 8);
        } else {
            // The packet ends in the high byte of `out`.
            let mut high = *out & 0xff00;
            for i in 0..8 {
                let w = *bits.add(i);
                *out.add(i) = high | w >> 8;
                high = w << 8;
            }
        }
    }
}

/// Entry 9 of the packet table: after a frame that does not
/// go out, a packet of more than 16 bits keeps only its last 16, the SID
/// frame, at the payload's start.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_g729_post_notx(ctx: *mut EncCtrl) {
    unsafe {
        keep_sid(ctx, 1);
    }
}

/// The packet keeps the last `words` words of its bits, which then make
/// the packet.
unsafe fn keep_sid(ctx: *mut EncCtrl, words: u16) -> bool {
    unsafe {
        let enc = enc_mem(ctx);
        if (*enc).flags & SPEECH != 0 || (*enc).frame_bits != 0 {
            return false;
        }
        let keep = words << 4;
        let sent = (*enc).send_bits;
        if sent <= keep {
            return false;
        }
        (*enc).send_bits = keep;
        let payload = at::<u16>((*enc).packet).add(0xe);
        let last = payload.add((sent.wrapping_sub(keep) as i16 >> 4) as usize);
        for i in 0..words as usize {
            *payload.add(i) = *last.add(i);
        }
        true
    }
}

/// Store a G.729 frame of `len` bytes of the payload,
/// which a frame of an odd count before may leave in the middle of a word
/// (`rx_error` 1 then), as the frame of 80 samples of the first free node.
/// The frame of the payload's last `rest` bytes ends the node chain.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_g729_put_frame(ctx: *mut DecCtrl, len: u16, rest: u16) {
    unsafe {
        let jb = (*ctx).jb.get();
        let node = take_node(jb, 80);
        let src = (*jb).payload.get();
        let dst = FRAME_SCRATCH.cast::<u16>();
        let words = len.div_ceil(2) as usize;
        let odd = (*jb).rx_error & 1;
        // A frame behind one of an odd count of bytes starts in the middle
        // of a word, also for an even count such as a SID frame.
        for i in 0..words {
            let mut w = *src.add(i);
            if odd != 0 {
                let next = if 2 * i + 1 < len as usize {
                    *src.add(i + 1) >> 8
                } else {
                    0
                };
                w = w << 8 | next;
            } else if 2 * i + 1 == len as usize {
                w &= 0xff00;
            }
            *dst.add(i) = w;
        }
        (*jb).payload.set(src.add(((len + odd) >> 1) as usize));
        (*jb).rx_error = odd ^ (len & 1);
        store(ctx, node, dst, len, rest);
    }
}

/// Entry 9 of the packet table: the payload of G.729 (10
/// bytes a frame) or Annex E (15): 1 to 6 frames, which a SID frame of 2
/// bytes may follow, or a SID frame alone.  Reports in `rx_error`: 1
/// without a free node, 2 for a length out of range, 3 for one that does
/// not divide into frames, which leaves the free list as it was.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_g729_depacketize(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let mut prev = (*jb).free.get();
        let head = free_head(jb);
        let mut len = (*jb).payload_len;
        if jb_node_alloc(jb, prev) != 0 {
            (*jb).rx_error = 1;
            return;
        }
        if len == 2 {
            cod_g729_put_frame(ctx, 2, 2);
            (*jb).frame_kind = 0;
            (*jb).frame_samples = 0;
            return;
        }
        let size: u16 = if (*jb).coder & 1 != 0 { 15 } else { 10 };
        if !(size..=6 * size).contains(&len) {
            (*jb).rx_error = 2;
            return;
        }
        if !matches!(len % size, 0 | 2) {
            (*jb).rx_error = 3;
            return;
        }
        let mut samples = 0u16;
        while len > size {
            prev = (*jb).free.get();
            cod_g729_put_frame(ctx, size, len);
            len -= size;
            samples += 80;
            if jb_node_alloc(jb, prev) != 0 {
                (*jb).free.set(head);
                (*jb).rx_error = 1;
                return;
            }
        }
        if len == size {
            cod_g729_put_frame(ctx, size, size);
            samples += 80;
        } else {
            cod_g729_put_frame(ctx, 2, 2);
            (*jb).frame_kind = 2;
        }
        (*jb).frame_samples = samples;
        (*jb).rx_error = 0;
    }
}

// G.723.1

/// Set up the G.723.1 encoder instance in the first resource
/// block.  The ROM routines run with data page 1 (`bindings.toml`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_g723_enc_init(ctx: *mut EncCtrl) {
    unsafe {
        let enc = enc_mem(ctx);
        let inst = enc_inst(ctx);
        *inst = (*ctx).res_mem[0].wrapping_add(9) & !1;
        *inst.add(1) = (*inst).wrapping_add(0x2db) & !1;
        let packet = (*ctx).res_mem[1].wrapping_add(0x1ea);
        (*enc).packet = packet;
        *inst.add(2) = packet.wrapping_add(0x3b) & !1;
        *inst.add(3) = 0x5900;
        *inst.add(5) = 1;
        g723_enc_init(inst);
    }
}

/// Entry 14 of the encoder table: encode a G.723.1 frame
/// into the packet, at the rate of bit 0 of the type and with the VAD of
/// the option bit.  The encoder reports the frame: 0 a frame of 24 bytes,
/// 1 of 20, 2 a SID frame of 4, else none.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_g723_encode_frame(ctx: *mut EncCtrl) {
    unsafe {
        let enc = enc_mem(ctx);
        if (*enc).last_type >> 1 != (*enc).enc_type >> 1 {
            cod_g723_enc_init(ctx);
        }
        let inst = enc_inst(ctx);
        *inst.add(4) = ((*enc).enc_type & 1 == 0) as u16;
        *inst.add(6) = ((*enc).options & VAD != 0) as u16;
        let out = packet_end(ctx);
        g723_encode(inst, (*enc).frame.get(), out);
        let (bits, speech) = match *inst.add(7) {
            0 => (0xc0, true),
            1 => (0xa0, true),
            2 => {
                (*enc).sid_word = *at::<u16>((*enc).packet).add(0xe);
                (0x20, false)
            }
            _ => (0, false),
        };
        (*enc).frame_bits = bits;
        if speech {
            (*enc).flags |= SPEECH;
        } else {
            (*enc).flags &= !SPEECH;
        }
    }
}

/// Entry 14 of the packet table: after a frame that does not
/// go out, the payload starts with the last SID frame again, and a packet
/// of more than 32 bits keeps only its last 32.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_g723_post_notx(ctx: *mut EncCtrl) {
    unsafe {
        let enc = enc_mem(ctx);
        if (*enc).flags & SPEECH != 0 || (*enc).frame_bits != 0 {
            return;
        }
        let payload = at::<u16>((*enc).packet).add(0xe);
        *payload = (*enc).sid_word;
        if keep_sid(ctx, 2) {
            (*enc).sid_word = *payload;
        }
    }
}

/// Store a G.723.1 frame of `bytes` bytes of the payload as
/// the frame of 240 samples of the first free node.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_g723_put_frame(ctx: *mut DecCtrl, bytes: u16, rest: u16) {
    unsafe {
        let jb = (*ctx).jb.get();
        let node = take_node(jb, 240);
        let src = (*jb).payload.get();
        store(ctx, node, src, bytes, rest);
        (*jb).payload.set(src.add((bytes >> 1) as usize));
    }
}

/// Entry 14 of the packet table: the payload of G.723.1,
/// whose first frame's type bits give the rate: a SID frame of 4 bytes, or
/// one or two frames of 24 bytes (6.3 kbit/s; the packet's coder counts
/// one up) or 20 (5.3 kbit/s), of which the second may be a SID frame.
/// Reports in `rx_error` as `cod_g729_depacketize` does; a payload below 4
/// bytes is out of range.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_g723_depacketize(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let prev = (*jb).free.get();
        let head = free_head(jb);
        let mut len = (*jb).payload_len;
        if jb_node_alloc(jb, prev) != 0 {
            (*jb).rx_error = 1;
            return;
        }
        if len < 4 {
            (*jb).rx_error = 2;
            return;
        }
        let kind = *(*jb).payload.get() & 0x300;
        if kind == 0x200 {
            cod_g723_put_frame(ctx, 4, 4);
            (*jb).frame_kind = 0;
            (*jb).frame_samples = 0;
            return;
        }
        let size: u16 = if kind & 0x100 != 0 {
            20
        } else {
            (*jb).coder = (*jb).coder.wrapping_add(1);
            24
        };
        if !(size..=2 * size).contains(&len) {
            (*jb).rx_error = 2;
            return;
        }
        let first = (*jb).free.get();
        cod_g723_put_frame(ctx, size, len);
        len -= size;
        (*jb).frame_samples = 240;
        if len == 0 {
            return;
        }
        if jb_node_alloc(jb, first) != 0 {
            (*jb).free.set(head);
            (*jb).rx_error = 1;
        } else if len == size {
            cod_g723_put_frame(ctx, size, size);
            (*jb).frame_samples += 240;
        } else if len == 4 {
            cod_g723_put_frame(ctx, 4, 4);
            (*jb).frame_kind = 2;
        } else {
            (*jb).free.set(head);
            (*jb).rx_error = 3;
        }
    }
}

// iLBC

/// Set up the iLBC encoder instance in the first resource
/// block for frames of 20 ms (type 0x1A) or 30 ms (0x1B).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_ilbc_enc_init(ctx: *mut EncCtrl) {
    unsafe {
        let enc = enc_mem(ctx);
        let inst = enc_inst(ctx);
        *inst = (*ctx).res_mem[0].wrapping_add(9) & !1;
        *inst.add(2) = (*inst).wrapping_add(0x135) & !1;
        let packet = (*ctx).res_mem[1].wrapping_add(0x1ea);
        (*enc).packet = packet;
        *inst.add(1) = packet.wrapping_add(0x49) & !1;
        *inst.add(3) = (*inst.add(1)).wrapping_add(0x25) & !1;
        *inst.add(4) = 0x6614;
        *inst.add(5) = 0x863e;
        let ms = if (*enc).enc_type & 1 != 0 { 30 } else { 20 };
        *inst.add(7) = ms;
        ilbc_enc_init(inst, ms);
    }
}

/// Entry 13 of the encoder table: encode an iLBC frame of 38
/// bytes (20 ms) or 50 (30 ms) into the packet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_ilbc_encode_frame(ctx: *mut EncCtrl) {
    unsafe {
        let enc = enc_mem(ctx);
        if (*enc).last_type != (*enc).enc_type {
            cod_ilbc_enc_init(ctx);
        }
        let inst = enc_inst(ctx);
        *inst.add(6) = (*enc).frame_samples;
        let out = packet_end(ctx);
        ilbc_encode(inst, (*enc).frame.get(), out);
        (*enc).frame_bits = if *inst.add(7) == 30 { 50 * 8 } else { 38 * 8 };
        (*enc).flags |= SPEECH;
    }
}

/// Entry 13 of the packet table: iLBC has no SID frames.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_ilbc_post_notx(_ctx: *mut EncCtrl) {}

/// Store an iLBC frame of `bytes` bytes of the payload as
/// the frame of `samples` samples of the first free node.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_ilbc_put_frame(
    ctx: *mut DecCtrl,
    bytes: u16,
    rest: u16,
    samples: u16,
) {
    unsafe {
        let jb = (*ctx).jb.get();
        let node = take_node(jb, samples);
        let src = (*jb).payload.get();
        store(ctx, node, src, bytes, rest);
        (*jb).payload.set(src.add((bytes >> 1) as usize));
    }
}

/// Entry 13 of the packet table: the payload of iLBC: one or
/// two frames of 50 bytes (30 ms; the packet's coder counts one up), or
/// one to three of 38 (20 ms).  Reports in `rx_error` as
/// `cod_g729_depacketize` does.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_ilbc_depacketize(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let mut prev = (*jb).free.get();
        let head = free_head(jb);
        let mut len = (*jb).payload_len;
        if jb_node_alloc(jb, prev) != 0 {
            (*jb).rx_error = 1;
            return;
        }
        let (size, samples, max) = if len == 50 || len == 100 {
            (*jb).coder = (*jb).coder.wrapping_add(1);
            (50, 240, 100)
        } else {
            (38, 160, 114)
        };
        if !(size..=max).contains(&len) {
            (*jb).rx_error = 2;
            return;
        }
        if !len.is_multiple_of(size) {
            (*jb).rx_error = 3;
            return;
        }
        (*jb).frame_samples = 0;
        while len >= size {
            if jb_node_alloc(jb, prev) != 0 {
                (*jb).free.set(head);
                (*jb).rx_error = 1;
                return;
            }
            prev = (*jb).free.get();
            cod_ilbc_put_frame(ctx, size, len, samples);
            len -= size;
            (*jb).frame_samples += samples;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::host;

    const CTX: u16 = 0x5000;
    const JB: u16 = 0x5100;
    const NODES: u16 = 0x5300;
    const PAYLOAD: u16 = 0x5400;
    const CHANNEL: u16 = 1;

    /// A decoder of channel 1 with `free` nodes in the free list, slots
    /// from 3, and a payload of `bytes` bytes, each its index.
    fn packet(free: u16, coder: u16, bytes: u16) -> *mut DecCtrl {
        host::poke(CTX, &[JB]);
        host::poke(CTX + 0x13, &[CHANNEL]);
        for i in 0..free {
            let next = if i + 1 < free { NODES + 2 * (i + 1) } else { 0 };
            host::poke(NODES + 2 * i, &[(3 + i) << 8 | 0x77, next]);
        }
        host::poke(JB + 0xe, &[if free == 0 { 0 } else { NODES }, 0]);
        host::poke(JB + 0x20, &[0, 1, 0, coder]);
        host::poke(JB + 0x27, &[bytes, PAYLOAD]);
        for i in 0..bytes.div_ceil(2) {
            host::poke(PAYLOAD + i, &[(2 * i) << 8 | (2 * i + 1)]);
        }
        at(CTX)
    }

    /// `rx_error`, the head of the free list, `frame_kind`, and the
    /// packet's samples.
    fn report() -> (u16, u16, u16, u16) {
        (
            host::peek(JB + 0x20),
            host::peek(JB + 0xe),
            host::peek(JB + 0x21),
            host::peek(JB + 0x29),
        )
    }

    fn slot(index: u16) -> u16 {
        0x7380 + CHANNEL * 0x320 + index * 40
    }

    #[test]
    fn g729_frames_and_a_sid_frame() {
        let _mem = host::fresh();
        unsafe { cod_g729_depacketize(packet(4, 0x12, 22)) };
        assert_eq!(report(), (0, NODES + 6, 2, 160));
        // Lengths of 80 samples, 80, and the SID frame's 80; the last ends
        // the chain.
        assert_eq!(
            host::peeks(NODES, 6),
            [0x0350, NODES + 2, 0x0450, NODES + 4, 0x0550, 0]
        );
        assert_eq!(host::peeks(slot(5), 1), [20 << 8 | 21]);
    }

    #[test]
    fn g729_ragged_payload_keeps_the_nodes() {
        let _mem = host::fresh();
        unsafe { cod_g729_depacketize(packet(4, 0x12, 23)) };
        assert_eq!(report(), (3, NODES, 1, 0));
        assert_eq!(host::peek(NODES), 0x0377);
    }

    #[test]
    fn g729_runs_out_of_nodes_with_the_free_list_as_before() {
        let _mem = host::fresh();
        unsafe { cod_g729_depacketize(packet(2, 0x12, 30)) };
        assert_eq!(report().0, 1);
        assert_eq!(report().1, NODES);
    }

    #[test]
    fn annex_e_frames_cross_words() {
        let _mem = host::fresh();
        unsafe { cod_g729_depacketize(packet(4, 0x13, 32)) };
        assert_eq!(report(), (0, NODES + 6, 2, 160));
        // The second frame starts at byte 15, the low byte of word 7.
        assert_eq!(host::peeks(slot(4), 8)[0], 15 << 8 | 16);
        assert_eq!(host::peeks(slot(4), 8)[7], 29 << 8);
        // The SID frame starts at byte 30 again.
        assert_eq!(host::peek(slot(5)), 30 << 8 | 31);
    }

    #[test]
    fn g723_short_payload_is_out_of_range() {
        let _mem = host::fresh();
        let ctx = packet(4, 0x1c, 3);
        host::poke(PAYLOAD, &[0x0200]);
        unsafe { cod_g723_depacketize(ctx) };
        assert_eq!(report().0, 2);
        assert_eq!(report().1, NODES);
    }

    #[test]
    fn ilbc_frames_of_30_ms() {
        let _mem = host::fresh();
        unsafe { cod_ilbc_depacketize(packet(4, 0x1a, 100)) };
        assert_eq!(report(), (0, NODES + 4, 1, 480));
        assert_eq!(host::peek(JB + 0x23), 0x1b);
        assert_eq!(host::peeks(NODES, 4), [0x03f0, NODES + 2, 0x04f0, 0]);
    }

    #[test]
    fn ilbc_ragged_payload_keeps_the_nodes() {
        let _mem = host::fresh();
        unsafe { cod_ilbc_depacketize(packet(4, 0x1a, 77)) };
        assert_eq!(report().0, 3);
        assert_eq!(report().1, NODES);
    }
}
