//! Jitter buffer: the packet path, from a received packet to its frame
//! descriptor.

use crate::data::{
    COD_CH_STATUS, DecCtrl, JB_LAST_SEQ, JB_TRACE_ACTION, JB_TRACE_DECISION, JB_TRACE_RESYNC_MASK,
    RTP_RX_SSRC,
};
use crate::jb::{
    Desc, JbState, Node, jb_count_bad_packet, jb_discard, jb_discard_early, jb_discard_invalid,
    jb_discard_late, jb_resync, jb_seq_outside_span, jb_seq_outside_window, jb_statx_clear_bit,
    jb_statx_set_bit, jb_sync_init, jb_sync_update, jb_ts_outside_window, jb_update_highest_seq,
};
use crate::jb_size::jb_update_size;
use crate::mem::{U32, is_null};
use crate::rtp_rx::{
    jb_ext_seq_update, jb_rtp_check_header, jb_rtp_copy_csrc, jb_rtp_parse_header, jb_ssrc_check,
    rtcp_update_jitter,
};

/// 1 when no storage node is free.  With the free list
/// empty, the nodes of played frames become the free list, and `prev`,
/// the last node of the packet so far, gets them as its successors.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_node_alloc(jb: *mut JbState, prev: *mut Node) -> u16 {
    unsafe {
        if (*jb).free.is_null() {
            if (*jb).released.is_null() {
                return 1;
            }
            let head = (*jb).released.get();
            (*jb).free.set(head);
            (*(*jb).released_tail.get()).next.set(core::ptr::null_mut());
            if !is_null(prev) {
                (*prev).next.set(head);
            }
            (*jb).released.set(core::ptr::null_mut());
            (*jb).released_tail.set(core::ptr::null_mut());
        }
        0
    }
}

/// Note the play-out delay of the packet, report a decoder
/// or packet time that changed, and fill the packet's descriptor with
/// `node`, the first of the packet's frames.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_insert_frame(ctx: *mut DecCtrl, node: *mut Node) {
    unsafe {
        let jb = (*ctx).jb.get();
        let delay = (*jb)
            .ts
            .0
            .wrapping_sub((*jb).play_ts.0)
            .wrapping_add((*jb).play_wait as i16 as u32) as u16;
        let delay = if (delay as i16) < 0 { 0 } else { delay };
        (*jb).po_delay = delay;

        let now = (delay as u32) << 16;
        let shift = (*ctx).jb_decay_shift;
        let max = (*jb).delay_max.0;
        (*jb).delay_max = U32(if now >= max {
            now
        } else {
            let max = max.wrapping_sub(max.wrapping_sub(now) >> shift);
            if (max as i32) < 0 { 0 } else { max }
        });
        let min = (*jb).delay_min.0;
        (*jb).delay_min = U32(if now <= min {
            now
        } else {
            min.wrapping_add(now.wrapping_sub(min) >> shift)
        });
        let stats = &mut (*jb).stats;
        if delay > stats.max_po_delay {
            stats.max_po_delay = delay;
        }
        if delay < stats.min_po_delay {
            stats.min_po_delay = delay;
        }

        if (*ctx).jb_adaptive == 0 {
            if ((*jb).delay_max.0 >> 16) as u16 > (*ctx).jb_initial_size {
                jb_statx_set_bit(ctx, 8);
                jb_statx_clear_bit(ctx, 9);
            } else {
                jb_statx_clear_bit(ctx, 8);
            }
            if (((*jb).delay_min.0 >> 16) as u16) < (*ctx).jb_min_size {
                jb_statx_set_bit(ctx, 9);
                jb_statx_clear_bit(ctx, 8);
            } else {
                jb_statx_clear_bit(ctx, 9);
            }
        }

        let kind = (*jb).frame_kind;
        let coder = (*jb).coder;
        let status = COD_CH_STATUS.add((*ctx).channel as usize);
        if (kind != 0 || coder != 2) && coder != (*ctx).dec_status & 0x1f {
            (*ctx).dec_status = (*ctx).dec_status & 0xffe0 | coder;
            if (*ctx).dec_status & 0x40 != 0 {
                *status |= 1;
            }
        }
        if kind == 1 {
            let quarter = (*jb).frame_samples >> 2;
            if quarter != (*ctx).dec_status >> 8 {
                (*ctx).dec_status = (*ctx).dec_status & 0xff | quarter << 8;
                if (*ctx).dec_status & 0x80 != 0 {
                    *status |= 1;
                }
            }
        }
        if kind == 1 || kind == 2 {
            let fill = (*jb).fill.wrapping_add((*jb).frame_samples);
            (*jb).fill = if fill > 0x7fff { 0x7fff } else { fill };
        }

        let desc = slot(jb);
        (*desc).kind = kind << 8 | coder & 0xff;
        (*desc).seq = (*jb).seq;
        (*desc).ts = (*jb).ts;
        (*desc).node.set(node);
        (*jb).empty = 0;
    }
}

/// The descriptor of the packet's sequence number.
unsafe fn slot(jb: *mut JbState) -> *mut Desc {
    unsafe { (*jb).descs.get().add(((*jb).seq & 0x1f) as usize) }
}

unsafe fn slot_is_free(jb: *mut JbState) -> bool {
    unsafe { (*slot(jb)).kind >> 8 == 0xff }
}

unsafe fn count_packet(jb: *mut JbState) {
    unsafe {
        let packets = &mut (*jb).stats.packets;
        packets.0 = packets.0.saturating_add(1);
    }
}

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    #[link_name = "__carmel_call_rx_packet"]
    fn call_rx_packet(target: u32, ctx: *mut DecCtrl);
}

/// What a host test runs in place of the packet functions; the flag is
/// true for comfort noise.
#[cfg(not(target_arch = "msp430"))]
pub static mut RX_PACKET_HOOK: fn(*mut DecCtrl, bool) = |_, _| {};

/// Run the coder's packet function, which stores the frames and reports
/// in `rx_error`, `frame_kind`, and `frame_samples`.
unsafe fn store_frames(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        (*jb).rx_error = 0;
        (*jb).frame_kind = 1;
        let noise = (*(*jb).packet.get()).rtp[0] & 0x7f == 13;
        #[cfg(target_arch = "msp430")]
        if noise {
            crate::glue::cod_cn_put_frame(ctx);
        } else {
            let entry = crate::data::RX_PACKET_TBL
                .cast::<U32>()
                .add(((*jb).coder >> 1) as usize);
            call_rx_packet((*entry).0, ctx);
        }
        #[cfg(not(target_arch = "msp430"))]
        RX_PACKET_HOOK(ctx, noise);
    }
}

/// The steps that follow a stored packet on both paths.
unsafe fn stored(ctx: *mut DecCtrl, node: *mut Node) {
    unsafe {
        let jb = (*ctx).jb.get();
        jb_insert_frame(ctx, node);
        *RTP_RX_SSRC.cast::<U32>().add((*ctx).channel as usize) = (*jb).ssrc;
        jb_rtp_copy_csrc(ctx);
        jb_update_size(ctx, 0);
    }
}

unsafe fn last_seq(ctx: *mut DecCtrl) -> *mut u16 {
    unsafe { JB_LAST_SEQ.cast::<u16>().add((*ctx).channel as usize) }
}

/// A packet while the play-out waits for a stream.  The
/// first packet becomes the reference; a further one must fit the first.
/// 1 when the packet is stored.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_put_packet_unsynced(ctx: *mut DecCtrl) -> u16 {
    unsafe {
        let jb = (*ctx).jb.get();
        count_packet(jb);
        *JB_TRACE_DECISION = 1;
        *JB_TRACE_ACTION = 1;
        let decision = 'discard: {
            if jb_rtp_check_header(jb) != 0 {
                break 'discard 2;
            }
            if jb_rtp_parse_header(ctx) != 0 {
                break 'discard 3;
            }
            let mut resync = 0;
            if (*ctx).rx_unsynced == 0 {
                let other = ((*jb).ssrc.0 != (*jb).pkt_ssrc.0) as u16
                    | jb_ts_outside_window(jb, -4800, 4800)
                    | jb_seq_outside_span(jb, -0x1f, 0x1f);
                if other != 0 {
                    resync = 4;
                }
            }
            if resync == 0 && !slot_is_free(jb) {
                resync = 5;
            }
            if resync != 0 {
                *JB_TRACE_DECISION = resync;
                jb_discard(ctx);
                *JB_TRACE_RESYNC_MASK |= 1 << (*ctx).channel;
                jb_resync(ctx);
                return 0;
            }
            let node = (*jb).free.get();
            store_frames(ctx);
            if (*jb).rx_error != 0 {
                break 'discard 6;
            }
            if (*ctx).rx_unsynced != 0 {
                jb_sync_init(jb);
                (*ctx).rx_unsynced = 0;
                (*jb).resynced = 0;
            } else {
                jb_sync_update(jb);
            }
            (*jb).rec_bytes.0 = (*jb).rec_bytes.0.wrapping_add((*jb).payload_len as u32);
            (*jb).play_ts = (*jb).ref_ts;
            *(*ctx).dec_ts.get() = (*jb).ref_ts;
            stored(ctx, node);
            *last_seq(ctx) = (*jb).seq;
            return 1;
        };
        *JB_TRACE_DECISION = decision;
        jb_discard(ctx);
        0
    }
}

/// A packet of the running stream.  Stores the packet, or
/// counts the packet as invalid, early, or late; packets that fail the
/// window checks count toward a resync.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_put_packet(ctx: *mut DecCtrl) {
    unsafe {
        let jb = (*ctx).jb.get();
        count_packet(jb);
        *JB_TRACE_DECISION = 0xb;
        *JB_TRACE_ACTION = 0xb;
        let decision = 'discard: {
            if jb_rtp_check_header(jb) != 0 {
                break 'discard 0xc;
            }
            if jb_rtp_parse_header(ctx) != 0 {
                break 'discard 0xd;
            }
            // Windows: 2 s back to 30 min ahead in time, 300 packets
            // ahead, and the 31 descriptors ahead of the reference.
            let implausible = 'window: {
                if jb_ts_outside_window(jb, -16000, 14_400_000) != 0 {
                    *JB_TRACE_DECISION = 0xe;
                    jb_discard(ctx);
                    break 'window true;
                }
                if (*jb).ts.0.wrapping_sub((*jb).ref_ts.0) as i32 <= 0 {
                    *JB_TRACE_DECISION = 0xf;
                    jb_discard_late(ctx);
                    break 'window true;
                }
                if jb_seq_outside_window(jb, 1, 300) != 0 {
                    *JB_TRACE_DECISION = 0x10;
                    jb_discard(ctx);
                    break 'window true;
                }
                if jb_seq_outside_window(jb, 1, 0x1f) != 0 {
                    *JB_TRACE_DECISION = 0x11;
                    jb_discard_early(ctx);
                    break 'window true;
                }
                if (*jb).empty == 0
                    && (*jb).last_kind != 0
                    && ((*jb).ts.0.wrapping_sub((*jb).play_ts.0) as i32) < 0
                {
                    *JB_TRACE_DECISION = 0x12;
                    jb_discard_late(ctx);
                    break 'window true;
                }
                false
            };
            if implausible {
                return jb_count_bad_packet(ctx);
            }
            if !slot_is_free(jb) {
                *JB_TRACE_DECISION = 0x13;
                return jb_discard_invalid(ctx);
            }
            let mut node = (*jb).free.get();
            if (*jb).free.is_null() {
                node = (*jb).released.get();
            }
            store_frames(ctx);
            match (*jb).rx_error {
                1 => {
                    *JB_TRACE_DECISION = 0x14;
                    return jb_discard_early(ctx);
                }
                2 | 3 => break 'discard 0x15,
                _ => {}
            }
            if jb_ssrc_check(jb) != 0 {
                break 'discard 0x16;
            }
            jb_update_highest_seq(jb);
            stored(ctx, node);
            (*jb).rtcp.received.0 = (*jb).rtcp.received.0.wrapping_add(1);
            (*jb).rec_bytes.0 = (*jb).rec_bytes.0.wrapping_add((*jb).payload_len as u32);
            jb_ext_seq_update(jb, (*jb).seq);
            rtcp_update_jitter(jb, (*jb).ts.0);
            (*jb).bad_run = 0;
            *last_seq(ctx) = (*jb).seq;
            return;
        };
        *JB_TRACE_DECISION = decision;
        jb_discard(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jb::fixture::*;
    use crate::mem::{at, host};

    #[test]
    fn node_alloc_takes_over_the_released_nodes() {
        let _mem = host::fresh();
        let (_, jb) = setup();
        let prev = at::<Node>(NODES + 10);
        unsafe {
            // No node at all.
            assert_eq!(jb_node_alloc(jb, prev), 1);
            // A free node: no word changes.
            host::poke(JB + 0xe, &[NODES, NODES + 2, NODES + 4]);
            assert_eq!(jb_node_alloc(jb, prev), 0);
            assert_eq!(host::peeks(JB + 0xe, 3), [NODES, NODES + 2, NODES + 4]);
            // The released list becomes the free list behind `prev`.
            host::poke(JB + 0xe, &[0]);
            host::poke(NODES + 5, &[0x77]);
            assert_eq!(jb_node_alloc(jb, prev), 0);
            assert_eq!(host::peeks(JB + 0xe, 3), [NODES + 2, 0, 0]);
            assert_eq!(
                (host::peek(NODES + 5), host::peek(NODES + 11)),
                (0, NODES + 2)
            );
            // Without a node before, only the lists change.
            host::poke(JB + 0xe, &[0, NODES + 6, NODES + 6]);
            assert_eq!(jb_node_alloc(jb, at(0)), 0);
            assert_eq!(host::peeks(JB + 0xe, 3), [NODES + 6, 0, 0]);
            assert_eq!(host::peek(1), 0);
        }
    }

    /// A packet of the stream: sequence number, timestamp, and 160
    /// samples of coder 3.
    fn received(seq: u16, ts: u32) {
        host::poke(JB + 0x21, &[1, 0, 3, seq]);
        set_long(JB + 0x25, ts);
        host::poke(JB + 0x29, &[160]);
    }

    #[test]
    fn insert_notes_the_delay() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        host::poke(CTX + 9, &[1]);
        host::poke(CTX + 0xf, &[0x2803]);
        received(0x45, 1000);
        set_long(JB + 0x19, 900);
        host::poke(JB + 0x2c, &[20]);
        set_long(JB + 0x2e, 0x0040_0000);
        set_long(JB + 0x30, 0x0100_0000);
        host::poke(JB + 0x46, &[100, 100]);
        host::poke(JB + 0x3d, &[1]);
        unsafe { jb_insert_frame(ctx, at(NODES + 4)) };
        // 1000 - 900 + 20 samples: above the maximum, below the minimum.
        assert_eq!(host::peek(JB + 0x2b), 120);
        assert_eq!((long(JB + 0x2e), long(JB + 0x30)), (0x78_0000, 0x78_0000));
        assert_eq!(host::peeks(JB + 0x46, 2), [120, 100]);
        // Descriptor 5 of sequence number 0x45.
        assert_eq!(
            host::peeks(DESCS + 25, 5),
            [0x0103, 0x45, 1000, 0, NODES + 4]
        );
        assert_eq!((host::peek(JB + 0x2d), host::peek(JB + 0x3d)), (160, 0));
        assert_eq!((host::peek(STAT1), host::peek(STATUS)), (0, 0));

        // In between, the estimates move by 1/128 of the difference; a
        // negative delay counts as 0.
        set_long(JB + 0x2e, 0x0100_0000);
        set_long(JB + 0x30, 0x0040_0000);
        unsafe { jb_insert_frame(ctx, at(NODES + 4)) };
        assert_eq!(
            (long(JB + 0x2e), long(JB + 0x30)),
            (0x0100_0000 - 0x1_1000, 0x40_0000 + 0x7000)
        );
        set_long(JB + 0x19, 2000);
        host::poke(JB + 0x2d, &[0x7ff0]);
        unsafe { jb_insert_frame(ctx, at(NODES + 4)) };
        assert_eq!(host::peeks(JB + 0x2b, 3), [0, 20, 0x7fff]);
        assert_eq!((long(JB + 0x30), host::peek(JB + 0x47)), (0, 0));
    }

    #[test]
    fn insert_reports_a_fixed_buffer_out_of_bounds() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        host::poke(CTX + 0xf, &[0x2803]);
        host::poke(CTX + 0xb, &[0x60, 0x28]);
        received(1, 1000);
        // A delay of 0x70 is above the size of 0x60.
        set_long(JB + 0x30, 0xffff_ffff);
        set_long(JB + 0x19, 1000 - 0x70);
        unsafe { jb_insert_frame(ctx, at(NODES)) };
        assert_eq!(host::peek(STAT1), 0x100);
        // A delay of 0x20 pulls the minimum below 0x28; the maximum
        // decays from 0x70 and stays above.
        set_long(JB + 0x19, 1000 - 0x20);
        unsafe { jb_insert_frame(ctx, at(NODES)) };
        assert_eq!(host::peek(STAT1), 0x200);
        // Both inside.
        set_long(JB + 0x2e, 0x30_0000);
        set_long(JB + 0x19, 1000 - 0x30);
        set_long(JB + 0x30, 0x30_0000);
        unsafe { jb_insert_frame(ctx, at(NODES)) };
        assert_eq!(host::peek(STAT1), 0);
    }

    #[test]
    fn insert_reports_a_changed_decoder() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        host::poke(CTX + 9, &[1]);
        // Another coder with the report enabled: DEC-CHG.
        host::poke(CTX + 0xf, &[0x2844]);
        received(1, 0);
        unsafe { jb_insert_frame(ctx, at(NODES)) };
        assert_eq!((host::peek(CTX + 0xf), host::peek(STATUS)), (0x2843, 1));
        // Another packet time: the high byte takes a quarter of the
        // samples, and bit 7 enables the report.
        host::poke(STATUS, &[0]);
        host::poke(JB + 0x29, &[80]);
        unsafe { jb_insert_frame(ctx, at(NODES)) };
        assert_eq!((host::peek(CTX + 0xf), host::peek(STATUS)), (0x1443, 0));
        host::poke(CTX + 0xf, &[0x28c3]);
        unsafe { jb_insert_frame(ctx, at(NODES)) };
        assert_eq!((host::peek(CTX + 0xf), host::peek(STATUS)), (0x14c3, 1));
        // Comfort noise without a frame changes no status and no fill.
        host::poke(STATUS, &[0]);
        host::poke(JB + 0x21, &[0, 0, 2]);
        host::poke(JB + 0x2d, &[0]);
        unsafe { jb_insert_frame(ctx, at(NODES)) };
        assert_eq!((host::peek(CTX + 0xf), host::peek(STATUS)), (0x14c3, 0));
        assert_eq!((host::peek(JB + 0x2d), host::peek(DESCS + 5)), (0, 0x0002));
        // A packet without a frame of another coder reports.
        host::poke(JB + 0x23, &[5]);
        unsafe { jb_insert_frame(ctx, at(NODES)) };
        assert_eq!((host::peek(CTX + 0xf), host::peek(STATUS)), (0x14c5, 1));
    }

    static mut RX_ERROR: u16 = 0;

    fn packet_fn(ctx: *mut DecCtrl, noise: bool) {
        unsafe {
            let jb = (*ctx).jb.get();
            (*jb).rx_error = RX_ERROR;
            (*jb).frame_samples = if noise { 0 } else { 160 };
        }
    }

    /// A stream with payload type 8 as coder 3, a free buffer, and the
    /// timestamp counter at 10,000.
    fn stream() -> (*mut DecCtrl, *mut JbState) {
        let (ctx, jb) = setup();
        unsafe {
            RX_ERROR = 0;
            RX_PACKET_HOOK = packet_fn;
            crate::jb::jb_reset(ctx);
        }
        host::poke(PT_TABLE + 1, &[0x0800]);
        set_long(0xee5, 10_000);
        (ctx, jb)
    }

    fn rtp(pt: u16, seq: u16, ts: u32, ssrc: u32) {
        host::poke(
            PACKET,
            &[
                0,
                86,
                0x8000 | pt,
                seq,
                (ts >> 16) as u16,
                ts as u16,
                (ssrc >> 16) as u16,
                ssrc as u16,
            ],
        );
    }

    fn trace() -> (u16, u16) {
        (host::peek(0xfffa), host::peek(0xfffb))
    }

    #[test]
    fn first_packet_becomes_the_reference() {
        let _mem = host::fresh();
        let (ctx, _) = stream();
        host::poke(CTX + 0x10, &[1]);
        host::poke(CTX + 0x15, &[0x5600]);
        host::poke(JB + 0x14, &[1]);
        rtp(8, 0x105, 4000, 0xabcd);
        unsafe { assert_eq!(jb_put_packet_unsynced(ctx), 1) };
        assert_eq!(trace(), (1, 1));
        assert_eq!((long(JB + 0x40), long(JB + 0x60)), (1, 160));
        assert_eq!((host::peek(CTX + 0x10), host::peek(JB + 0x14)), (0, 0));
        assert_eq!((long(JB + 0x19), long(0x5600)), (4000, 4000));
        assert_eq!(host::peeks(DESCS + 25, 5), [0x0103, 0x105, 4000, 0, NODES]);
        assert_eq!(
            (long(0xef7 + 2 * CHANNEL), host::peek(0x42e4 + CHANNEL)),
            (0xabcd, 0x105)
        );
        // A fixed buffer of the default size.
        assert_eq!(long(JB + 0x34), 0x80_0000);

        // The next packet of the stream updates the reference data.
        rtp(8, 0x106, 4160, 0xabcd);
        unsafe { assert_eq!(jb_put_packet_unsynced(ctx), 1) };
        assert_eq!((long(JB + 0x69), host::peek(JB + 0x1f)), (2, 0x106));
        assert_eq!(host::peek(DESCS + 30), 0x0103);
    }

    #[test]
    fn unsynced_refusals() {
        let _mem = host::fresh();
        let (ctx, _) = stream();
        host::poke(CTX + 0x10, &[1]);
        // Version 1, then a payload type without a coder.
        rtp(8, 1, 0, 0);
        host::poke(PACKET + 2, &[0x4008]);
        unsafe { assert_eq!(jb_put_packet_unsynced(ctx), 0) };
        assert_eq!((trace(), host::peek(JB + 0x42)), ((2, 2), 1));
        rtp(9, 1, 0, 0);
        unsafe { assert_eq!(jb_put_packet_unsynced(ctx), 0) };
        assert_eq!((trace(), host::peek(JB + 0x42)), ((3, 2), 2));
        // The packet function refuses.
        unsafe { RX_ERROR = 2 };
        rtp(8, 1, 0, 0);
        unsafe { assert_eq!(jb_put_packet_unsynced(ctx), 0) };
        assert_eq!((trace(), host::peek(JB + 0x42)), ((6, 2), 3));
        assert_eq!((host::peek(CTX + 0x10), long(JB + 0x40)), (1, 3));
    }

    #[test]
    fn unsynced_packet_that_does_not_fit_resyncs() {
        let _mem = host::fresh();
        let (ctx, _) = stream();
        host::poke(CTX + 0x10, &[1]);
        rtp(8, 0x105, 4000, 0xabcd);
        unsafe { assert_eq!(jb_put_packet_unsynced(ctx), 1) };
        for (seq, ts, ssrc, decision) in [
            (0x106, 4160, 0xabce, 4),
            (0x106, 4000 + 4801, 0xabcd, 4),
            (0x105 + 0x20, 4160, 0xabcd, 4),
            (0x105, 4000, 0xabcd, 5),
        ] {
            host::poke(JB + 0x45, &[0]);
            rtp(8, seq, ts, ssrc);
            unsafe { assert_eq!(jb_put_packet_unsynced(ctx), 0) };
            assert_eq!(trace(), (decision, 7));
            assert_eq!((host::peek(JB + 0x45), host::peek(CTX + 0x10)), (1, 1));
            assert_eq!(host::peek(0xfff9), 1 << CHANNEL);
            rtp(8, 0x105, 4000, 0xabcd);
            unsafe { assert_eq!(jb_put_packet_unsynced(ctx), 1) };
        }
    }

    /// A running stream: reference 0x100 at timestamp 8000, play-out at
    /// 8000.
    fn running() -> (*mut DecCtrl, *mut JbState) {
        let (ctx, jb) = stream();
        host::poke(JB + 0x16, &[0x100]);
        set_long(JB + 0x17, 8000);
        set_long(JB + 0x19, 8000);
        host::poke(JB + 0x1f, &[0x100]);
        set_long(JB + 0x65, 0xabcd);
        set_long(JB + 0x67, 0xabcd);
        (ctx, jb)
    }

    #[test]
    fn running_stream_stores_the_packet() {
        let _mem = host::fresh();
        let (ctx, _) = running();
        host::poke(JB + 0x1e, &[2]);
        rtp(8, 0x102, 8320, 0xabcd);
        unsafe { jb_put_packet(ctx) };
        assert_eq!(trace(), (0xb, 0xb));
        assert_eq!(host::peeks(DESCS + 10, 5), [0x0103, 0x102, 8320, 0, NODES]);
        assert_eq!(
            (long(JB + 0x40), long(JB + 0x69), long(JB + 0x60)),
            (1, 1, 160)
        );
        assert_eq!((host::peek(JB + 0x1f), long(JB + 0x6b)), (0x102, 0x102));
        assert_eq!(
            (host::peek(JB + 0x1e), host::peek(0x42e4 + CHANNEL)),
            (0, 0x102)
        );
        assert_eq!(long(JB + 0x70), 10_000 - 8320);
        // With the free list empty, the descriptor takes the released
        // nodes.
        host::poke(JB + 0xe, &[0, NODES + 8]);
        rtp(8, 0x103, 8480, 0xabcd);
        unsafe { jb_put_packet(ctx) };
        assert_eq!(host::peek(DESCS + 19), NODES + 8);
    }

    #[test]
    fn running_stream_refusals() {
        let _mem = host::fresh();
        let (ctx, _) = running();
        // (sequence number, timestamp, decision, action, invalid, late,
        // early, bad run)
        for (seq, ts, decision, action, counts) in [
            (0x102, 8000u32.wrapping_sub(16001), 0xe, 6, [1, 0, 0, 1]),
            (0x102, 8000, 0xf, 6, [1, 1, 0, 1]),
            (0x100 + 301, 8160, 0x10, 6, [1, 0, 0, 1]),
            (0x100, 8160, 0x10, 6, [1, 0, 0, 1]),
            (0x100 + 0x20, 8160, 0x11, 6, [1, 0, 1, 1]),
        ] {
            host::poke(JB + 0x42, &[0, 0, 0]);
            host::poke(JB + 0x1e, &[0]);
            rtp(8, seq, ts, 0xabcd);
            unsafe { jb_put_packet(ctx) };
            assert_eq!(trace(), (decision, action), "{seq:x} {ts}");
            let mut found = host::peeks(JB + 0x42, 3);
            found.push(host::peek(JB + 0x1e));
            assert_eq!(found, counts, "{seq:x} {ts}");
        }
        // Behind the play-out, which has played a frame.
        host::poke(JB + 0x42, &[0, 0, 0]);
        host::poke(JB + 0x3d, &[0]);
        host::poke(JB + 0x1b, &[1]);
        set_long(JB + 0x19, 8400);
        rtp(8, 0x102, 8320, 0xabcd);
        unsafe { jb_put_packet(ctx) };
        assert_eq!((trace(), host::peek(JB + 0x43)), ((0x12, 6), 1));
        // The same packet passes after a lost frame or with the buffer
        // empty, and its copy finds the descriptor taken.
        host::poke(JB + 0x1b, &[0]);
        unsafe { jb_put_packet(ctx) };
        assert_eq!(trace(), (0xb, 0xb));
        unsafe { jb_put_packet(ctx) };
        assert_eq!((trace(), host::peek(JB + 0x42)), ((0x13, 3), 2));
    }

    #[test]
    fn running_stream_packet_function_and_source() {
        let _mem = host::fresh();
        let (ctx, _) = running();
        rtp(8, 0x102, 8320, 0xabcd);
        for (error, decision, action, counts) in [
            (1, 0x14, 3, [1, 0, 1]),
            (2, 0x15, 2, [1, 0, 0]),
            (3, 0x15, 2, [1, 0, 0]),
        ] {
            host::poke(JB + 0x42, &[0, 0, 0]);
            unsafe {
                RX_ERROR = error;
                jb_put_packet(ctx);
            }
            assert_eq!(
                (trace(), host::peeks(JB + 0x42, 3)),
                ((decision, action), counts.to_vec())
            );
        }
        // The first packet of another source is dropped, the second
        // switches.
        unsafe { RX_ERROR = 0 };
        host::poke(JB + 0x42, &[0]);
        rtp(8, 0x102, 8320, 0x1234);
        unsafe { jb_put_packet(ctx) };
        assert_eq!((trace(), host::peek(JB + 0x42)), ((0x16, 2), 1));
        assert_eq!(host::peek(DESCS + 10), 0xff00);
        unsafe { jb_put_packet(ctx) };
        assert_eq!((trace(), long(JB + 0x65)), ((0xb, 0xb), 0x1234));
        assert_eq!(long(0xef7 + 2 * CHANNEL), 0x1234);
        // Header errors.
        host::poke(PACKET + 2, &[0x4008]);
        unsafe { jb_put_packet(ctx) };
        assert_eq!(trace(), (0xc, 2));
        rtp(9, 0x103, 8480, 0x1234);
        unsafe { jb_put_packet(ctx) };
        assert_eq!(trace(), (0xd, 2));
    }
}
