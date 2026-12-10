//! Jitter buffer: the play-out.

use crate::data::{COD_FRAME_LEN_TBL, DBG_FLAGS, DecCtrl};
use crate::jb::{Desc, JbState, jb_shift_time};
use crate::jb_adjust::jb_calc_size_adjust;
use crate::jb_store::jb_frame_store_read;
use crate::mem::U32;
use crate::sys::util_add32_sat;

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// The trace routine: see `trace::cod_trace_send`.
    pub(crate) fn cod_trace_send(kind: u16, jb: *mut JbState, r2: *mut u16, r6: *mut u16);
}

/// What the host's stand-in for `cod_trace_send` saw.
#[cfg(not(target_arch = "msp430"))]
pub mod host {
    /// Data addresses of the state and of the control block, and the
    /// kind, of the last `cod_trace_send`.
    pub static mut TRACE_SENT: Option<(u16, u16, u16)> = None;
}

#[cfg(not(target_arch = "msp430"))]
pub(crate) unsafe fn cod_trace_send(kind: u16, jb: *mut JbState, r2: *mut u16, r6: *mut u16) {
    use crate::mem::addr;
    let (jb, ctx) = match kind {
        0 => (addr(r2), addr(r6)),
        _ => (addr(jb), addr(r2)),
    };
    unsafe { host::TRACE_SENT = Some((jb, ctx, kind)) }
}

/// The high byte of a descriptor's kind, with sign: -1 is free.
unsafe fn kind_of(desc: *mut Desc) -> i16 {
    unsafe { ((*desc).kind as i16) >> 8 }
}

/// The descriptor after `desc` in the ring of 32.
unsafe fn desc_after(jb: *mut JbState, desc: *mut Desc) -> *mut Desc {
    unsafe {
        let descs = (*jb).descs.get();
        let next = desc.wrapping_add(1);
        if next < descs.wrapping_add(32) {
            next
        } else {
            descs
        }
    }
}

/// The descriptor of the highest sequence number.
unsafe fn desc_of_highest(jb: *mut JbState) -> *mut Desc {
    unsafe {
        (*jb)
            .descs
            .get()
            .wrapping_add(((*jb).highest_seq & 0x1f) as usize)
    }
}

/// Samples of a frame without a storage node: the coder's frame length,
/// or the configured one for a coder without an entry.
unsafe fn frame_len(ctx: *mut DecCtrl, coder: u16) -> u16 {
    unsafe {
        let samples = (*COD_FRAME_LEN_TBL)[(coder & 0x1f) as usize];
        if samples != 0 {
            samples
        } else {
            (*ctx).frame_samples
        }
    }
}

/// Set `next` to the head's descriptor when the head holds
/// a frame, else to the first descriptor in use after the head, up to the
/// one of the highest sequence number, else to 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_find_next_frame(jb: *mut JbState) {
    unsafe {
        let mut desc = (*jb).read.get();
        (*jb).next.set(core::ptr::null_mut());
        if kind_of(desc) > 0 {
            (*jb).next.set(desc);
            return;
        }
        let end = desc_of_highest(jb);
        while desc != end {
            desc = desc_after(jb, desc);
            if kind_of(desc) != -1 {
                (*jb).next.set(desc);
                return;
            }
        }
    }
}

/// Move the head packet's first frame to the released
/// nodes, a ring through `released_tail`, and step the packet's timestamp
/// over the frame.  A packet without further frames frees the descriptor,
/// and the head moves on unless the next packet is still ahead in time.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_release_frame(jb: *mut JbState) {
    unsafe {
        let desc = (*jb).read.get();
        let node = (*desc).node.get();
        let ts = (*desc).ts.0.wrapping_add(((*node).slot_len & 0xff) as u32);
        (*desc).ts = U32(ts);
        (*desc).node.set((*node).next.get());
        if (*jb).released_tail.is_null() {
            (*jb).released.set(node);
        } else {
            (*(*jb).released_tail.get()).next.set(node);
        }
        (*jb).released_tail.set(node);
        (*node).next.set((*jb).released.get());

        if !(*desc).node.is_null() {
            // Kind 2 with one frame left: that frame is the packet's last,
            // and the packet goes on as one without a frame.
            let kind = (*desc).kind;
            if (kind as i16) >> 8 == 2 && (*(*desc).node.get()).next.is_null() {
                (*desc).kind = kind & 0xff;
            }
            return;
        }
        (*desc).kind = 0xff00;
        let next = desc_after(jb, desc);
        if desc == desc_of_highest(jb) {
            (*jb).empty = 1;
        }
        if kind_of(next) == -1 || ts >= (*next).ts.0 {
            (*jb).read.set(next);
            (*jb).head_moved = 1;
        }
    }
}

/// Copy the head packet's first frame from the frame store
/// to the decoder's frame.  A packet without a frame, `DecFrame::kind` 0,
/// is copied once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_fetch_frame_payload(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let frame = (*jb).frame.get();
        let desc = (*jb).read.get();
        if (*desc).node.is_null() {
            return;
        }
        if (*frame).kind == 0 {
            if (*jb).fetched == 1 {
                return;
            }
            (*jb).fetched = 1;
        }
        let slot = (*(*desc).node.get()).slot_len >> 8;
        jb_frame_store_read((&raw mut (*frame).payload).cast(), slot, (*ctx).channel);
    }
}

/// Copy the oldest released frame to the decoder's frame,
/// with the frame's length.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_fetch_released_payload(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let slot_len = (*(*jb).released.get()).slot_len;
        let frame = (*jb).frame.get();
        (*frame).samples = slot_len & 0xff;
        jb_frame_store_read(
            (&raw mut (*frame).payload).cast(),
            slot_len >> 8,
            (*ctx).channel,
        );
    }
}

/// Free the head's descriptor and make `next` the head.  A
/// packet without a frame gives its node back to the free list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_drop_head_packet(jb: *mut JbState) {
    unsafe {
        let desc = (*jb).read.get();
        if kind_of(desc) == 0 {
            (*(*desc).node.get()).next.set((*jb).free.get());
            (*jb).free.set((*desc).node.get());
            (*desc).node.set(core::ptr::null_mut());
            (*jb).fetched = 0;
        }
        (*desc).kind = 0xff00;
        (*jb).read.set((*jb).next.get());
        (*jb).head_moved = 1;
    }
}

/// Apply `adjust` to the play-out time.  With a frame at
/// the head, the time first snaps to the frame, and a negative adjustment
/// skips the frame.  Without one, the play-out jumps to the next packet
/// once the time has reached that packet, and counts the samples moved.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_apply_adjust(jb: *mut JbState) {
    unsafe {
        let head = (*jb).read.get();
        if kind_of(head) > 0 {
            let late = (*jb).play_ts.0.wrapping_sub((*head).ts.0);
            jb_shift_time(jb, late as i16);
            let adjust = (*jb).adjust as i16;
            if adjust >= 0 {
                return;
            }
            jb_shift_time(jb, adjust);
            let fill = (*jb).fill.wrapping_add(adjust as u16);
            (*jb).fill = (fill as i16).max(0) as u16;
            let skipped = ((*jb).adjust as i16).wrapping_neg() as u16;
            util_add32_sat(&raw mut (*jb).stats.events[4], skipped as u32);
            jb_release_frame(jb);
            return;
        }

        let adjust = (*jb).adjust as i16;
        if adjust != 0 {
            jb_shift_time(jb, adjust);
            (*jb).shifted = U32((*jb).shifted.0.wrapping_add((*jb).adjust as i16 as u32));
        }
        if (*jb).next.is_null() {
            return;
        }
        let next = (*jb).next.get();
        if ((*jb).play_ts.0.wrapping_sub((*next).ts.0) as i32) < 0 {
            return;
        }
        let head_free = kind_of(head) == -1;
        jb_drop_head_packet(jb);
        let head = (*jb).read.get();
        let late = (*jb).play_ts.0.wrapping_sub((*head).ts.0) as i16;
        jb_shift_time(jb, late);
        let shifted = (*jb).shifted.0.wrapping_add(late as u32);
        (*jb).shifted = U32(shifted);
        if head_free {
            if shifted as i32 >= 0 {
                util_add32_sat(&raw mut (*jb).stats.events[2], shifted);
                let shifted = (*jb).shifted.0;
                let rest = (*jb).stats.events[1].0;
                (*jb).stats.events[1] = U32(if shifted > rest {
                    0
                } else {
                    rest.wrapping_sub(shifted)
                });
            } else {
                util_add32_sat(
                    &raw mut (*jb).stats.events[3],
                    (*jb).shifted.0.wrapping_neg(),
                );
            }
        }
        (*jb).shifted = U32(0);
    }
}

/// Hand the decoder the frame at the head: the packet's
/// next frame, the comfort noise frame of a packet without frames, or a
/// lost frame, for which bit 7 of the configuration replays the oldest
/// released frame.  A frame of 21 samples or more of a sample-based coder
/// is split: `split_rest` holds the samples of the later parts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_get_frame(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let desc = (*jb).read.get();
        let frame = (*jb).frame.get();
        let kind = kind_of(desc) as u16;
        (*frame).kind = kind;
        if kind != 0xffff {
            jb_fetch_frame_payload(ctx);
            (*frame).coder = (*desc).kind & 0xff;
            if kind == 0 {
                (*frame).samples = frame_len(ctx, (*frame).coder);
                util_add32_sat(&raw mut (*jb).stats.events[6], (*frame).samples as u32);
            } else {
                (*frame).samples = (*(*desc).node.get()).slot_len & 0xff;
            }
            (*jb).ref_ts = (*desc).ts;
            (*jb).ref_seq = (*desc).seq;
            if (*jb).head_moved == 1 && !(*jb).released.is_null() {
                (*(*jb).released_tail.get()).next.set((*jb).free.get());
                (*jb).free.set((*jb).released.get());
                (*jb).released_tail.set(core::ptr::null_mut());
                (*jb).released.set(core::ptr::null_mut());
            }
            (*jb).head_moved = 0;
            if kind != 0 {
                let fill = (*jb).fill.wrapping_sub((*frame).samples);
                (*jb).fill = (fill as i16).max(0) as u16;
                *(*ctx).dec_ts.get() = U32((*desc).ts.0.wrapping_add((*jb).play_pos as u32));
                jb_release_frame(jb);
            }
            (*jb).last_kind = (*frame).kind;
        } else {
            if (*ctx).jb_cfg & 0x80 != 0 && !(*jb).released.is_null() {
                (*frame).kind = 1;
                jb_fetch_released_payload(ctx);
                (*frame).coder = (*frame).prev_coder;
                // The ring turns by one frame.
                (*jb)
                    .released_tail
                    .set((*(*jb).released_tail.get()).next.get());
                (*jb).released.set((*(*jb).released.get()).next.get());
            } else {
                (*frame).samples = frame_len(ctx, (*frame).prev_coder);
                (*frame).coder = (*frame).prev_coder;
            }
            let event = if (*jb).empty != 0 { 0 } else { 1 };
            util_add32_sat(&raw mut (*jb).stats.events[event], (*frame).samples as u32);
            (*jb).last_kind = 0xffff;
        }

        let samples = (*frame).samples;
        (*jb).play_ts = U32((*jb).play_ts.0.wrapping_add(samples as u32));
        (*jb).play_wait = samples.wrapping_sub((*jb).play_pos);
        (*jb).play_len = samples;
        (*jb).split_rest = 0;
        if (*frame).kind != 1 {
            return;
        }
        let coder = (*frame).coder;
        if !(coder == 0x10 || coder >> 1 == 1 || coder >> 1 == 0xf || coder >> 2 == 1) {
            return;
        }
        if samples <= 20 {
            return;
        }
        if samples >= 30 {
            (*jb).play_len = 20;
            (*jb).split_rest = samples.wrapping_sub(20);
            (*frame).samples = 20;
        } else {
            (*jb).play_len = samples.wrapping_sub(10);
            (*jb).split_rest = 10;
            (*frame).samples = (*jb).play_len;
        }
    }
}

/// The decoder tick asks for the next frame, with
/// interrupts masked.  The rest of a split frame comes first: the payload
/// moves down over the part played.  Else the size adjustment runs, bits
/// of the configuration limit the adjustment, and the play-out moves and
/// takes a frame.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_playout_tick(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        let frame = (*jb).frame.get();
        let saved = crate::mem::irq_save();
        if (*jb).split_rest != 0 {
            let samples = (*frame).samples;
            // Words of the part played: two samples a word, and five for
            // coder 0x10.
            let mut words = samples >> 1;
            if (*frame).coder == 0x10 {
                words = 0;
                while words.wrapping_mul(5) < samples {
                    words = words.wrapping_add(1);
                }
            }
            let payload = (&raw mut (*frame).payload).cast::<u16>();
            // A part of more than 40 words, from a damaged sample count, moves
            // no word.
            for i in 0..40u16.saturating_sub(words) {
                *payload.wrapping_add(i as usize) =
                    *payload.wrapping_add(i.wrapping_add(words) as usize);
            }
            let rest = (*jb).split_rest;
            let (part, rest) = if rest <= 20 {
                (rest, 0)
            } else if rest >= 30 {
                (20, rest.wrapping_sub(20))
            } else {
                (rest.wrapping_sub(10), 10)
            };
            (*jb).play_len = part;
            (*frame).samples = part;
            (*jb).split_rest = rest;
            crate::mem::irq_restore(saved);
            return;
        }

        jb_find_next_frame(jb);
        jb_calc_size_adjust(ctx);
        if *DBG_FLAGS & 0x200 != 0 {
            cod_trace_send(1, jb, ctx.cast(), core::ptr::null_mut());
        }
        let cfg = (*ctx).jb_cfg;
        if (*ctx).jb_adaptive == 0 && cfg & 0x10 != 0 {
            (*jb).adjust = 0;
        }
        if cfg & 2 != 0 && cfg & 0x20 != 0 {
            // Adjustments of 80 samples at most, 200 frames apart.
            if (*jb).adjust_wait != 0 {
                (*jb).adjust_wait = (*jb).adjust_wait.wrapping_sub(1);
                (*jb).adjust = 0;
            } else {
                let adjust = (*jb).adjust as i16;
                if adjust >= 0x50 {
                    (*jb).adjust = 0x50;
                    (*jb).adjust_wait = 0xc8;
                } else if adjust > -0x50 {
                    (*jb).adjust = 0;
                } else {
                    (*jb).adjust = 0xffb0;
                    (*jb).adjust_wait = 0xc8;
                }
            }
        }
        jb_apply_adjust(jb);
        jb_get_frame(ctx);
        if (*jb).empty != 0 {
            (*jb).fill = 0;
        }
        crate::mem::irq_restore(saved);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jb::fixture::*;
    use crate::mem::host;

    const FREE: u16 = 0xff00;
    /// Storage nodes of the tests, and the decoder's timestamp.
    const A: u16 = NODES;
    const B: u16 = NODES + 2;
    const C: u16 = NODES + 4;
    const DEC_TS: u16 = 0x5600;
    const LEN_TBL: u16 = 0x439d;

    fn desc(i: u16) -> u16 {
        DESCS + 5 * i
    }

    /// The fixture with all descriptors free.
    fn setup_free() -> (*mut DecCtrl, *mut JbState) {
        let pointers = setup();
        for i in 0..32 {
            host::poke(desc(i), &[FREE]);
        }
        host::poke(CTX + 0x15, &[DEC_TS]);
        pointers
    }

    fn set_desc(i: u16, kind: u16, seq: u16, ts: u32, node: u16) {
        host::poke(desc(i), &[kind, seq, ts as u16, (ts >> 16) as u16, node]);
    }

    /// The first word of a slot of the fixture's channel in the frame
    /// store.
    fn slot(i: u16) -> u16 {
        0x7380 + CHANNEL * 0x320 + i * 40
    }

    fn fill_slot(i: u16, base: u16) {
        let words: Vec<u16> = (0..40).map(|w| base + w).collect();
        host::poke(slot(i), &words);
    }

    #[test]
    fn next_frame_is_the_head_or_the_first_descriptor_in_use() {
        let _mem = host::fresh();
        let (_, jb) = setup_free();
        // The head holds a frame.
        host::poke(desc(0), &[0x0103]);
        host::poke(JB + 0xc, &[0x1234]);
        unsafe { jb_find_next_frame(jb) };
        assert_eq!(host::peek(JB + 0xc), desc(0));
        // A packet without a frame at the head does not count, but one
        // further on does.
        host::poke(desc(0), &[0x0003]);
        host::poke(desc(2), &[0x0003]);
        host::poke(JB + 0x1f, &[0x43]);
        unsafe { jb_find_next_frame(jb) };
        assert_eq!(host::peek(JB + 0xc), desc(2));
        // The search ends at the highest sequence number.
        host::poke(JB + 0x1f, &[0x41]);
        unsafe { jb_find_next_frame(jb) };
        assert_eq!(host::peek(JB + 0xc), 0);
        // With the head there, no descriptor is read.
        host::poke(JB + 0xb, &[desc(1)]);
        host::poke(JB + 0xc, &[0x1234]);
        unsafe { jb_find_next_frame(jb) };
        assert_eq!(host::peek(JB + 0xc), 0);
    }

    #[test]
    fn next_frame_search_wraps() {
        let _mem = host::fresh();
        let (_, jb) = setup_free();
        host::poke(JB + 0xb, &[desc(31)]);
        host::poke(JB + 0x1f, &[1]);
        host::poke(desc(1), &[0x0103]);
        unsafe { jb_find_next_frame(jb) };
        assert_eq!(host::peek(JB + 0xc), desc(1));
    }

    #[test]
    fn drop_frees_the_node_of_a_packet_without_a_frame() {
        let _mem = host::fresh();
        let (_, jb) = setup_free();
        set_desc(0, 0x000d, 0, 0, A);
        host::poke(JB + 0xc, &[desc(3)]);
        host::poke(JB + 0xe, &[C]);
        host::poke(JB + 0x15, &[1]);
        unsafe { jb_drop_head_packet(jb) };
        assert_eq!((host::peek(A + 1), host::peek(JB + 0xe)), (C, A));
        assert_eq!((host::peek(desc(0)), host::peek(desc(0) + 4)), (FREE, 0));
        assert_eq!(host::peek(JB + 0x15), 0);
        assert_eq!((host::peek(JB + 0xb), host::peek(JB + 0x3f)), (desc(3), 1));
    }

    #[test]
    fn drop_of_other_packets_keeps_the_nodes() {
        let _mem = host::fresh();
        let (_, jb) = setup_free();
        set_desc(0, 0x0103, 0, 0, A);
        host::poke(JB + 0xc, &[desc(3)]);
        host::poke(JB + 0xe, &[C]);
        host::poke(JB + 0x15, &[1]);
        unsafe { jb_drop_head_packet(jb) };
        assert_eq!((host::peek(A + 1), host::peek(JB + 0xe)), (0, C));
        assert_eq!((host::peek(desc(0)), host::peek(desc(0) + 4)), (FREE, A));
        assert_eq!(host::peek(JB + 0x15), 1);
        assert_eq!((host::peek(JB + 0xb), host::peek(JB + 0x3f)), (desc(3), 1));
    }

    #[test]
    fn release_builds_the_ring_and_frees_the_used_packet() {
        let _mem = host::fresh();
        let (_, jb) = setup_free();
        set_desc(0, 0x0103, 9, 1000, A);
        host::poke(A, &[0x0250, B]);
        host::poke(B, &[0x0350, 0]);
        host::poke(JB + 0x1f, &[0x20]);
        unsafe { jb_release_frame(jb) };
        // The first frame is a ring of one, and the packet goes on.
        assert_eq!(host::peeks(desc(0), 5), [0x0103, 9, 1080, 0, B]);
        assert_eq!(host::peeks(JB + 0xf, 2), [A, A]);
        assert_eq!(host::peek(A + 1), A);
        assert_eq!(host::peeks(JB + 0x3d, 3), [0, 0, 0]);
        assert_eq!(host::peek(JB + 0xb), desc(0));
        // The last frame: the ring grows at the tail, the descriptor of
        // the highest sequence number empties the buffer, and the head
        // moves to the free descriptor.
        unsafe { jb_release_frame(jb) };
        assert_eq!(host::peeks(desc(0), 5), [FREE, 9, 1160, 0, 0]);
        assert_eq!(host::peeks(JB + 0xf, 2), [A, B]);
        assert_eq!((host::peek(A + 1), host::peek(B + 1)), (B, A));
        assert_eq!(host::peeks(JB + 0x3d, 3), [1, 0, 1]);
        assert_eq!(host::peek(JB + 0xb), desc(1));
    }

    #[test]
    fn head_waits_for_a_packet_ahead_in_time() {
        let _mem = host::fresh();
        let (_, jb) = setup_free();
        host::poke(JB + 0xb, &[desc(31)]);
        host::poke(JB + 0x1f, &[0]);
        set_desc(31, 0x0103, 31, 1000, A);
        host::poke(A, &[0x0250, 0]);
        set_desc(0, 0x0103, 32, 1081, B);
        unsafe { jb_release_frame(jb) };
        assert_eq!(host::peeks(desc(31), 5), [FREE, 31, 1080, 0, 0]);
        assert_eq!(host::peeks(JB + 0x3d, 3), [0, 0, 0]);
        assert_eq!(host::peek(JB + 0xb), desc(31));
        // A packet that follows at once takes the head, around the ring.
        set_desc(31, 0x0103, 31, 1001, A);
        host::poke(A, &[0x0250, 0]);
        host::poke(JB + 0xf, &[0, 0]);
        unsafe { jb_release_frame(jb) };
        assert_eq!((host::peek(JB + 0xb), host::peek(JB + 0x3f)), (desc(0), 1));
    }

    #[test]
    fn last_frame_of_kind_two_turns_the_packet_into_one_without_frames() {
        let _mem = host::fresh();
        let (_, jb) = setup_free();
        set_desc(0, 0x0203, 9, 1000, A);
        host::poke(A, &[0x0250, B]);
        host::poke(B, &[0x0350, C]);
        host::poke(C, &[0x0402, 0]);
        unsafe { jb_release_frame(jb) };
        assert_eq!(host::peeks(desc(0), 5), [0x0203, 9, 1080, 0, B]);
        unsafe { jb_release_frame(jb) };
        assert_eq!(host::peeks(desc(0), 5), [0x0003, 9, 1160, 0, C]);
    }

    #[test]
    fn frame_payload_comes_from_the_node_of_the_head() {
        let _mem = host::fresh();
        let (ctx, _) = setup_free();
        fill_slot(3, 0x100);
        fill_slot(4, 0x200);
        // No node: no copy.
        set_desc(0, 0x0103, 0, 0, 0);
        host::poke(FRAME + 1, &[1]);
        unsafe { jb_fetch_frame_payload(ctx) };
        assert_eq!(host::peek(FRAME + 4), 0);
        // A frame of a packet with frames.
        host::poke(desc(0) + 4, &[A]);
        host::poke(A, &[0x0350, 0]);
        unsafe { jb_fetch_frame_payload(ctx) };
        assert_eq!(host::peeks(FRAME + 4, 40), host::peeks(slot(3), 40));
        assert_eq!(host::peek(JB + 0x15), 0);
        // The frame of a packet without frames is copied once.
        host::poke(FRAME + 1, &[0]);
        host::poke(A, &[0x0450, 0]);
        unsafe { jb_fetch_frame_payload(ctx) };
        assert_eq!(host::peeks(FRAME + 4, 40), host::peeks(slot(4), 40));
        assert_eq!(host::peek(JB + 0x15), 1);
        host::poke(A, &[0x0350, 0]);
        unsafe { jb_fetch_frame_payload(ctx) };
        assert_eq!(host::peek(FRAME + 4), 0x200);
    }

    #[test]
    fn released_payload_comes_with_the_length() {
        let _mem = host::fresh();
        let (ctx, _) = setup_free();
        fill_slot(3, 0x100);
        host::poke(JB + 0xf, &[B, A]);
        host::poke(B, &[0x0328, A]);
        unsafe { jb_fetch_released_payload(ctx) };
        assert_eq!(host::peek(FRAME), 0x28);
        assert_eq!(host::peeks(FRAME + 4, 40), host::peeks(slot(3), 40));
    }

    #[test]
    fn adjust_snaps_to_the_frame_at_the_head() {
        let _mem = host::fresh();
        let (_, jb) = setup_free();
        set_desc(0, 0x0103, 9, 1000, A);
        host::poke(A, &[0x0250, B]);
        set_long(JB + 0x19, 1010);
        set_long(JB + 0x2e, 0x20_0000);
        set_long(JB + 0x30, 0);
        host::poke(JB + 0x2d, &[0x60]);
        host::poke(JB + 0x3a, &[5]);
        unsafe { jb_apply_adjust(jb) };
        // The time goes back by 10 samples, and a positive adjustment
        // waits.
        assert_eq!(long(JB + 0x19), 1000);
        assert_eq!((long(JB + 0x2e), long(JB + 0x30)), (0x2a_0000, 0x0a_0000));
        assert_eq!((host::peek(JB + 0x2d), host::peek(desc(0) + 4)), (0x60, A));
        assert_eq!(long(JB + 0x52), 0);
    }

    #[test]
    fn negative_adjust_skips_the_frame_at_the_head() {
        let _mem = host::fresh();
        let (_, jb) = setup_free();
        set_desc(0, 0x0103, 9, 1000, A);
        host::poke(A, &[0x0250, B]);
        set_long(JB + 0x19, 1000);
        set_long(JB + 0x2e, 0x30_0000);
        set_long(JB + 0x30, 0x10_0000);
        host::poke(JB + 0x2d, &[0x60]);
        host::poke(JB + 0x3a, &[0xffe0]);
        unsafe { jb_apply_adjust(jb) };
        assert_eq!(long(JB + 0x19), 1032);
        assert_eq!((long(JB + 0x2e), long(JB + 0x30)), (0x10_0000, 0));
        assert_eq!((host::peek(JB + 0x2d), long(JB + 0x52)), (0x40, 0x20));
        // The frame is released.
        assert_eq!(host::peeks(desc(0), 5), [0x0103, 9, 1080, 0, B]);
        assert_eq!(host::peeks(JB + 0xf, 2), [A, A]);
        // The fill stops at 0.
        host::poke(JB + 0x2d, &[0x10]);
        host::poke(B, &[0x0350, C]);
        unsafe { jb_apply_adjust(jb) };
        assert_eq!((host::peek(JB + 0x2d), long(JB + 0x52)), (0, 0x40));
    }

    #[test]
    fn adjust_without_a_frame_moves_the_time() {
        let _mem = host::fresh();
        let (_, jb) = setup_free();
        set_long(JB + 0x19, 1000);
        set_long(JB + 0x58, 7);
        host::poke(JB + 0x3a, &[0xfffd]);
        unsafe { jb_apply_adjust(jb) };
        assert_eq!((long(JB + 0x19), long(JB + 0x58)), (1003, 4));
        // The next packet is ahead: only the adjustment applies.
        host::poke(JB + 0x3a, &[0]);
        host::poke(JB + 0xc, &[desc(2)]);
        set_desc(2, 0x0103, 2, 1004, A);
        unsafe { jb_apply_adjust(jb) };
        assert_eq!((long(JB + 0x19), long(JB + 0x58)), (1003, 4));
        assert_eq!((host::peek(JB + 0xb), host::peek(JB + 0x3f)), (desc(0), 0));
    }

    #[test]
    fn jump_over_a_gap_counts_the_samples() {
        let _mem = host::fresh();
        let (_, jb) = setup_free();
        set_long(JB + 0x19, 1000);
        host::poke(JB + 0xc, &[desc(2)]);
        set_desc(2, 0x0103, 2, 900, A);
        set_long(JB + 0x58, 20);
        set_long(JB + 0x4c, 500);
        set_long(JB + 0x2e, 0x10_0000);
        unsafe { jb_apply_adjust(jb) };
        assert_eq!((host::peek(JB + 0xb), host::peek(JB + 0x3f)), (desc(2), 1));
        // The time goes back by 100 samples; with the 20 from before, the
        // increments count 120, which the lost samples give back.
        assert_eq!((long(JB + 0x19), long(JB + 0x2e)), (900, 0x74_0000));
        assert_eq!((long(JB + 0x4e), long(JB + 0x4c)), (120, 380));
        assert_eq!(long(JB + 0x58), 0);

        // More than the lost samples clears their count.
        host::poke(JB + 0xb, &[desc(3)]);
        host::poke(JB + 0xc, &[desc(4)]);
        set_desc(4, 0x0103, 4, 500, B);
        unsafe { jb_apply_adjust(jb) };
        assert_eq!((long(JB + 0x4e), long(JB + 0x4c)), (520, 0));

        // A negative sum counts as a decrement.
        host::poke(JB + 0xb, &[desc(5)]);
        host::poke(JB + 0xc, &[desc(6)]);
        set_desc(6, 0x0103, 6, 400, C);
        set_long(JB + 0x58, -150i32 as u32);
        unsafe { jb_apply_adjust(jb) };
        assert_eq!((long(JB + 0x19), long(JB + 0x50)), (400, 50));
        assert_eq!((long(JB + 0x4e), long(JB + 0x58)), (520, 0));
    }

    #[test]
    fn jump_from_a_packet_without_a_frame_counts_no_event() {
        let _mem = host::fresh();
        let (_, jb) = setup_free();
        set_desc(0, 0x000d, 0, 800, A);
        host::poke(JB + 0xe, &[C]);
        host::poke(JB + 0xc, &[desc(1)]);
        set_desc(1, 0x0103, 1, 960, B);
        set_long(JB + 0x19, 1000);
        set_long(JB + 0x58, 20);
        unsafe { jb_apply_adjust(jb) };
        assert_eq!(host::peeks(JB + 0xb, 4), [desc(1), desc(1), NODES, A]);
        assert_eq!(host::peek(A + 1), C);
        assert_eq!((long(JB + 0x19), long(JB + 0x58)), (960, 0));
        assert_eq!(host::peeks(JB + 0x4a, 14), [0; 14]);
    }

    /// A head packet of one frame of `len` samples in slot 1.
    fn voice(coder: u16, len: u16) {
        set_desc(0, 0x0100 | coder, 7, 1000, A);
        host::poke(A, &[0x0100 | len, 0]);
        host::poke(JB + 0xb, &[desc(0)]);
        host::poke(JB + 0xf, &[0, 0]);
        set_long(JB + 0x19, 1000);
    }

    #[test]
    fn frame_of_a_packet() {
        let _mem = host::fresh();
        let (ctx, _) = setup_free();
        fill_slot(1, 0x100);
        voice(8, 0x50);
        host::poke(JB, &[4]);
        host::poke(JB + 0x2d, &[0x60]);
        // The head moved, so the released nodes go to the free list.
        host::poke(JB + 0x3f, &[1]);
        host::poke(JB + 0xe, &[C, B, B]);
        host::poke(B, &[0x0550, B]);
        // The next packet follows at once.
        set_desc(1, 0x0108, 8, 1080, 0);
        unsafe { jb_get_frame(ctx) };
        assert_eq!(host::peeks(FRAME, 3), [0x50, 1, 8]);
        assert_eq!(host::peeks(FRAME + 4, 40), host::peeks(slot(1), 40));
        assert_eq!(host::peeks(JB + 0x16, 3), [7, 1000, 0]);
        assert_eq!(host::peek(B + 1), C);
        // The frame's node is the only released one, and the free list
        // starts at the nodes released before.
        assert_eq!(host::peeks(JB + 0xe, 3), [B, A, A]);
        assert_eq!(host::peek(JB + 0x2d), 0x10);
        assert_eq!(long(DEC_TS), 1004);
        assert_eq!(host::peeks(desc(0), 5), [FREE, 7, 1080, 0, 0]);
        assert_eq!((host::peek(JB + 0xb), host::peek(JB + 0x3f)), (desc(1), 1));
        assert_eq!(host::peek(JB + 0x1b), 1);
        assert_eq!(long(JB + 0x19), 1080);
        assert_eq!(host::peeks(JB + 1, 1), [0x50]);
        assert_eq!((host::peek(JB + 0x2c), host::peek(JB + 0x3b)), (0x4c, 0));
    }

    #[test]
    fn fill_stops_at_zero() {
        let _mem = host::fresh();
        let (ctx, _) = setup_free();
        voice(8, 0x50);
        host::poke(JB + 0x2d, &[0x4f]);
        // The head did not move: the released nodes stay.
        host::poke(JB + 0xe, &[C, B, B]);
        host::poke(B, &[0x0550, B]);
        unsafe { jb_get_frame(ctx) };
        assert_eq!(host::peek(JB + 0x2d), 0);
        assert_eq!(host::peeks(JB + 0xe, 3), [C, B, A]);
        assert_eq!((host::peek(B + 1), host::peek(A + 1)), (A, B));
    }

    #[test]
    fn comfort_noise_frame_stays_at_the_head() {
        let _mem = host::fresh();
        let (ctx, _) = setup_free();
        fill_slot(1, 0x100);
        set_desc(0, 0x000d, 7, 1000, A);
        host::poke(A, &[0x0102, 0]);
        host::poke(LEN_TBL + 0xd, &[0x50]);
        host::poke(CTX + 0xe, &[0xa0]);
        host::poke(JB + 0x2d, &[0x60]);
        set_long(JB + 0x19, 1000);
        unsafe { jb_get_frame(ctx) };
        assert_eq!(host::peeks(FRAME, 3), [0x50, 0, 0xd]);
        assert_eq!(host::peek(FRAME + 4), 0x100);
        assert_eq!((long(JB + 0x56), host::peek(JB + 0x15)), (0x50, 1));
        assert_eq!(host::peeks(desc(0), 5), [0x000d, 7, 1000, 0, A]);
        assert_eq!((host::peek(JB + 0x2d), host::peek(JB + 0x1b)), (0x60, 0));
        assert_eq!(host::peeks(JB + 0xf, 2), [0, 0]);
        assert_eq!((long(JB + 0x19), long(DEC_TS)), (1080, 0));
        // A coder without a frame length takes the configured one.
        host::poke(LEN_TBL + 0xd, &[0]);
        unsafe { jb_get_frame(ctx) };
        assert_eq!((host::peek(FRAME), long(JB + 0x56)), (0xa0, 0xf0));
        assert_eq!((long(JB + 0x19), host::peek(JB + 1)), (1240, 0xa0));
    }

    #[test]
    fn lost_frame_takes_the_coder_of_the_frame_before() {
        let _mem = host::fresh();
        let (ctx, _) = setup_free();
        host::poke(FRAME + 3, &[3]);
        host::poke(LEN_TBL + 3, &[0x50]);
        host::poke(CTX + 0xe, &[0xa0]);
        host::poke(JB, &[0x10]);
        set_long(JB + 0x19, 1000);
        // Released nodes without bit 7 of the configuration: no replay.
        host::poke(JB + 0xf, &[A, A]);
        unsafe { jb_get_frame(ctx) };
        assert_eq!(host::peeks(FRAME, 3), [0x50, 0xffff, 3]);
        assert_eq!((long(JB + 0x4c), long(JB + 0x4a)), (0x50, 0));
        assert_eq!(host::peek(JB + 0x1b), 0xffff);
        assert_eq!(long(JB + 0x19), 1080);
        assert_eq!(host::peeks(JB + 1, 1), [0x50]);
        assert_eq!((host::peek(JB + 0x2c), host::peek(JB + 0x3b)), (0x40, 0));
        assert_eq!(host::peeks(JB + 0xf, 2), [A, A]);
        // An empty buffer counts the other event, and a coder without a
        // frame length takes the configured one.
        host::poke(JB + 0x3d, &[1]);
        host::poke(FRAME + 3, &[9]);
        unsafe { jb_get_frame(ctx) };
        assert_eq!(host::peeks(FRAME, 3), [0xa0, 0xffff, 9]);
        assert_eq!((long(JB + 0x4c), long(JB + 0x4a)), (0x50, 0xa0));
    }

    #[test]
    fn lost_frame_replays_the_released_frames_in_turn() {
        let _mem = host::fresh();
        let (ctx, _) = setup_free();
        fill_slot(5, 0x100);
        fill_slot(6, 0x200);
        host::poke(CTX + 8, &[0x80]);
        host::poke(FRAME + 3, &[8]);
        host::poke(JB + 0xf, &[A, B]);
        host::poke(A, &[0x0550, B]);
        host::poke(B, &[0x0628, A]);
        set_long(JB + 0x19, 1000);
        unsafe { jb_get_frame(ctx) };
        assert_eq!(host::peeks(FRAME, 3), [0x50, 1, 8]);
        assert_eq!(host::peek(FRAME + 4), 0x100);
        assert_eq!(host::peeks(JB + 0xf, 2), [B, A]);
        assert_eq!((long(JB + 0x4c), host::peek(JB + 0x1b)), (0x50, 0xffff));
        unsafe { jb_get_frame(ctx) };
        assert_eq!(host::peeks(FRAME, 3), [0x28, 1, 8]);
        assert_eq!(host::peek(FRAME + 4), 0x200);
        assert_eq!(host::peeks(JB + 0xf, 2), [A, B]);
        assert_eq!((long(JB + 0x4c), long(JB + 0x19)), (0x78, 1120));
    }

    #[test]
    fn long_frames_of_sample_coders_are_split() {
        let _mem = host::fresh();
        let (ctx, _) = setup_free();
        // Coder, samples, and then the first part and the rest.
        for (coder, len, part, rest) in [
            (2, 80, 20, 60),
            (3, 30, 20, 10),
            (0x10, 29, 19, 10),
            (0x1e, 21, 11, 10),
            (0x1f, 20, 20, 0),
            (4, 40, 20, 20),
            (7, 40, 20, 20),
            (8, 40, 40, 0),
            (1, 40, 40, 0),
            (0x11, 40, 40, 0),
        ] {
            voice(coder, len);
            host::poke(JB, &[0]);
            unsafe { jb_get_frame(ctx) };
            assert_eq!(
                (host::peek(JB + 1), host::peek(JB + 0x3b), host::peek(FRAME)),
                (part, rest, part),
                "coder {coder:#x}"
            );
            // The wait and the time take the whole frame.
            assert_eq!(
                (host::peek(JB + 0x2c), long(JB + 0x19)),
                (len, 1000 + len as u32)
            );
        }
    }

    #[test]
    fn tick_plays_the_rest_of_a_split_frame() {
        let _mem = host::fresh();
        let (ctx, _) = setup_free();
        let payload: Vec<u16> = (0..40).map(|i| 100 + i).collect();
        host::poke(FRAME, &[20, 1, 2, 2]);
        host::poke(FRAME + 4, &payload);
        host::poke(FRAME + 44, &[0x7777]);
        host::poke(JB + 0x3b, &[55]);
        host::poke(JB + 0xc, &[0x1234]);
        unsafe {
            host::poke(0xfffc, &[0]);
            jb_playout_tick(ctx);
        }
        // 20 samples are 10 words; the last 10 words stay.
        let mut expected: Vec<u16> = (10..40).map(|i| 100 + i).collect();
        expected.extend((30..40).map(|i| 100 + i));
        assert_eq!(host::peeks(FRAME + 4, 40), expected);
        assert_eq!(
            (host::peek(JB + 1), host::peek(FRAME), host::peek(JB + 0x3b)),
            (20, 20, 35)
        );
        unsafe { jb_playout_tick(ctx) };
        assert_eq!(host::peek(FRAME + 4), 120);
        assert_eq!(
            (host::peek(JB + 1), host::peek(FRAME), host::peek(JB + 0x3b)),
            (20, 20, 15)
        );
        unsafe { jb_playout_tick(ctx) };
        assert_eq!(
            (host::peek(JB + 1), host::peek(FRAME), host::peek(JB + 0x3b)),
            (15, 15, 0)
        );
        // No other step of the play-out ran.
        assert_eq!(host::peek(JB + 0xc), 0x1234);
        assert_eq!(host::peek(0xfffc), 0);

        // 21 to 29 samples leave 10 for the last part.
        host::poke(JB + 0x3b, &[25]);
        unsafe { jb_playout_tick(ctx) };
        assert_eq!(
            (host::peek(JB + 1), host::peek(FRAME), host::peek(JB + 0x3b)),
            (15, 15, 10)
        );
        assert_eq!(host::peek(FRAME + 44), 0x7777);
    }

    #[test]
    fn tick_moves_five_samples_a_word_for_coder_0x10() {
        let _mem = host::fresh();
        let (ctx, _) = setup_free();
        let payload: Vec<u16> = (0..40).map(|i| 100 + i).collect();
        // 13 samples round up to 3 words.
        host::poke(FRAME, &[13, 1, 0x10, 0x10]);
        host::poke(FRAME + 4, &payload);
        host::poke(JB + 0x3b, &[10]);
        unsafe { jb_playout_tick(ctx) };
        assert_eq!(host::peeks(FRAME + 4, 2), [103, 104]);
        assert_eq!(host::peeks(FRAME + 40, 4), [139, 137, 138, 139]);
    }

    #[test]
    fn tick_traces_and_takes_a_frame() {
        let _mem = host::fresh();
        let (ctx, _) = setup_free();
        host::poke(0x6b, &[0x200]);
        // A fixed buffer with bit 4 drops the adjustment.
        host::poke(CTX + 8, &[0x10]);
        host::poke(JB + 0x3a, &[9]);
        host::poke(JB + 0xc, &[0x1234]);
        host::poke(JB + 0x2d, &[0x33]);
        host::poke(JB + 0x3d, &[1]);
        host::poke(CTX + 0xe, &[0xa0]);
        set_long(JB + 0x19, 1000);
        unsafe {
            host::poke(0xfffc, &[0]);
            super::host::TRACE_SENT = None;
            jb_playout_tick(ctx);
            assert_ne!(host::peek(0xfffc), 0);
            assert_eq!({ super::host::TRACE_SENT }, Some((JB, CTX, 1)));
        }
        assert_eq!((host::peek(JB + 0xc), host::peek(JB + 0x3a)), (0, 0));
        // The lost frame of an empty buffer.
        assert_eq!((host::peek(FRAME), long(JB + 0x4a)), (0xa0, 0xa0));
        assert_eq!((long(JB + 0x19), long(JB + 0x58)), (1160, 0));
        assert_eq!(host::peek(JB + 0x2d), 0);

        // Without the trace bit and with frames in the buffer.
        host::poke(0x6b, &[0xfdff]);
        host::poke(JB + 0x3d, &[0]);
        host::poke(JB + 0x2d, &[0x33]);
        unsafe {
            super::host::TRACE_SENT = None;
            jb_playout_tick(ctx);
            assert_eq!({ super::host::TRACE_SENT }, None);
        }
        assert_eq!(host::peek(JB + 0x2d), 0x33);
    }

    #[test]
    fn tick_limits_the_adjustment() {
        let _mem = host::fresh();
        let (ctx, _) = setup_free();
        // Adjustment and wait before, and after.
        for (cfg, adaptive, adjust, wait, new_adjust, new_wait) in [
            (0x22, 0, 100, 0, 0x50, 0xc8),
            (0x22, 0, 0x50, 0, 0x50, 0xc8),
            (0x22, 0, 0x4f, 0, 0, 0),
            (0x22, 0, 0xffb1, 0, 0, 0),
            (0x22, 0, 0xffb0, 0, 0xffb0, 0xc8),
            (0x22, 0, 0x8000, 0, 0xffb0, 0xc8),
            (0x22, 0, 100, 5, 0, 4),
            (0x02, 0, 100, 5, 100, 5),
            (0x20, 0, 100, 5, 100, 5),
            (0x32, 0, 100, 5, 0, 4),
            (0x10, 1, 100, 0, 100, 0),
        ] {
            host::poke(CTX + 8, &[cfg, adaptive]);
            // State that makes `jb_calc_size_adjust` ask for `adjust` with
            // a free head: half of the size plus the low limit, or minus
            // the delay above a band of 0.
            host::poke(JB + 0x3c, &[wait]);
            if (adjust as i16) > 0 {
                host::poke(JB + 0x2e, &[0, 0, 0, 0, 1, 0, 0, 2 * adjust - 1]);
            } else {
                let over = adjust.wrapping_neg();
                host::poke(JB + 0x2e, &[0, over, 0, over, 0, 0, 0, 0]);
            }
            set_long(JB + 0x19, 1000);
            set_long(JB + 0x58, 0);
            unsafe { jb_playout_tick(ctx) };
            assert_eq!(
                (host::peek(JB + 0x3a), host::peek(JB + 0x3c)),
                (new_adjust, new_wait),
                "{cfg:#x} {adjust:#x} {wait}"
            );
            // The adjustment moved the time, before the lost frame of 0
            // samples.
            assert_eq!(
                long(JB + 0x19),
                1000u32.wrapping_sub(new_adjust as i16 as u32)
            );
            assert_eq!(long(JB + 0x58), new_adjust as i16 as u32);
        }
    }
}
