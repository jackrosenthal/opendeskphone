//! RTP and RTCP.

use crate::cmd::{Cmd, command_error};
use crate::data::{
    CHANNELS, COD_CH_STATUS, COD_DEC_CTRL, COD_ENC_CTRL, DecCtrl, ENC_PACK_FN, EVTX_VOICE_MUTE,
    PayloadType, RTP_PT_DEFAULT, RTP_PT_TABLE, RTP_RX_SSRC, RTP_TIMESTAMP,
};
use crate::jb::{jb_state, put32, zero_words};
use crate::mem::{U32, addr, at, irq_disable, irq_enable, irq_restore, irq_save};
use crate::rom::pkt_outbox_put;
use crate::rtp_rx::rtcp_clear_rx_stats;
use crate::tick::EncTick;

/// `ECMD_COD_RTP`, COD 0x10.
///
/// A write of two words loads the timestamp, high word first; a read
/// returns the timestamp.  A write of another length, or a read of more
/// than two words, is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_rtp_timestamp(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        if c.is_read() {
            if !c.read_fits(2) {
                return;
            }
            let ts = (*RTP_TIMESTAMP).0;
            c.set(0, (ts >> 16) as u16);
            c.set(1, ts as u16);
        } else if c.len() == 2 {
            (*RTP_TIMESTAMP).0 = (c.get(0) as u32) << 16 | c.get(1) as u32;
        } else {
            command_error();
        }
    }
}

/// `ECMD_COD_CHRTP_RX`, COD 0x19.
///
/// Each of the 15 data words holds the received payload types of two
/// coder types, in bits 14..8 and 6..0.  Another length is a command
/// error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_chrtp_rx(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        if c.len() != 15 {
            command_error();
            return;
        }
        // Two pointers that step: indexing compiles to several times the
        // size.
        let mut pt = (&raw mut (*RTP_PT_TABLE)[c.channel()]).cast::<PayloadType>();
        let mut word = cmd.add(2);
        let read = c.is_read();
        for _ in 0..15u16 {
            let types = &mut (*pt).0;
            if read {
                *word = types[0] & 0x7f00 | (types[1] & 0x7f00) >> 8;
            } else {
                let w = *word;
                types[0] = types[0] & 0xff | w & 0x7f00;
                types[1] = types[1] & 0xff | (w & 0x7f) << 8;
            }
            pt = pt.add(1);
            word = word.add(1);
        }
    }
}

/// Encoder and RTP transmit control of a coder channel.
#[repr(C)]
pub struct EncCtrl {
    /// Address of the encoder task's memory block.
    pub mem: u16,
    /// Addresses of two memory blocks, from `COD_RES_MEM_TABLE`.
    pub res_mem: [u16; 2],
    /// The AGC's stage and its argument, as in `agc::CodObj`.
    pub agc_stage: U32,
    pub agc_arg: crate::mem::Ptr<crate::data::AgcCoef>,
    /// The data words of `ECMD_COD_CH`.
    pub saved_cmd: [u16; 5],
    /// The channel's word of `COD_ENC_IN_SAMPLE`.
    pub in_sample: crate::mem::Ptr<u16>,
    /// The encoder task, or 0xFFFF.
    pub task: u16,
    /// The signal inputs I1 to I5.
    pub inputs: [u16; 5],
    pub channel: u16,
    /// Samples per packet, by PTE.
    pub packet_samples: u16,
    /// Samples per frame of the encoder.
    pub frame_samples: u16,
    /// ENC of `ECMD_COD_CH`; 0 stops the encoder.
    pub enc_type: u16,
    /// Linear factor of GAIN1 of `ECMD_COD_CH`; 0x800 is 0 dB.
    pub gain: u16,
    /// Option bits from `ECMD_COD_CH`, see `cod::cod_cmd_ch`.
    pub options: u16,
    pub packets_sent: U32,
    pub octets_sent: U32,
    /// Sequence number of the next packet.
    pub seq: u16,
    /// Sequence number from `ECMD_COD_CHRTP_TX`.
    pub seq_start: u16,
    /// High word first.
    pub ssrc: [u16; 2],
    /// First data word of COD command 0x16: a mask of the channels whose
    /// sources the transmitter adds.
    pub csrc_cfg: u16,
    pub csrc_count: u16,
    pub csrc: [U32; 3],
}

const _: () = assert!(
    core::mem::offset_of!(EncCtrl, seq) == 2 * 0x1c
        && core::mem::offset_of!(EncCtrl, csrc) == 2 * 0x22
        && size_of::<EncCtrl>() == 2 * 0x28
);

/// `ECMD_COD_CHRTP_TX`, COD 0x11.
///
/// The data words are the SSRC, the sequence number, and 15 words that
/// each hold the transmitted payload types of two coder types, in bits
/// 15..8 and 7..0.  A write takes 2, 3, or 18 words; a new SSRC clears
/// the sent counters; another length is a command error.  A read returns
/// up to 18 words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_chrtp_tx(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let len = c.len();
        let ch = c.channel();
        let enc = &mut (*COD_ENC_CTRL)[ch];
        let mut pt = (&raw mut (*RTP_PT_TABLE)[ch]).cast::<u16>();
        let mut word = cmd.add(5);
        if c.is_read() {
            if !c.read_fits(18) {
                return;
            }
            c.set(0, enc.ssrc[0]);
            c.set(1, enc.ssrc[1]);
            if len < 3 {
                return;
            }
            c.set(2, enc.seq_start);
            if len < 4 {
                return;
            }
            let count = (len - 3).min(15);
            for _ in 0..count {
                *word = *pt << 8 | *pt.add(1) & 0xff;
                pt = pt.add(2);
                word = word.add(1);
            }
            return;
        }
        if len != 2 && len != 3 && len != 18 {
            command_error();
            return;
        }
        let ssrc = [c.get(0), c.get(1)];
        if enc.ssrc != ssrc {
            enc.packets_sent = U32(0);
            enc.octets_sent = U32(0);
        }
        enc.ssrc = ssrc;
        if len < 3 {
            return;
        }
        enc.seq_start = c.get(2);
        enc.seq = c.get(2);
        if len != 18 {
            return;
        }
        let keep = 0xff00;
        for _ in 0..15u16 {
            let w = *word;
            *pt = *pt & keep | w >> 8;
            *pt.add(1) = *pt.add(1) & keep | w & 0xff;
            pt = pt.add(2);
            word = word.add(1);
        }
    }
}

/// COD command 0x16; the Linux driver does not send the
/// command.
///
/// The data words are the configuration word, the number of contributing
/// sources in bits 3..0, and 3 sources, high word first, of which the
/// count are in use and the others 0.  A write of 1 word clears the
/// sources.  A write of no word or of more than 3 sources, or a read of
/// more than 8 words, is a command error.  A write leaves the record in
/// the command buffer as a read would.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_chrtp_csrc(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let enc = &mut (*COD_ENC_CTRL)[c.channel()];
        let sources = c.len() > 1;
        let mut word = cmd.add(4);
        let mut csrc = (&raw mut enc.csrc).cast::<U32>();
        if c.is_read() {
            if !c.read_fits(8) {
                return;
            }
        } else {
            if c.len() < 1 {
                return command_error();
            }
            let mut count = 0;
            if sources {
                count = c.get(1) & 0xf;
                if count > 3 {
                    command_error();
                    return;
                }
            }
            enc.csrc = [U32(0); 3];
            enc.csrc_count = count;
            for _ in 0..count {
                *csrc = U32((*word as u32) << 16 | *word.add(1) as u32);
                word = word.add(2);
                csrc = csrc.add(1);
            }
            enc.csrc_cfg = c.get(0);
            word = cmd.add(4);
            csrc = (&raw mut enc.csrc).cast::<U32>();
        }
        c.set(0, enc.csrc_cfg);
        if !sources {
            return;
        }
        let count = enc.csrc_count;
        c.set(1, count);
        for i in 0..3 {
            put32(word, if i < count { *csrc } else { U32(0) });
            word = word.add(2);
            csrc = csrc.add(1);
        }
    }
}

/// COD command 0x17; the Linux driver does not send the
/// command.
///
/// A read returns the number of sources of the received stream, the
/// SSRC, and the contributing sources, high word first, or 0 without a
/// stream, and 0 for each word of a source that the packet did not have.
/// A write, or a read of more than 7 words, is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_chrtp_rx_sources(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        if !c.is_read() {
            return command_error();
        }
        if !c.read_fits(7) {
            return;
        }
        let dec = &mut (*COD_DEC_CTRL)[c.channel()];
        zero_words(cmd.add(2), 7);
        if dec.rx_unsynced != 0 {
            return;
        }
        let count = dec.csrc_count.min(2);
        c.set(0, count + 1);
        let mut word = cmd.add(3);
        put32(word, (*jb_state(c.channel())).ssrc);
        let mut csrc = (&raw mut dec.csrc).cast::<U32>();
        for _ in 0..count {
            word = word.add(2);
            put32(word, *csrc);
            csrc = csrc.add(1);
        }
    }
}

/// The result of `exp a2h,a1` for a positive 32-bit value in the
/// accumulator: the left shift that normalizes the value to 32 bits
/// (docs/src/content/docs/dev-guide/carmel-semantics.md, "Exponent").
fn exp(value: i32) -> u16 {
    (value ^ value >> 31).leading_zeros().wrapping_sub(1) as u16
}

/// The low word of `a2` after `repeat 15` over `divsh btr,a2,a1l`, with
/// `dividend` in `a2h`, 0 in `a2l`, and `divisor` in `a1l`: for a dividend
/// below the divisor, the quotient of `dividend` times 0x8000 by
/// `divisor` (docs/src/content/docs/dev-guide/carmel-semantics.md,
/// "Division step").
fn divsh15(dividend: u16, divisor: u16) -> u16 {
    let mut rest = dividend;
    let mut quotient = 0;
    for _ in 0..15u16 {
        rest <<= 1;
        quotient <<= 1;
        if rest >= divisor {
            rest = rest.wrapping_sub(divisor);
            quotient |= 1;
        }
    }
    quotient
}

/// `ECMD_COD_CHRTCP`, COD 0x13.
///
/// A read returns 14 words: the timestamp, the sent packets and octets,
/// and, once a packet was received, the received SSRC, the fraction lost
/// and the packets lost in one word pair, the highest sequence number,
/// and the jitter.  The fraction counts from the previous read, as RFC
/// 3550 defines the fraction, at most 255.  A write of no word clears the
/// sent counters and the receive statistics.  A read of more than 14
/// words, or a write with words, is a command error.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_cmd_chrtcp(cmd: *mut u16) {
    unsafe {
        let c = Cmd(cmd);
        let ch = c.channel();
        let enc = &mut (*COD_ENC_CTRL)[ch];
        let jb = jb_state(ch);
        if !c.is_read() {
            if c.len() != 0 {
                return command_error();
            }
            enc.packets_sent = U32(0);
            enc.octets_sent = U32(0);
            return rtcp_clear_rx_stats(jb);
        }
        if !c.read_fits(14) {
            return;
        }
        put32(cmd.add(2), *RTP_TIMESTAMP);
        put32(cmd.add(4), enc.packets_sent);
        put32(cmd.add(6), enc.octets_sent);
        let rx = &mut (*jb).rtcp;
        let received = rx.received.0;
        if received == 0 {
            return zero_words(cmd.add(8), 8);
        }
        put32(cmd.add(8), (*RTP_RX_SSRC)[ch]);
        let expected = rx
            .ext_max_seq
            .0
            .wrapping_sub(rx.base_seq as u32)
            .wrapping_add(1);
        let lost = (expected.wrapping_sub(received) as i32).clamp(-0x80_0000, 0x7f_ffff);
        let expected_interval = expected.wrapping_sub(rx.expected_prior.0) as i32;
        let received_interval = received.wrapping_sub(rx.received_prior.0) as i32;
        rx.expected_prior = U32(expected);
        rx.received_prior = U32(received);
        let lost_interval = expected_interval.wrapping_sub(received_interval);
        let mut fraction = 0;
        if lost_interval >= expected_interval && expected_interval > 0 {
            // A fraction of 1 or more: every packet of the interval lost.
            fraction = 0xff;
        } else if expected_interval > 0 && lost_interval > 0 {
            // Both operands shift by the same count, left for a positive
            // one, so that the divisor has 15 bits.
            let shift = exp(expected_interval) as i16 - 16;
            let (dividend, divisor) = if shift < 0 {
                (
                    lost_interval >> -shift,
                    (expected_interval as u32 >> -shift) as i32,
                )
            } else {
                (lost_interval << shift, expected_interval << shift)
            };
            fraction = divsh15(dividend as u16, divisor as u16) >> 7;
        }
        c.set(8, fraction << 8 | (lost >> 16) as u16 & 0xff);
        c.set(9, lost as u16);
        put32(cmd.add(12), rx.ext_max_seq);
        put32(cmd.add(14), U32(rx.jitter.0 >> 4));
    }
}

/// Every channel's payload type table gets the defaults.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cod_init_payload_types() {
    unsafe {
        let table = RTP_PT_TABLE.cast::<[PayloadType; 15]>();
        for ch in 0..CHANNELS {
            core::ptr::copy_nonoverlapping(RTP_PT_DEFAULT, table.add(ch), 1);
        }
    }
}

#[cfg(target_arch = "msp430")]
unsafe extern "C" {
    /// A pack function of `ENC_PACK_FN`; `bindings.toml` has the
    /// registers.
    #[link_name = "__carmel_call_enc_pack"]
    fn enc_pack(code: u32, state: *mut EncTick, enc: *mut EncCtrl);
}

#[cfg(not(target_arch = "msp430"))]
unsafe fn enc_pack(_code: u32, _state: *mut EncTick, _enc: *mut EncCtrl) {}

/// The transmit payload type of the encoder's coder from
/// the channel's payload type table, or 13 for an entry with bit 7 while
/// bit 0 of `flags` is clear.  `bindings.toml` has the registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rtp_tx_payload_type(enc: *mut EncCtrl, state: *mut EncTick) -> u16 {
    unsafe {
        let table = addr(RTP_PT_TABLE).wrapping_add((*enc).channel.wrapping_mul(30));
        let mut pt = *at::<u16>(table.wrapping_add((*state).enc_type).wrapping_sub(2));
        if (*state).flags & 1 == 0 && pt & 0x80 != 0 {
            pt = 13;
        }
        pt & 0x7f
    }
}

/// Is `src` the encoder's SSRC `own`, or one of the `n` sources of
/// `list`, high word first?
unsafe fn csrc_known(list: *mut u16, n: u16, own: u32, src: u32) -> bool {
    unsafe {
        if src == own {
            return true;
        }
        let mut k = 0;
        while k < n {
            let word = list.add(2 * k as usize);
            if (*word as u32) << 16 | *word.add(1) as u32 == src {
                return true;
            }
            k += 1;
        }
        false
    }
}

/// Writes the contributing sources of the encoder's packet
/// in front of the payload, up to 3, and returns their number: the
/// sources of COD command 0x16, the SSRC of the stream of each decoder
/// channel of `csrc_cfg` with a synchronized stream, and then in turn the
/// sources of those streams, without the encoder's SSRC and repeats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rtp_tx_collect_csrc(enc: *mut EncCtrl) -> u16 {
    unsafe {
        let state = at::<EncTick>((*enc).mem);
        let list = at::<u16>((*state).packet.wrapping_add(8));
        let mut n: u16 = 0;
        let push = |n: &mut u16, src: u32| {
            let word = list.add(2 * *n as usize);
            *word = (src >> 16) as u16;
            *word.add(1) = src as u16;
            *n += 1;
        };
        let count = (*enc).csrc_count;
        if count != 0 {
            let saved = irq_save();
            while n < count && n < 3 {
                let src = (*(&raw const (*enc).csrc).cast::<U32>().add(n as usize)).0;
                push(&mut n, src);
            }
            irq_restore(saved);
        }
        let cfg = (*enc).csrc_cfg;
        let mut synced = 0u16;
        if cfg != 0 {
            for ch in 0..CHANNELS {
                if cfg & 1 << ch != 0 && (*COD_DEC_CTRL)[ch].rx_unsynced == 0 {
                    synced |= 1 << ch;
                }
            }
        }
        if synced != 0 {
            let own = ((*enc).ssrc[0] as u32) << 16 | (*enc).ssrc[1] as u32;
            let mut bits = synced;
            let mut ch = 0;
            while bits != 0 && n < 3 {
                if bits & 1 != 0 {
                    let src = (*RTP_RX_SSRC.cast::<U32>().add(ch)).0;
                    if !csrc_known(list, n, own, src) {
                        push(&mut n, src);
                    }
                }
                bits >>= 1;
                ch += 1;
            }
            let mut round: u16 = 0;
            'rounds: loop {
                let mut bits = synced;
                let mut ch = 0;
                loop {
                    if synced == 0 || n >= 3 || round >= 3 {
                        break 'rounds;
                    }
                    if bits == 0 {
                        break;
                    }
                    if bits & 1 != 0 {
                        let dec = COD_DEC_CTRL.cast::<DecCtrl>().add(ch);
                        if round as i16 >= (*dec).csrc_count as i16 {
                            synced ^= 1 << ch;
                        } else {
                            // A third round reads behind the two sources.
                            let csrc = (&raw const (*dec).csrc).cast::<U32>();
                            let src = (*csrc.add(round as usize)).0;
                            if !csrc_known(list, n, own, src) {
                                push(&mut n, src);
                            }
                        }
                    }
                    bits >>= 1;
                    ch += 1;
                }
                round += 1;
            }
        }
        let end = at::<u16>((*state).packet.wrapping_add(0xd));
        let words = 2 * n as usize;
        let mut k = 0;
        while k < words {
            *end.sub(k) = *list.add(words - 1 - k);
            k += 1;
        }
        n
    }
}

/// Writes the command header and the RTP header of the
/// encoder's packet in front of the contributing sources.  A packet that
/// ends in part of a word gets bit 13 in the length word and 1 in the low
/// byte of the last word.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rtp_tx_build_header(enc: *mut EncCtrl) {
    unsafe {
        let state = at::<EncTick>((*enc).mem);
        let n = rtp_tx_collect_csrc(enc);
        let start = (*state).packet.wrapping_add(3u16.wrapping_sub(n) << 1);
        (*state).header = start;
        let h = at::<u16>(start);
        *h = 0x8400 | (*enc).channel;
        let mut bits = (*state).bit_pos;
        if (*state).flags & 1 << 4 != 0 {
            bits = (*state).send_bits;
        }
        (*state).send_bits = bits;
        let mut words = ((bits as i16 >> 4) as u16)
            .wrapping_add(6)
            .wrapping_add(n << 1);
        if bits & 0xf != 0 {
            words = words.wrapping_add(1);
            *h.add(words as usize + 1) = *h.add(words as usize + 1) & 0xff00 | 1;
            *h.add(1) = words | 0x2000;
        } else {
            *h.add(1) = words;
        }
        let pt = rtp_tx_payload_type(enc, state);
        *h.add(2) = pt | 0x8000 | n << 8;
        if (*state).flags & 5 == 1 {
            *h.add(2) |= 0x80;
        }
        *h.add(3) = (*enc).seq;
        let ts = ((*state).timestamp.0 as i32)
            .wrapping_sub((*state).packed_samples as i16 as i32)
            .wrapping_add((*state).frame_samples as i16 as i32);
        *h.add(4) = (ts >> 16) as u16;
        *h.add(5) = ts as u16;
        let saved = irq_save();
        *h.add(6) = (*enc).ssrc[0];
        *h.add(7) = (*enc).ssrc[1];
        irq_restore(saved);
    }
}

/// Clears the counts and the flags of a packet.
unsafe fn packet_end(state: *mut EncTick) {
    unsafe {
        (*state).packed_samples = 0;
        (*state).bit_pos = 0;
        let flags = (*state).flags & !(1 << 3 | 1 << 4 | 1 << 5 | 1 << 7);
        (*state).flags = flags & !(1 << 2) | (flags & 1) << 2;
    }
}

/// The encoder's packetizer, once per frame.  Hands the
/// frame to the coder's pack function, and sends the voice packet to the
/// outbox when the packet time is up, unless an event mutes the channel.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rtp_tx_packetize_frame(enc: *mut EncCtrl) {
    unsafe {
        let s = at::<EncTick>((*enc).mem);
        (*s).state = 0;
        (*s).packed_samples = (*s).packed_samples.wrapping_add((*s).frame_samples);
        if (*s).options & 1 << 3 != 0 {
            if (*s).packed_samples < (*s).packet_samples {
                return;
            }
            (*s).state = 1;
            return packet_end(s);
        }
        (*s).bit_pos = (*s).bit_pos.wrapping_add((*s).frame_bits);
        let entry = at::<U32>(addr(ENC_PACK_FN).wrapping_add((*s).enc_type & !1));
        enc_pack((*entry).0, s, enc);
        let flags = (*s).flags;
        if flags & 1 != 0 {
            if flags & 1 << 6 == 0 {
                if (*s).packed_samples < (*s).packet_samples {
                    return;
                }
                if (*s).bit_pos == 0 {
                    (*s).state = 1;
                    return packet_end(s);
                }
            }
        } else if (*s).bit_pos == 0 {
            if (*s).options & 1 << 1 == 0 {
                (*s).state = 1;
                return packet_end(s);
            }
            let silence = (*s).silence.wrapping_add((*s).packed_samples);
            (*s).silence = silence;
            if silence < 720 {
                return packet_end(s);
            }
            (*s).flags |= 1 << 4;
        }
        (*s).silence = 0;
        rtp_tx_build_header(enc);
        irq_disable();
        let ch = (*enc).channel as usize;
        if *EVTX_VOICE_MUTE.cast::<u16>().add(ch) != 0 {
            (*s).state = 1;
        } else {
            (*enc).seq = (*enc).seq.wrapping_add(1);
            if pkt_outbox_put(at((*s).header), 0) != 0 {
                *COD_CH_STATUS.add(ch) |= 1 << 5;
            }
            (*enc).packets_sent.0 = (*enc).packets_sent.0.wrapping_add(1);
            let octets = ((*s).send_bits as i16 >> 3) as i32 as u32;
            (*enc).octets_sent.0 = (*enc).octets_sent.0.wrapping_add(octets);
            (*s).state = 2;
        }
        irq_enable();
        packet_end(s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::testing::*;
    use crate::mem::host;

    #[test]
    fn timestamp_round_trip() {
        let _mem = host::fresh();
        run(cod_cmd_rtp_timestamp, WRITE, 2, &[0x8123, 0xfedc]);
        assert_eq!(host::peeks(0xee5, 2), [0xfedc, 0x8123]);
        run(cod_cmd_rtp_timestamp, READ, 2, &[0, 0]);
        assert_eq!((data(2), failed()), (vec![0x8123, 0xfedc], false));
    }

    #[test]
    fn timestamp_write_of_another_length() {
        let _mem = host::fresh();
        host::poke(0xee5, &[1, 2]);
        run(cod_cmd_rtp_timestamp, WRITE, 3, &[7, 7, 7]);
        assert_eq!(host::peeks(0xee5, 2), [1, 2]);
        assert!(failed());
    }

    /// Channel 1's table.
    const TABLE: u16 = 0x4519 + 0x1e;

    #[test]
    fn payload_types_keep_the_low_bytes() {
        let _mem = host::fresh();
        host::poke(TABLE, &[0x55aa; 30]);
        let words: Vec<u16> = (0..15)
            .map(|i| 0x8080 | (i + 1) << 8 | (i + 0x40))
            .collect();
        run(cod_cmd_chrtp_rx, WRITE | 1, 15, &words);
        assert_eq!(host::peeks(TABLE, 4), [0x01aa, 0x40aa, 0x02aa, 0x41aa]);
        assert_eq!(host::peeks(TABLE + 28, 3), [0x0faa, 0x4eaa, 0]);
        run(cod_cmd_chrtp_rx, READ | 1, 15, &[0; 15]);
        let masked: Vec<u16> = words.iter().map(|w| w & 0x7f7f).collect();
        assert_eq!(data(15), masked);
    }

    #[test]
    fn payload_types_of_another_length() {
        let _mem = host::fresh();
        run(cod_cmd_chrtp_rx, WRITE, 14, &[0x7f7f; 14]);
        assert_eq!(host::peeks(0x4519, 2), [0, 0]);
        assert!(failed());
    }

    /// Channel 2's encoder control and payload type table.
    const ENC: u16 = 0x43f1 + 2 * 0x28;
    const PT: u16 = 0x4519 + 2 * 0x1e;

    fn tx_words() -> Vec<u16> {
        let types = (0..15).map(|i| 0x8000 | (i + 1) << 8 | (i + 0x40));
        [0x1234, 0x5678, 0x9abc].into_iter().chain(types).collect()
    }

    #[test]
    fn tx_write_of_18_words() {
        let _mem = host::fresh();
        host::poke(ENC + 0x18, &[1, 2, 3, 4, 5, 6, 7, 8]);
        host::poke(PT, &[0x55aa; 30]);
        host::poke(PT + 30, &[0x11, 0x22]);
        run(cod_cmd_chrtp_tx, WRITE | 2, 18, &tx_words());
        assert_eq!(
            host::peeks(ENC + 0x18, 8),
            [0, 0, 0, 0, 0x9abc, 0x9abc, 0x1234, 0x5678]
        );
        let high = 0x5500;
        assert_eq!(
            host::peeks(PT + 26, 5),
            [high | 0x8e, high | 0x4d, high | 0x8f, high | 0x4e, 0x11]
        );
        run(cod_cmd_chrtp_tx, READ | 2, 18, &[0; 21]);
        assert_eq!(data(18), tx_words());
        assert_eq!(data(19)[18], 0);
    }

    #[test]
    fn tx_write_of_the_same_ssrc_keeps_the_counters() {
        let _mem = host::fresh();
        host::poke(ENC + 0x18, &[1, 2, 3, 4, 5, 6, 7, 8]);
        run(cod_cmd_chrtp_tx, WRITE | 2, 2, &[7, 8, 9]);
        assert_eq!(host::peeks(ENC + 0x18, 8), [1, 2, 3, 4, 5, 6, 7, 8]);
        run(cod_cmd_chrtp_tx, WRITE | 2, 3, &[7, 9, 10]);
        assert_eq!(host::peeks(ENC + 0x18, 8), [0, 0, 0, 0, 10, 10, 7, 9]);
    }

    #[test]
    fn tx_write_of_another_length() {
        let _mem = host::fresh();
        run(cod_cmd_chrtp_tx, WRITE | 2, 4, &[7, 8, 9, 10]);
        assert_eq!(host::peeks(ENC + 0x1c, 4), [0; 4]);
        assert!(failed());
    }

    #[test]
    fn tx_read_stops_at_the_length() {
        let _mem = host::fresh();
        host::poke(ENC + 0x1c, &[5, 6, 7, 8]);
        host::poke(PT, &[0x55aa; 2]);
        run(cod_cmd_chrtp_tx, READ | 2, 1, &[9; 4]);
        assert_eq!(data(4), [7, 8, 9, 9]);
        run(cod_cmd_chrtp_tx, READ | 2, 19, &[9; 4]);
        assert_eq!((data(1), failed()), (vec![9], true));
        run(cod_cmd_chrtp_tx, READ | 2, 3, &[9; 4]);
        assert_eq!(data(4), [7, 8, 6, 9]);
        run(cod_cmd_chrtp_tx, READ | 2, 4, &[9; 4]);
        assert_eq!(data(4), [7, 8, 6, 0xaaaa]);
    }

    /// Channel 1's contributing sources.
    const CSRC: u16 = 0x43f1 + 0x28 + 0x20;

    #[test]
    fn csrc_round_trip() {
        let _mem = host::fresh();
        host::poke(CSRC, &[9; 8]);
        let words = [0x1f, 0x52, 0x1111, 0x2222, 0x3333, 0x4444];
        run(cod_cmd_chrtp_csrc, WRITE | 1, 6, &words);
        assert_eq!(
            host::peeks(CSRC, 8),
            [0x1f, 2, 0x2222, 0x1111, 0x4444, 0x3333, 0, 0]
        );
        // The write answers into the buffer, with the count masked.
        assert_eq!(data(2), [0x1f, 2]);
        run(cod_cmd_chrtp_csrc, READ | 1, 2, &[0; 7]);
        assert_eq!(data(7), [0x1f, 2, 0x1111, 0x2222, 0x3333, 0x4444, 0]);
        run(cod_cmd_chrtp_csrc, READ | 1, 1, &[0; 2]);
        assert_eq!(data(2), [0x1f, 0]);
    }

    #[test]
    fn csrc_write_of_four_sources() {
        let _mem = host::fresh();
        host::poke(CSRC, &[9; 8]);
        run(
            cod_cmd_chrtp_csrc,
            WRITE | 1,
            10,
            &[1, 4, 1, 2, 3, 4, 5, 6, 7, 8],
        );
        assert_eq!(host::peeks(CSRC, 8), [9; 8]);
        assert!(failed());
    }

    #[test]
    fn csrc_write_of_one_word_clears_the_sources() {
        let _mem = host::fresh();
        host::poke(CSRC, &[9; 8]);
        run(cod_cmd_chrtp_csrc, WRITE | 1, 1, &[5, 3]);
        assert_eq!(host::peeks(CSRC, 8), [5, 0, 0, 0, 0, 0, 0, 0]);
    }

    /// Channel 3's control blocks, and the receiver state at `JB`, which
    /// the memory table names.
    const ENC3: u16 = 0x43f1 + 3 * 0x28;
    const DEC3: u16 = 0x4491 + 3 * 0x22;
    const JB: u16 = 0x5000;
    const JB_ENTRY: u16 = 0xb4d6 + 8 + 2 * 3;

    #[test]
    fn rx_sources() {
        let _mem = host::fresh();
        host::poke(JB_ENTRY, &[JB]);
        host::poke(DEC3 + 0x1d, &[2, 0x2222, 0x1111, 0x4444, 0x3333]);
        host::poke(JB + 0x65, &[0x6666, 0x5555]);
        run(cod_cmd_chrtp_rx_sources, READ | 3, 7, &[0; 8]);
        assert_eq!(
            data(8),
            [3, 0x5555, 0x6666, 0x1111, 0x2222, 0x3333, 0x4444, 0]
        );
        host::poke(DEC3 + 0x10, &[1]);
        run(cod_cmd_chrtp_rx_sources, READ | 3, 7, &[9; 8]);
        assert_eq!(data(8), [0, 0, 0, 0, 0, 0, 0, 9]);
        // The decoder keeps two sources.
        host::poke(DEC3 + 0x10, &[0]);
        host::poke(DEC3 + 0x1d, &[3]);
        run(cod_cmd_chrtp_rx_sources, READ | 3, 7, &[0; 8]);
        assert_eq!(data(1), [3]);
        assert!(!failed());
        run(cod_cmd_chrtp_rx_sources, READ | 3, 8, &[9]);
        assert_eq!((data(1), failed()), (vec![9], true));
        host::poke(0x6af, &[0]);
        run(cod_cmd_chrtp_rx_sources, WRITE | 3, 1, &[9]);
        assert!(failed());
    }

    fn poke32(addr: u16, value: u32) {
        host::poke(addr, &[value as u16, (value >> 16) as u16]);
    }

    /// Receiver state for `expected` and `received` packets, with the
    /// totals at the previous read.
    fn rtcp_setup(expected: u32, received: u32, expected_prior: u32, received_prior: u32) {
        host::poke(JB_ENTRY, &[JB]);
        poke32(0xee5, 0x1234_5678);
        poke32(ENC3 + 0x18, 0x0001_0002);
        poke32(ENC3 + 0x1a, 0x0003_0004);
        poke32(0xef7 + 6, 0x0005_0006);
        poke32(JB + 0x69, received);
        poke32(JB + 0x6b, expected.wrapping_add(0xfff0));
        host::poke(JB + 0x6d, &[0xfff1]);
        poke32(JB + 0x6e, 0x0012_3456);
        poke32(JB + 0x72, expected_prior);
        poke32(JB + 0x74, received_prior);
    }

    #[test]
    fn rtcp_read() {
        let _mem = host::fresh();
        rtcp_setup(100, 90, 60, 55);
        run(cod_cmd_chrtcp, READ | 3, 14, &[9; 15]);
        // 5 of 40 packets lost since the previous read: 32/256.
        assert_eq!(
            data(15),
            [
                0x1234, 0x5678, 1, 2, 3, 4, 5, 6, 0x2000, 10, 1, 0x54, 1, 0x2345, 9
            ]
        );
        assert_eq!(host::peeks(JB + 0x72, 4), [100, 0, 90, 0]);
        run(cod_cmd_chrtcp, READ | 3, 14, &[]);
        assert_eq!(data(10)[8..], [0, 10]);
    }

    #[test]
    fn rtcp_read_without_a_received_packet() {
        let _mem = host::fresh();
        rtcp_setup(100, 0, 60, 55);
        run(cod_cmd_chrtcp, READ | 3, 14, &[9; 15]);
        assert_eq!(
            data(15),
            [0x1234, 0x5678, 1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0, 9]
        );
        assert_eq!(host::peeks(JB + 0x72, 4), [60, 0, 55, 0]);
    }

    #[test]
    fn rtcp_fraction_of_a_long_interval() {
        let _mem = host::fresh();
        rtcp_setup(0x30000, 0x20000, 0, 0);
        run(cod_cmd_chrtcp, READ | 3, 14, &[]);
        // A third: 85/256.
        assert_eq!(data(10)[8..], [0x5501, 0]);
    }

    #[test]
    fn rtcp_fraction_of_all_packets_lost() {
        let _mem = host::fresh();
        // 15 lost of 10 expected: leftover counters, since 5 fewer were
        // received than before.
        rtcp_setup(100, 50, 90, 55);
        run(cod_cmd_chrtcp, READ | 3, 14, &[]);
        assert_eq!(data(10)[8..], [0xff00, 50]);
    }

    #[test]
    fn rtcp_lost_count_is_limited_to_24_bits() {
        let _mem = host::fresh();
        rtcp_setup(0x100_0000, 1, 0, 0);
        run(cod_cmd_chrtcp, READ | 3, 14, &[]);
        assert_eq!(data(10)[8..], [0xff7f, 0xffff]);
        rtcp_setup(1, 0x100_0000, 0, 0);
        run(cod_cmd_chrtcp, READ | 3, 14, &[]);
        assert_eq!(data(10)[8..], [0x0080, 0]);
    }

    #[test]
    fn rtcp_write_clears_the_statistics() {
        let _mem = host::fresh();
        rtcp_setup(100, 90, 60, 55);
        host::poke(JB + 0x68, &[7; 15]);
        run(cod_cmd_chrtcp, WRITE | 3, 0, &[]);
        assert_eq!(host::peeks(ENC3 + 0x18, 4), [0; 4]);
        let mut expected = [0; 15];
        (expected[0], expected[14]) = (7, 7);
        assert_eq!(host::peeks(JB + 0x68, 15), expected);
    }

    #[test]
    fn short_write_is_refused() {
        let _mem = host::fresh();
        run(cod_cmd_chrtp_csrc, WRITE | 1, 0, &[0x8001; 8]);
        assert!(failed());
    }
}
