//! Jitter buffer.

use crate::cmd::{Cmd, command_error};
use crate::data::{
    COD_CH_MEM_TABLE, COD_CH_STATUS, COD_DEC_CTRL, DecCtrl, JB_TRACE_ACTION, JB_TRACE_RESYNC_MASK,
    STAT1_SHADOW,
};
use crate::jb_size::jb_update_size;
use crate::mem::{Ptr, U32, at};
use crate::rtp_rx::rtcp_update_jitter;
use crate::sys::util_add32_sat;

/// Jitter buffer and RTP receiver state of a coder channel; `DecCtrl::jb`
/// holds the address.
#[repr(C)]
pub struct JbState {
    /// Samples of the current frame that the decoder tick has played.
    pub play_pos: u16,
    /// Samples of the current frame, or 0xffff before the first.
    pub play_len: u16,
    /// Samples before the end of a frame at which the decoder tick hands
    /// the next frame to the ring; 4 after the decoder task was late.
    pub lead: u16,
    /// Samples in the play-out ring.
    pub ring_fill: u16,
    /// The high-pass filter's correction, and the tick's output sample.
    pub hp: u16,
    pub sample: u16,
    /// The play-out ring of 250 samples, and where the tick reads and the
    /// next frame goes.
    pub ring: Ptr<u16>,
    pub ring_read: Ptr<u16>,
    pub ring_write: Ptr<u16>,
    pub packet: Ptr<RxPacket>,
    /// The 32 frame descriptors; a packet's descriptor is the one of the
    /// low five bits of the sequence number.
    pub descs: Ptr<Desc>,
    /// The descriptor that the play-out reads.
    pub read: Ptr<Desc>,
    /// The next descriptor with a frame, or 0.
    pub next: Ptr<Desc>,
    pub nodes: Ptr<Node>,
    /// Free storage nodes, linked.
    pub free: Ptr<Node>,
    /// Nodes of played frames, which `free` takes over when empty.
    pub released: Ptr<Node>,
    pub released_tail: Ptr<Node>,
    pub frame: Ptr<DecFrame>,
    /// The concealment's block of addresses, or 0 before the decoder
    /// set the concealment up.
    pub plc: Ptr<u16>,
    /// 1 after a comfort noise frame, which sets the decoder up again.
    pub after_noise: u16,
    /// 1 from a resync until the next packet becomes the reference.
    pub resynced: u16,
    /// 1 once the play-out copied a payload of the head packet.
    pub fetched: u16,
    /// Sequence number and timestamp of the play-out's reference packet.
    pub ref_seq: u16,
    pub ref_ts: U32,
    /// Timestamp that the play-out has reached.
    pub play_ts: U32,
    /// Frames left in the packet played last, or 0xffff for a lost frame.
    pub last_kind: u16,
    /// State of the decoder tick's start phase.
    pub sync_state: u16,
    /// Ticks of the start phase before the reference packet plays.
    pub start_wait: u16,
    /// Packets in a row that failed the window checks.
    pub bad_run: u16,
    pub highest_seq: u16,
    /// What a packet function reports: 1 no storage node, 2 or 3 a bad
    /// payload length.
    pub rx_error: u16,
    /// What a packet function reports: 1 frames stored, 0 the comfort
    /// noise frame.
    pub frame_kind: u16,
    /// Samples that the decoder task left in the frame for the ring.
    pub frame_ready: u16,
    /// The packet's coder: 2 plus the index into the payload type table.
    pub coder: u16,
    pub seq: u16,
    pub ts: U32,
    /// Payload bytes and the payload's first word.
    pub payload_len: u16,
    pub payload: Ptr<u16>,
    /// Samples of the packet's frames.
    pub frame_samples: u16,
    /// Concealed samples that wait to be played.
    pub plc_left: u16,
    pub po_delay: u16,
    /// Samples until the decoder tick asks for the next frame.
    pub play_wait: u16,
    /// Samples in the buffer.
    pub fill: u16,
    /// Slowly decaying maximum and minimum of the play-out delay, in
    /// samples times 0x10000.
    pub delay_max: U32,
    pub delay_min: U32,
    /// Limits of the size, in samples.
    pub low_limit: u16,
    pub high_limit: u16,
    /// The high word is the size that `ECMD_COD_CHJBSTAT` reports.
    pub buf_size: U32,
    /// Smoothed jitter estimate, in the units of `buf_size`.
    pub jitter: U32,
    /// Arrival time less timestamp of the packet before.
    pub transit: U32,
    /// Samples by which the play-out moves: negative skips.
    pub adjust: u16,
    /// Samples of a split frame that are left to play.
    pub split_rest: u16,
    /// Frames until the next adjustment of silence.
    pub adjust_wait: u16,
    /// 1 while the buffer holds no frame.
    pub empty: u16,
    /// `DecCtrl::jb_adaptive` at the packet before.
    pub adaptive: u16,
    /// 1 when `read` moved to another packet.
    pub head_moved: u16,
    pub stats: JbStats,
    /// Samples moved by adjustments since the last gap.
    pub shifted: U32,
    /// Sum, maximum, and minimum of the transit differences.
    pub pje_sum: U32,
    pub pje_max: U32,
    pub pje_min: U32,
    pub rec_bytes: U32,
    _62: u16,
    /// Source of the packet, of the stream, and a new source seen once.
    pub pkt_ssrc: U32,
    pub ssrc: U32,
    pub new_ssrc: U32,
    pub rtcp: RtcpRx,
}

/// Counters of `ECMD_COD_CHJBSTAT`, named as the Linux driver names the
/// data words.
#[repr(C)]
pub struct JbStats {
    pub packets: U32,
    pub invalid: u16,
    pub late: u16,
    pub early: u16,
    pub resync: u16,
    pub max_po_delay: u16,
    pub min_po_delay: u16,
    pub max_buf_size: u16,
    pub min_buf_size: u16,
    /// IsUnderflow, IsNoUnderflow, IsIncrement, SkDecrement, DsDecrement,
    /// DsOverflow, and Sid.
    pub events: [U32; 7],
}

/// Receive statistics for RTCP, with the terms of RFC 3550, A.3.
#[repr(C)]
pub struct RtcpRx {
    pub received: U32,
    pub ext_max_seq: U32,
    pub base_seq: u16,
    /// Interarrival jitter times 16.
    pub jitter: U32,
    pub transit: U32,
    pub expected_prior: U32,
    pub received_prior: U32,
}

/// Frame descriptor of a packet.
#[repr(C)]
pub struct Desc {
    /// High byte: 0xff free, 0 a packet without a frame, else the
    /// packet's `frame_kind`.  Low byte: the coder.
    pub kind: u16,
    pub seq: u16,
    pub ts: U32,
    /// The packet's frames.
    pub node: Ptr<Node>,
}

/// Storage node of one frame.
#[repr(C)]
pub struct Node {
    /// High byte: the frame's slot in the frame store.  Low byte: the
    /// frame's length, in the coder's unit.
    pub slot_len: u16,
    pub next: Ptr<Node>,
}

/// The frame that the play-out hands to the decoder.
#[repr(C)]
pub struct DecFrame {
    pub samples: u16,
    /// Frames left in the packet, or 0xffff for a lost frame.
    pub kind: u16,
    pub coder: u16,
    pub prev_coder: u16,
    pub payload: [u16; 40],
}

/// A packet of the voice mailbox.
#[repr(C)]
pub struct RxPacket {
    _0: u16,
    /// Low byte: words of the RTP packet; bit 13: the last word holds
    /// one byte.
    pub head: u16,
    /// The RTP packet: flags and payload type, sequence number, and
    /// timestamp and source with the high word first.
    pub rtp: [u16; 6],
    pub csrc: [u16; 4],
}

const _: () = assert!(
    core::mem::offset_of!(JbState, packet) == 2 * 9
        && core::mem::offset_of!(JbState, ref_seq) == 2 * 0x16
        && core::mem::offset_of!(JbState, rx_error) == 2 * 0x20
        && core::mem::offset_of!(JbState, po_delay) == 2 * 0x2b
        && core::mem::offset_of!(JbState, adjust) == 2 * 0x3a
        && core::mem::offset_of!(JbState, stats) == 2 * 0x40
        && core::mem::offset_of!(JbState, shifted) == 2 * 0x58
        && core::mem::offset_of!(JbState, rec_bytes) == 2 * 0x60
        && core::mem::offset_of!(JbState, pkt_ssrc) == 2 * 0x63
        && core::mem::offset_of!(JbState, rtcp) == 2 * 0x69
        && size_of::<JbState>() == 2 * 0x76
        && size_of::<Desc>() == 2 * 5
);

/// Count up to 0xffff.
unsafe fn count(counter: *mut u16) {
    unsafe {
        *counter = (*counter).saturating_add(1);
    }
}

/// Is the packet's timestamp less the reference outside
/// `lo..=hi`?
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_ts_outside_window(jb: *mut JbState, lo: i32, hi: i32) -> u16 {
    unsafe {
        let d = (*jb).ts.0.wrapping_sub((*jb).ref_ts.0) as i32;
        (d > hi || d < lo) as u16
    }
}

/// Is the packet's sequence number less the reference
/// outside `lo..=hi`?
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_seq_outside_window(jb: *mut JbState, lo: i16, hi: i16) -> u16 {
    unsafe {
        let d = (*jb).seq.wrapping_sub((*jb).ref_seq) as i16;
        (d > hi || d < lo) as u16
    }
}

/// Is the packet more than `hi` ahead of the reference, or
/// more than `-lo` behind the highest sequence number?
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_seq_outside_span(jb: *mut JbState, lo: i16, hi: i16) -> u16 {
    unsafe {
        let ahead = (*jb).seq.wrapping_sub((*jb).ref_seq) as i16;
        let behind = (*jb).seq.wrapping_sub((*jb).highest_seq) as i16;
        (ahead > hi || behind < lo) as u16
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_update_highest_seq(jb: *mut JbState) {
    unsafe {
        let seq = (*jb).seq;
        if seq.wrapping_sub((*jb).highest_seq) < 0x7fff {
            (*jb).highest_seq = seq;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_statx_set_bit(ctx: *mut DecCtrl, bit: u16) {
    unsafe { *STAT1_SHADOW.add((*ctx).channel as usize) |= 1 << bit }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_stat2_set_bit(ctx: *mut DecCtrl, bit: u16) {
    unsafe { *COD_CH_STATUS.add((*ctx).channel as usize) |= 1 << bit }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_statx_clear_bit(ctx: *mut DecCtrl, bit: u16) {
    unsafe { *STAT1_SHADOW.add((*ctx).channel as usize) &= !(1 << bit) }
}

/// Move the play-out time back by `n` samples, and the
/// delay estimates up, which stop at 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_shift_time(jb: *mut JbState, n: i16) {
    unsafe {
        let jb = &mut *jb;
        jb.play_ts.0 = jb.play_ts.0.wrapping_sub(n as u32);
        let step = (n as i32) << 16;
        // The minimum is 0xffffffff after a reset and counts as negative
        // here.
        jb.delay_max.0 = (jb.delay_max.0 as i32).wrapping_add(step).max(0) as u32;
        jb.delay_min.0 = (jb.delay_min.0 as i32).wrapping_add(step).max(0) as u32;
    }
}

/// Count an invalid packet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_discard(ctx: *mut DecCtrl) {
    unsafe {
        *JB_TRACE_ACTION = 2;
        count(&raw mut (*(*ctx).jb.get()).stats.invalid);
        jb_stat2_set_bit(ctx, 4);
    }
}

/// Count an invalid packet that still belongs to the
/// stream's statistics.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_discard_invalid(ctx: *mut DecCtrl) {
    unsafe {
        *JB_TRACE_ACTION = 3;
        let jb = (*ctx).jb.get();
        count(&raw mut (*jb).stats.invalid);
        jb_stat2_set_bit(ctx, 4);
        (*jb).rtcp.received.0 = (*jb).rtcp.received.0.wrapping_add(1);
        rtcp_update_jitter(jb, (*jb).ts.0);
        (*jb).rec_bytes.0 = (*jb).rec_bytes.0.wrapping_add((*jb).payload_len as u32);
    }
}

/// The third implausible packet in a row forces a resync.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_count_bad_packet(ctx: *mut DecCtrl) {
    unsafe {
        *JB_TRACE_ACTION = 6;
        let jb = (*ctx).jb.get();
        (*jb).bad_run = (*jb).bad_run.wrapping_add(1);
        if (*jb).bad_run >= 3 {
            *JB_TRACE_RESYNC_MASK |= 1 << (*ctx).channel;
            jb_resync(ctx);
        }
    }
}

/// Empty the buffer and wait for a new reference packet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_resync(ctx: *mut DecCtrl) {
    unsafe {
        *JB_TRACE_ACTION = 7;
        let jb = (*ctx).jb.get();
        count(&raw mut (*jb).stats.resync);
        jb_stat2_set_bit(ctx, 4);
        jb_reset(ctx);
        (*ctx).rx_unsynced = 1;
        (*jb).resynced = 1;
        (*jb).bad_run = 0;
        (*jb).sync_state = 0;
    }
}

/// The buffer has no room for the packet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_discard_early(ctx: *mut DecCtrl) {
    unsafe {
        *JB_TRACE_ACTION = 4;
        let jb = (*ctx).jb.get();
        jb_discard_invalid(ctx);
        count(&raw mut (*jb).stats.early);
        util_add32_sat(&raw mut (*jb).stats.events[5], (*jb).frame_samples as u32);
    }
}

/// The play-out has passed the packet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_discard_late(ctx: *mut DecCtrl) {
    unsafe {
        *JB_TRACE_ACTION = 5;
        let jb = (*ctx).jb.get();
        jb_discard_invalid(ctx);
        count(&raw mut (*jb).stats.late);
        jb_update_size(ctx, 1);
        (*jb).po_delay = 0;
        (*jb).delay_min = U32(0);
    }
}

/// Free the descriptors, link the 20 storage nodes into the
/// free list, and clear the play-out state.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_reset(ctx: *mut DecCtrl) {
    unsafe {
        let jb = &mut *(*ctx).jb.get();
        let mut desc = jb.descs.get();
        for _ in 0..32u16 {
            (*desc).kind = 0xff00;
            desc = desc.add(1);
        }
        // 19 nodes in a row, and the last below the decoder's memory.
        let mut node = jb.nodes.get();
        let last = (*ctx).mem.get().sub(1);
        for slot in 0..19u16 {
            let next = if slot == 18 { last } else { node.add(1) };
            (*node).slot_len = slot << 8;
            (*node).next.set(next);
            node = next;
        }
        (*last).slot_len = 19 << 8;
        (*last).next.set(core::ptr::null_mut());
        jb.free.set(jb.nodes.get());
        jb.released.set(core::ptr::null_mut());
        jb.released_tail.set(core::ptr::null_mut());
        jb.fill = 0;
        jb.delay_max = U32(0);
        jb.delay_min = U32(0xffff_ffff);
        jb.split_rest = 0;
        jb.adjust_wait = 0;
        jb.empty = 1;
        jb.adaptive = 0;
        jb.fetched = 0;
        (*jb.frame.get()).prev_coder = 0;
        jb.head_moved = 0;
    }
}

/// Take the packet as the reference.  RTCP statistics
/// start over unless the stream has 10 packets and keeps its source.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_sync_init(jb: *mut JbState) {
    unsafe {
        let jb = &mut *jb;
        jb.ref_ts = jb.ts;
        jb.ref_seq = jb.seq;
        jb.highest_seq = jb.seq;
        if jb.rtcp.received.0 < 10 || jb.ssrc.0 != jb.pkt_ssrc.0 {
            crate::rtp_rx::rtcp_start(jb, 1);
        }
        jb.ssrc = jb.pkt_ssrc;
        jb.new_ssrc = jb.pkt_ssrc;
    }
}

/// A further packet before the play-out starts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jb_sync_update(jb: *mut JbState) {
    unsafe {
        let seq = (*jb).seq;
        if seq.wrapping_sub((*jb).ref_seq) > 0x7fff {
            (*jb).ref_ts = (*jb).ts;
            (*jb).ref_seq = seq;
        }
        jb_update_highest_seq(jb);
        let rtcp = &mut (*jb).rtcp;
        rtcp.received.0 = rtcp.received.0.wrapping_add(1);
        if rtcp.received.0 < 20 && seq.wrapping_sub(rtcp.base_seq) > 0x7fff {
            rtcp.base_seq = seq;
        }
        crate::rtp_rx::jb_ext_seq_update(jb, seq);
        rtcp_update_jitter(jb, (*jb).ts.0);
    }
}
/// Store a 32-bit value as two data words of a command, high word first.
#[inline(always)]
pub unsafe fn put32(word: *mut u16, value: U32) {
    unsafe {
        let value = value.0;
        *word = (value >> 16) as u16;
        *word.add(1) = value as u16;
    }
}

/// The jitter buffer state of coder channel `ch`, from the table that the
/// start of the channel copies into `DecCtrl::jb`; until the first start,
/// that word holds what the memory held.
pub unsafe fn jb_state(ch: usize) -> *mut JbState {
    unsafe { at((*COD_CH_MEM_TABLE)[1][ch].mem) }
}

/// Zero `count` words.  The stores are volatile to keep the loop: the
/// compiler turns plain stores into a call of the runtime's `memset`.
#[inline(always)]
pub unsafe fn zero_words(mut word: *mut u16, count: u16) {
    unsafe {
        for _ in 0..count {
            word.write_volatile(0);
            word = word.add(1);
        }
    }
}

/// `ECMD_COD_CHJBSTAT`, COD 0x14.
///
/// Clears VPOU-STAT of the channel.  A read returns 28 words of
/// statistics, and a write of no word resets them.  A longer read, or a
/// write with words, is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_chjbstat(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        if c.len() > if c.is_read() { 28 } else { 0 } {
            return command_error();
        }
        let ch = c.channel();
        let jb = &mut *jb_state(ch);
        *COD_CH_STATUS.add(ch) &= !0x10;
        let stats = &mut jb.stats;
        if c.is_read() {
            c.set(0, jb.po_delay);
            c.set(1, stats.max_po_delay);
            c.set(2, stats.min_po_delay);
            c.set(3, (jb.buf_size.0 >> 16) as u16);
            c.set(4, stats.max_buf_size);
            c.set(5, stats.min_buf_size);
            put32(cmd.add(8), stats.packets);
            c.set(8, stats.invalid);
            c.set(9, stats.late);
            c.set(10, stats.early);
            c.set(11, stats.resync);
            let mut word = cmd.add(14);
            let mut event = (&raw mut stats.events).cast::<U32>();
            for _ in 0..7u16 {
                put32(word, *event);
                word = word.add(2);
                event = event.add(1);
            }
            put32(word, jb.rec_bytes);
        } else {
            jb_reset_stats(jb);
        }
    }
}

/// The statistics of `ECMD_COD_CHJBSTAT` from the start of a stream.
pub unsafe fn jb_reset_stats(jb: *mut JbState) {
    unsafe {
        let jb = &mut *jb;
        jb.po_delay = 0;
        jb.buf_size = U32(0);
        let stats = &mut jb.stats;
        zero_words((&raw mut *stats).cast(), 7);
        stats.min_po_delay = 0xffff;
        stats.max_buf_size = 0;
        stats.min_buf_size = 0xffff;
        zero_words((&raw mut stats.events).cast(), 14);
        jb.rec_bytes = U32(0);
    }
}

/// `ECMD_COD_CHJB`, COD 0x12.
///
/// A write stores the configuration word, its fields, and the initial
/// size, and with a length of 4 the minimum and maximum sizes.  A read
/// returns up to four words.  A write of fewer than two words, or a read
/// of more than four, is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_chjb(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let len = c.len();
        let dec = &mut (*COD_DEC_CTRL)[c.channel()];
        if c.is_read() {
            if !c.read_fits(4) {
                return;
            }
            if len > 0 {
                c.set(0, dec.jb_cfg);
            }
            if len > 1 {
                c.set(1, dec.jb_initial_size);
            }
            if len > 2 {
                c.set(2, dec.jb_min_size);
            }
            if len > 3 {
                c.set(3, dec.jb_max_size);
            }
            return;
        }
        if len < 2 {
            return command_error();
        }
        let cfg = c.get(0);
        dec.jb_cfg = cfg;
        dec.jb_adaptive = cfg & 1;
        dec.jb_scaling = cfg >> 8;
        dec.jb_initial_size = c.get(1);
        dec.jb_late_scaling = if cfg & 0x40 != 0 { 9 } else { 4 };
        if len == 4 {
            dec.jb_min_size = c.get(2);
            dec.jb_max_size = c.get(3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::*;
    use crate::mem::host;

    /// Channel 3's control block.
    const DEC: u16 = 0x4491 + 3 * 0x22;

    #[test]
    fn write_of_four_words() {
        let _mem = host::fresh();
        run(cod_cmd_chjb, WRITE | 3, 4, &[0x1241, 0x50, 0x20, 0xa0]);
        assert_eq!(host::peeks(DEC + 8, 6), [0x1241, 1, 0x12, 0x50, 0x20, 0xa0]);
        assert_eq!(host::peek(DEC + 0x19), 9);
        run(cod_cmd_chjb, READ | 3, 4, &[0; 4]);
        assert_eq!(data(4), [0x1241, 0x50, 0x20, 0xa0]);
    }

    #[test]
    fn write_of_two_words_keeps_the_limits() {
        let _mem = host::fresh();
        host::poke(DEC + 0xc, &[7, 8]);
        run(cod_cmd_chjb, WRITE | 3, 2, &[0x0300, 0x50, 0x20, 0xa0]);
        assert_eq!(host::peeks(DEC + 8, 6), [0x0300, 0, 3, 0x50, 7, 8]);
        assert_eq!(host::peek(DEC + 0x19), 4);
    }

    #[test]
    fn read_stops_at_the_length() {
        let _mem = host::fresh();
        host::poke(DEC + 8, &[1, 0, 0, 2, 3, 4]);
        run(cod_cmd_chjb, READ | 3, 2, &[9; 4]);
        assert_eq!(data(4), [1, 2, 9, 9]);
    }

    #[test]
    fn write_of_one_word() {
        let _mem = host::fresh();
        run(cod_cmd_chjb, WRITE | 3, 1, &[0x41, 0x99]);
        assert!(failed());
        assert_eq!(host::peek(DEC + 0xb), 0);
    }

    /// Channel 1's state, in the memory table, and its status word.
    const JB: u16 = 0x5000;
    const STATUS: u16 = 0x6a7 + 1;

    fn jb_setup() {
        host::poke(0xb4d6 + 8 + 2, &[JB]);
        host::poke(STATUS, &[0x13]);
        let words: Vec<u16> = (0..0x76).map(|i| 0x100 + i).collect();
        host::poke(JB, &words);
    }

    #[test]
    fn statistics_read() {
        let _mem = host::fresh();
        jb_setup();
        run(cod_cmd_chjbstat, READ | 1, 28, &[]);
        assert_eq!(
            data(29),
            [
                0x12b, 0x146, 0x147, 0x135, 0x148, 0x149, 0x141, 0x140, 0x142, 0x143, 0x144, 0x145,
                0x14b, 0x14a, 0x14d, 0x14c, 0x14f, 0x14e, 0x151, 0x150, 0x153, 0x152, 0x155, 0x154,
                0x157, 0x156, 0x161, 0x160, 0
            ]
        );
        assert_eq!(host::peek(STATUS), 3);
    }

    #[test]
    fn statistics_reset() {
        let _mem = host::fresh();
        jb_setup();
        run(cod_cmd_chjbstat, WRITE | 1, 0, &[]);
        let mut expected: Vec<u16> = (0..0x76).map(|i| 0x100 + i).collect();
        for i in [0x2b, 0x34, 0x35, 0x60, 0x61].into_iter().chain(0x40..0x58) {
            expected[i] = 0;
        }
        expected[0x47] = 0xffff;
        expected[0x49] = 0xffff;
        assert_eq!(host::peeks(JB, 0x76), expected);
        assert_eq!(host::peek(STATUS), 3);
    }
}

/// A decoder control block with a jitter buffer state for host tests.
#[cfg(test)]
pub mod fixture {
    use super::*;
    use crate::mem::{at, host};

    pub const CTX: u16 = 0x4491 + 0x22;
    pub const JB: u16 = 0x5000;
    pub const PACKET: u16 = 0x5100;
    pub const DESCS: u16 = 0x5200;
    pub const NODES: u16 = 0x5300;
    pub const FRAME: u16 = 0x5400;
    pub const MEM: u16 = 0x5500;
    pub const PT_TABLE: u16 = 0x4519 + 0x1e;
    /// The fixture's channel number, and its status words.
    pub const CHANNEL: u16 = 2;
    pub const STAT1: u16 = 0x69f + CHANNEL;
    pub const STATUS: u16 = 0x6a7 + CHANNEL;

    /// The boot defaults of the control block, with the pointers set.
    pub fn setup() -> (*mut DecCtrl, *mut JbState) {
        host::poke(CTX, &[JB, MEM]);
        host::poke(CTX + 8, &[0, 0, 0, 0x80, 0x28, 0x500]);
        host::poke(CTX + 0x13, &[CHANNEL]);
        host::poke(CTX + 0x17, &[PT_TABLE, 2, 4, 7, 0x199a, 0x140]);
        host::poke(JB + 9, &[PACKET, DESCS, DESCS, 0, NODES]);
        host::poke(JB + 0x11, &[FRAME]);
        (at(CTX), at(JB))
    }

    pub fn long(addr: u16) -> u32 {
        host::peek(addr) as u32 | (host::peek(addr + 1) as u32) << 16
    }

    pub fn set_long(addr: u16, value: u32) {
        host::poke(addr, &[value as u16, (value >> 16) as u16]);
    }
}

#[cfg(test)]
mod path_tests {
    use super::fixture::*;
    use super::*;
    use crate::mem::host;

    #[test]
    fn timestamp_window_wraps() {
        let _mem = host::fresh();
        let (_, jb) = setup();
        set_long(JB + 0x17, 0xffff_ff00);
        for (ts, outside) in [(0x100, 0), (0x101, 1), (0xffff_fe00, 0), (0xffff_fdff, 1)] {
            set_long(JB + 0x25, ts);
            assert_eq!(unsafe { jb_ts_outside_window(jb, -0x100, 0x200) }, outside);
        }
    }

    #[test]
    fn sequence_windows() {
        let _mem = host::fresh();
        let (_, jb) = setup();
        host::poke(JB + 0x16, &[0xfffe]);
        host::poke(JB + 0x1f, &[0x0010]);
        for (seq, window, span) in [
            (0xffff, 0, 1),
            (0x001d, 0, 0),
            (0x001e, 1, 0),
            (0x001f, 1, 1),
            (0xfffe, 1, 1),
            (0x0005, 0, 0),
            (0x0004, 0, 1),
        ] {
            host::poke(JB + 0x24, &[seq]);
            unsafe {
                assert_eq!(jb_seq_outside_window(jb, 1, 0x1f), window, "{seq:x}");
                assert_eq!(jb_seq_outside_span(jb, -0xb, 0x20), span, "{seq:x}");
            }
        }
    }

    #[test]
    fn highest_sequence_number_moves_forward_only() {
        let _mem = host::fresh();
        let (_, jb) = setup();
        for (highest, seq, new) in [
            (0xfff0, 2, 2),
            (5, 0xfff0, 5),
            (5, 5, 5),
            (5, 0x8003, 0x8003),
        ] {
            host::poke(JB + 0x1f, &[highest]);
            host::poke(JB + 0x24, &[seq]);
            unsafe { jb_update_highest_seq(jb) };
            assert_eq!(host::peek(JB + 0x1f), new);
        }
    }

    #[test]
    fn status_bits() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        unsafe {
            jb_statx_set_bit(ctx, 8);
            jb_statx_set_bit(ctx, 9);
            jb_statx_clear_bit(ctx, 8);
            jb_stat2_set_bit(ctx, 4);
        }
        assert_eq!((host::peek(STAT1), host::peek(STATUS)), (0x200, 0x10));
    }

    #[test]
    fn shift_stops_the_estimates_at_zero() {
        let _mem = host::fresh();
        let (_, jb) = setup();
        set_long(JB + 0x19, 1000);
        set_long(JB + 0x2e, 0x0030_8000);
        set_long(JB + 0x30, 0x0010_0000);
        unsafe { jb_shift_time(jb, -0x20) };
        assert_eq!(
            (long(JB + 0x19), long(JB + 0x2e), long(JB + 0x30)),
            (1032, 0x0010_8000, 0)
        );
        unsafe { jb_shift_time(jb, 0x40) };
        assert_eq!(
            (long(JB + 0x19), long(JB + 0x2e), long(JB + 0x30)),
            (968, 0x0050_8000, 0x0040_0000)
        );
        // The minimum after a reset counts as negative.
        set_long(JB + 0x30, 0xffff_ffff);
        unsafe { jb_shift_time(jb, 0) };
        assert_eq!(long(JB + 0x30), 0);
    }

    #[test]
    fn discards_count_and_flag() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        host::poke(JB + 0x42, &[0xfffe, 0xffff, 7]);
        host::poke(JB + 0x27, &[160]);
        host::poke(JB + 0x29, &[0x50]);
        set_long(JB + 0x54, 0xffff_fff0);
        unsafe {
            jb_discard(ctx);
            assert_eq!((host::peek(JB + 0x42), host::peek(0xfffb)), (0xffff, 2));
            jb_discard_early(ctx);
        }
        // Invalid sticks, early counts, and the samples saturate.
        assert_eq!(host::peeks(JB + 0x42, 3), [0xffff, 0xffff, 8]);
        assert_eq!(long(JB + 0x54), 0xffff_ffff);
        assert_eq!((long(JB + 0x69), long(JB + 0x60)), (1, 160));
        assert_eq!((host::peek(STATUS), host::peek(0xfffb)), (0x10, 3));
    }

    #[test]
    fn late_packet_runs_the_estimator() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        host::poke(CTX + 0xb, &[0x60]);
        host::poke(JB + 0x2b, &[5]);
        set_long(JB + 0x30, 0x1234);
        unsafe { jb_discard_late(ctx) };
        assert_eq!(host::peeks(JB + 0x42, 2), [1, 1]);
        // The fixed buffer takes the configured size.
        assert_eq!(long(JB + 0x34), 0x60_0000);
        assert_eq!((host::peek(JB + 0x2b), long(JB + 0x30)), (0, 0));
    }

    #[test]
    fn third_bad_packet_resyncs() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        host::poke(JB + 0x1c, &[2]);
        unsafe {
            jb_count_bad_packet(ctx);
            jb_count_bad_packet(ctx);
        }
        assert_eq!((host::peek(JB + 0x1e), host::peek(0xfff9)), (2, 0));
        assert_eq!(host::peek(DESCS), 0);
        unsafe { jb_count_bad_packet(ctx) };
        assert_eq!(host::peek(0xfff9), 1 << CHANNEL);
        assert_eq!((host::peek(JB + 0x45), host::peek(STATUS)), (1, 0x10));
        assert_eq!((host::peek(CTX + 0x10), host::peek(JB + 0x14)), (1, 1));
        assert_eq!((host::peek(JB + 0x1e), host::peek(JB + 0x1c)), (0, 0));
        assert_eq!((host::peek(DESCS), host::peek(0xfffb)), (0xff00, 7));
    }

    #[test]
    fn reset_links_twenty_nodes() {
        let _mem = host::fresh();
        let (ctx, _) = setup();
        host::poke(JB + 0xe, &[1, 2, 3]);
        host::poke(JB + 0x2d, &[9]);
        host::poke(JB + 0x3b, &[9, 9, 0, 9, 9]);
        host::poke(JB + 0x15, &[9]);
        host::poke(FRAME + 3, &[9]);
        unsafe { jb_reset(ctx) };
        for i in 0..32 {
            assert_eq!(host::peek(DESCS + 5 * i), 0xff00);
        }
        let mut node = host::peek(JB + 0xe);
        let mut slots = vec![];
        let mut addrs = vec![];
        while node != 0 {
            addrs.push(node);
            slots.push(host::peek(node));
            node = host::peek(node + 1);
        }
        assert_eq!(slots, (0..20).map(|i| i << 8).collect::<Vec<u16>>());
        assert_eq!(
            (addrs[0], addrs[18], addrs[19]),
            (NODES, NODES + 36, MEM - 2)
        );
        assert_eq!(host::peeks(JB + 0xf, 2), [0, 0]);
        assert_eq!(host::peeks(JB + 0x2d, 5), [0, 0, 0, 0xffff, 0xffff]);
        assert_eq!(host::peeks(JB + 0x3b, 5), [0, 0, 1, 0, 0]);
        assert_eq!((host::peek(JB + 0x15), host::peek(FRAME + 3)), (0, 0));
    }

    #[test]
    fn sync_takes_the_reference() {
        let _mem = host::fresh();
        let (_, jb) = setup();
        set_long(0xee5, 5000);
        host::poke(JB + 0x24, &[0x1234]);
        set_long(JB + 0x25, 4000);
        set_long(JB + 0x63, 0xaabb_ccdd);
        set_long(JB + 0x69, 3);
        unsafe { jb_sync_init(jb) };
        assert_eq!(host::peeks(JB + 0x16, 3), [0x1234, 4000, 0]);
        assert_eq!(host::peek(JB + 0x1f), 0x1234);
        assert_eq!(
            (long(JB + 0x65), long(JB + 0x67)),
            (0xaabb_ccdd, 0xaabb_ccdd)
        );
        assert_eq!(
            host::peeks(JB + 0x69, 13),
            [1, 0, 0x1234, 0, 0x1234, 0, 0, 1000, 0, 0, 0, 0, 0]
        );
        // Ten packets of the same source keep their statistics.
        set_long(JB + 0x69, 10);
        host::poke(JB + 0x24, &[0x1300]);
        unsafe { jb_sync_init(jb) };
        assert_eq!((long(JB + 0x69), host::peek(JB + 0x6d)), (10, 0x1234));
        // Another source starts them over.
        set_long(JB + 0x63, 1);
        unsafe { jb_sync_init(jb) };
        assert_eq!((long(JB + 0x69), host::peek(JB + 0x6d)), (1, 0x1300));
    }

    #[test]
    fn older_packet_moves_the_reference_back() {
        let _mem = host::fresh();
        let (_, jb) = setup();
        set_long(0xee5, 5000);
        host::poke(JB + 0x16, &[0x10, 4000, 0]);
        host::poke(JB + 0x1f, &[0x10]);
        host::poke(JB + 0x24, &[0x0e, 3680, 0]);
        set_long(JB + 0x69, 1);
        set_long(JB + 0x6b, 0x10);
        host::poke(JB + 0x6d, &[0x10]);
        unsafe { jb_sync_update(jb) };
        assert_eq!(host::peeks(JB + 0x16, 2), [0x0e, 3680]);
        assert_eq!(host::peek(JB + 0x1f), 0x10);
        assert_eq!((long(JB + 0x69), host::peek(JB + 0x6d)), (2, 0x0e));
        // A step back of the extended sequence number changes no word.
        assert_eq!(long(JB + 0x6b), 0x10);
        // A newer packet leaves the reference, and after 20 packets the
        // base sequence number stays.
        host::poke(JB + 0x24, &[0x12]);
        set_long(JB + 0x69, 19);
        host::poke(JB + 0x6d, &[0x20]);
        unsafe { jb_sync_update(jb) };
        assert_eq!((host::peek(JB + 0x16), host::peek(JB + 0x1f)), (0x0e, 0x12));
        assert_eq!((long(JB + 0x6b), host::peek(JB + 0x6d)), (0x12, 0x20));
    }
}
