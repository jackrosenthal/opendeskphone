//! RTP receiver: header checks and the receive statistics for RTCP.

use crate::data::{DecCtrl, RTP_TIMESTAMP};
use crate::jb::JbState;
use crate::mem::U32;

/// Start the receive statistics at the packet, with `received` packets.
pub unsafe fn rtcp_start(jb: &mut JbState, received: u32) {
    unsafe {
        let rtcp = &mut jb.rtcp;
        rtcp.received = U32(received);
        rtcp.ext_max_seq = U32(jb.seq as u32);
        rtcp.base_seq = jb.seq;
        rtcp.jitter = U32(0);
        rtcp.transit = U32((*RTP_TIMESTAMP).0.wrapping_sub(jb.ts.0));
        rtcp.expected_prior = U32(0);
        rtcp.received_prior = U32(0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rtcp_clear_rx_stats(jb: *mut JbState) {
    unsafe { (&raw mut (*jb).rtcp).write_bytes(0, 1) }
}

/// The interarrival jitter of RFC 3550 for a packet with
/// timestamp `ts`; a transit difference counts up to 800,000.
#[inline(never)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rtcp_update_jitter(jb: *mut JbState, ts: u32) {
    unsafe {
        let rtcp = &mut (*jb).rtcp;
        let transit = (*RTP_TIMESTAMP).0.wrapping_sub(ts);
        let d = (transit.wrapping_sub(rtcp.transit.0) as i32)
            .unsigned_abs()
            .min(0xc3500);
        rtcp.transit = U32(transit);
        let jitter = rtcp.jitter.0;
        rtcp.jitter = U32(jitter.wrapping_add(d.wrapping_sub(jitter.wrapping_add(8) >> 4)));
    }
}

/// Extend the highest sequence number with the count of
/// wraps.  A step of 3000 or more changes no word.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_ext_seq_update(jb: *mut JbState, seq: u16) {
    unsafe {
        let ext = &mut (*jb).rtcp.ext_max_seq;
        let old = ext.0;
        if seq.wrapping_sub(old as u16) >= 3000 {
            return;
        }
        let cycles = ((old >> 16) as u16).wrapping_add((seq < old as u16) as u16);
        *ext = U32((cycles as u32) << 16 | seq as u32);
    }
}

/// 1 for the first packet of another source, which the
/// caller drops; the second packet in a row switches the stream.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_ssrc_check(jb: *mut JbState) -> u16 {
    unsafe {
        let jb = &mut *jb;
        let ssrc = jb.pkt_ssrc;
        if jb.ssrc.0 != ssrc.0 {
            if jb.new_ssrc.0 != ssrc.0 {
                jb.new_ssrc = ssrc;
                return 1;
            }
            jb.ssrc = ssrc;
            rtcp_start(jb, 0);
        }
        jb.new_ssrc = ssrc;
        0
    }
}

/// 1 unless the packet is RTP version 2 with room for its
/// header, extension, and padding.  Stores the payload's length and
/// address.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_rtp_check_header(jb: *mut JbState) -> u16 {
    unsafe {
        let pkt = (*jb).packet.get();
        let head = (*pkt).head;
        let rtp = (&raw mut (*pkt).rtp).cast::<u16>();
        let flags = *rtp;
        if flags >> 14 != 2 {
            return 1;
        }
        let odd = head & 0x2000 != 0;
        let bytes = ((head & 0xff) << 1).wrapping_sub(odd as u16);
        let mut words = 6 + ((flags & 0xf00) >> 8 << 1);
        if flags & 0x1000 != 0 {
            words = (words + 2).wrapping_add(*rtp.add(words as usize + 1) << 1);
        }
        let header = words << 1;
        let mut padding = 0;
        if flags & 0x2000 != 0 {
            let last = *(&raw mut (*pkt).head).add((bytes.wrapping_add(1) >> 1) as usize);
            padding = if odd { last >> 8 } else { last & 0xff };
        }
        if bytes <= header.wrapping_add(padding) {
            return 1;
        }
        (*jb).payload_len = bytes.wrapping_sub(header).wrapping_sub(padding);
        (*jb)
            .payload
            .set(rtp.add((header.wrapping_add(1) >> 1) as usize));
        0
    }
}

/// 1 for a payload type that the channel's table lacks.
/// Stores the coder, the timestamp, the source, and the sequence number.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_rtp_parse_header(ctx: *mut DecCtrl) -> u16 {
    unsafe {
        let jb = &mut *(*ctx).jb.get();
        let rtp = &(*jb.packet.get()).rtp;
        let pt = rtp[0] & 0x7f;
        let mut coder = 0;
        if pt != 13 {
            let mut entry = (*ctx).pt_table.get();
            loop {
                if *entry >> 8 & 0x7f == pt {
                    break;
                }
                entry = entry.add(1);
                coder += 1;
                if coder >= 30 {
                    return 1;
                }
            }
        }
        jb.coder = coder + 2;
        jb.ts = U32((rtp[2] as u32) << 16 | rtp[3] as u32);
        jb.pkt_ssrc = U32((rtp[4] as u32) << 16 | rtp[5] as u32);
        jb.seq = rtp[1];
        0
    }
}

/// Keep up to two contributing sources of the packet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_rtp_copy_csrc(ctx: *mut DecCtrl) {
    unsafe {
        let pkt = (*(*ctx).jb.get()).packet.get();
        let count = ((*pkt).rtp[0] & 0xf00) >> 8;
        let mut word = (&raw const (*pkt).csrc).cast::<u16>();
        let mut csrc = (&raw mut (*ctx).csrc).cast::<U32>();
        let mut n = 0;
        while n < count && n < 2 {
            *csrc = U32((*word as u32) << 16 | *word.add(1) as u32);
            word = word.add(2);
            csrc = csrc.add(1);
            n += 1;
        }
        (*ctx).csrc_count = n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jb::fixture::*;
    use crate::mem::host;

    #[test]
    fn extended_sequence_number() {
        let _mem = host::fresh();
        let (_, jb) = setup();
        for (old, seq, new) in [
            (0x0001_fff0, 0x0002, 0x0002_0002),
            (0x0001_0005, 0x0003, 0x0001_0005),
            (0x0001_0005, 0x0bbc, 0x0001_0bbc),
            (0x0001_0005, 0x0bbd, 0x0001_0005),
            (0xffff_ffff, 0x0000, 0x0000_0000),
        ] {
            set_long(JB + 0x6b, old);
            unsafe { jb_ext_seq_update(jb, seq) };
            assert_eq!(long(JB + 0x6b), new);
        }
    }

    #[test]
    fn jitter_follows_the_transit_difference() {
        let _mem = host::fresh();
        let (_, jb) = setup();
        set_long(0xee5, 10_000);
        set_long(JB + 0x70, 900);
        set_long(JB + 0x6e, 160);
        unsafe { rtcp_update_jitter(jb, 9_000) };
        // |1000 - 900| - (160 + 8) / 16
        assert_eq!((long(JB + 0x70), long(JB + 0x6e)), (1000, 250));
        set_long(0xee5, 0x8000_0000);
        unsafe { rtcp_update_jitter(jb, 0) };
        assert_eq!(long(JB + 0x6e), 250 + 800_000 - 16);
        set_long(JB + 0x70, 0x8000_0000);
        set_long(0xee5, 0);
        unsafe { rtcp_update_jitter(jb, 0) };
        assert_eq!(long(JB + 0x6e), 800_234 + 800_000 - 50_015);
    }

    #[test]
    fn second_packet_of_a_new_source_switches() {
        let _mem = host::fresh();
        let (_, jb) = setup();
        set_long(0xee5, 700);
        set_long(JB + 0x65, 0x1111);
        set_long(JB + 0x67, 0x1111);
        set_long(JB + 0x63, 0x2222);
        set_long(JB + 0x69, 50);
        host::poke(JB + 0x24, &[9, 100, 0]);
        unsafe { assert_eq!(jb_ssrc_check(jb), 1) };
        assert_eq!((long(JB + 0x65), long(JB + 0x67)), (0x1111, 0x2222));
        assert_eq!(long(JB + 0x69), 50);
        unsafe { assert_eq!(jb_ssrc_check(jb), 0) };
        assert_eq!((long(JB + 0x65), long(JB + 0x67)), (0x2222, 0x2222));
        assert_eq!(host::peeks(JB + 0x69, 9), [0, 0, 9, 0, 9, 0, 0, 600, 0]);
        // The old source in between forgets the new one.
        set_long(JB + 0x63, 0x3333);
        unsafe { assert_eq!(jb_ssrc_check(jb), 1) };
        set_long(JB + 0x63, 0x2222);
        unsafe { assert_eq!(jb_ssrc_check(jb), 0) };
        assert_eq!(long(JB + 0x67), 0x2222);
        set_long(JB + 0x63, 0x3333);
        unsafe { assert_eq!(jb_ssrc_check(jb), 1) };
    }

    /// Put an RTP packet of `bytes` bytes behind the mailbox header.
    fn packet(bytes: u16, rtp: &[u16]) {
        let odd = if bytes & 1 != 0 { 0x2000 } else { 0 };
        host::poke(PACKET, &[0, odd | bytes.div_ceil(2)]);
        host::poke(PACKET + 2, rtp);
    }

    fn check(jb: *mut JbState) -> (u16, u16, u16) {
        let failed = unsafe { jb_rtp_check_header(jb) };
        (
            failed,
            host::peek(JB + 0x27),
            host::peek(JB + 0x28).wrapping_sub(PACKET + 2),
        )
    }

    #[test]
    fn header_lengths() {
        let _mem = host::fresh();
        let (_, jb) = setup();
        // Plain: 12 bytes of header.
        packet(172, &[0x8000]);
        assert_eq!(check(jb), (0, 160, 6));
        // Two sources.
        packet(172, &[0x8200]);
        assert_eq!(check(jb), (0, 152, 10));
        // An extension of 3 words of 32 bits behind one source.
        let mut rtp = [0u16; 12];
        rtp[0] = 0x9100;
        rtp[9] = 3;
        packet(172, &rtp);
        assert_eq!(check(jb), (0, 140, 16));
        // Padding of 4 bytes, counted in the last byte.
        let mut rtp = [0u16; 86];
        rtp[0] = 0xa000;
        rtp[85] = 0x0004;
        packet(172, &rtp);
        assert_eq!(check(jb), (0, 156, 6));
        // An odd length has the last byte in the high half.
        rtp[85] = 0x0300;
        packet(171, &rtp);
        assert_eq!(check(jb), (0, 156, 6));
    }

    #[test]
    fn header_refusals() {
        let _mem = host::fresh();
        let (_, jb) = setup();
        host::poke(JB + 0x27, &[0x77, PACKET + 2]);
        for (bytes, flags) in [(172, 0x4000), (12, 0x8000), (19, 0x8200), (11, 0x8000)] {
            packet(bytes, &[flags]);
            assert_eq!(check(jb), (1, 0x77, 0));
        }
        // Padding that fills the packet.
        packet(14, &[0xa000, 0, 0, 0, 0, 0, 0x0002]);
        assert_eq!(check(jb), (1, 0x77, 0));
        packet(13, &[0x8000]);
        assert_eq!(check(jb), (0, 1, 6));
    }

    #[test]
    fn payload_type_gives_the_coder() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        host::poke(PT_TABLE + 5, &[0x0812]);
        host::poke(PT_TABLE + 29, &[0xe000]);
        packet(172, &[0x8088, 0x1234, 0xaaaa, 0xbbbb, 0xcccc, 0xdddd]);
        unsafe { assert_eq!(jb_rtp_parse_header(ctx), 0) };
        assert_eq!(host::peeks(JB + 0x23, 4), [7, 0x1234, 0xbbbb, 0xaaaa]);
        assert_eq!(long(JB + 0x63), 0xcccc_dddd);
        // The last entry, with the marker bit set in the packet.
        packet(172, &[0x80e0]);
        unsafe { assert_eq!(jb_rtp_parse_header(ctx), 0) };
        assert_eq!(host::peek(JB + 0x23), 31);
        // Comfort noise needs no entry.
        packet(172, &[0x800d]);
        unsafe { assert_eq!(jb_rtp_parse_header(ctx), 0) };
        assert_eq!(host::peek(JB + 0x23), 2);
        // No entry: no word changes.
        packet(172, &[0x8063, 0x9999]);
        unsafe { assert_eq!(jb_rtp_parse_header(ctx), 1) };
        assert_eq!(host::peeks(JB + 0x23, 2), [2, 0x1234]);
    }

    #[test]
    fn two_contributing_sources_at_most() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        let rtp = [0x8300, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6];
        packet(172, &rtp);
        unsafe { jb_rtp_copy_csrc(ctx) };
        assert_eq!(host::peeks(CTX + 0x1d, 5), [2, 2, 1, 4, 3]);
        packet(172, &[0x8100, 0, 0, 0, 0, 0, 7, 8]);
        unsafe { jb_rtp_copy_csrc(ctx) };
        assert_eq!(host::peeks(CTX + 0x1d, 5), [1, 8, 7, 4, 3]);
        packet(172, &[0x8000]);
        unsafe { jb_rtp_copy_csrc(ctx) };
        assert_eq!(host::peeks(CTX + 0x1d, 5), [0, 8, 7, 4, 3]);
    }
}
