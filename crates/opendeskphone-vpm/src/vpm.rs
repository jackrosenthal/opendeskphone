// SPDX-License-Identifier: GPL-2.0-or-later
//! Job wrappers, one per job the stock firmware sends.
//!
//! Channel and instance numbers are always the caller's; [`crate::ChannelMap`]
//! has the vendor's map, which is the safe choice.

use crate::abi::{self, Info};
use crate::transport::{RawRequest, Reply, Request, Transport};
use crate::{Error, Family, Result};

/// PVE (vocoder) operations.
pub mod pve {
    pub const ENC_INIT: u16 = 0;
    pub const ENCODE: u16 = 2;
    pub const DEC_INIT: u16 = 3;
    pub const DECODE: u16 = 5;
    pub const QUERY_CODEC: u16 = 6;
    pub const QUERY_RATE_CODE: u16 = 7;
    /// Fixed decode request buffers (measured for G.722 and G.726-32).
    pub const DEC_BUF_NEW: usize = 512;
    pub const DEC_BUF_OLD: usize = 160;
    /// Bytes per entry of the rate-code list.
    pub const RATE_CODE_ENTRY: usize = 4;
    /// Bytes of a codec-properties reply.
    pub const CODEC_PROPS: usize = 536;
}

/// HEC (handset and headset canceller) operations.
pub mod hec {
    pub const INIT: u16 = 0;
    /// Never sent by the vendor in any trace.
    pub const DEINIT: u16 = 1;
    pub const INGRESS: u16 = 2;
    pub const EGRESS: u16 = 3;
    pub const ENABLE: u16 = 4;
    pub const SET_REGS: u16 = 5;
    pub const SET_REG: u16 = 6;
    pub const GET_REGS: u16 = 7;
    pub const GET_STATE: u16 = 8;
    pub const RESET: u16 = 9;
    pub const GET_STATS: u16 = 14;
    pub const NUM_REGS: usize = 17;
    /// Register 0 holds option bits.  The vendor sets these two while the
    /// path plays a local tone ("tone mode") and clears them when the
    /// tone stops; read back as 0x8002 on a stock D60 with the dial tone
    /// on the headset, and 0 otherwise.
    pub const REG_OPTIONS: u16 = 0;
    pub const OPTIONS_TONE: u16 = 0x8002;
    /// Per-frame body: 10 ms as three band buffers (new) or two (old).
    pub const FRAME_NEW: usize = 1120;
    pub const FRAME_OLD: usize = 480;
    pub const STATE_BYTES: usize = 48;
    /// "Register 4" holds the receive gain in dB * 256 (inferred).
    pub const REG_RX_GAIN: u16 = 4;
}

/// SBAEC (speakerphone canceller) operations.
pub mod sbaec {
    pub const INIT: u16 = 0;
    pub const ENABLE: u16 = 1;
    pub const RESET: u16 = 2;
    pub const RESET_COLD: u16 = 3;
    pub const SET_REG: u16 = 4;
    pub const SET_REGS: u16 = 5;
    pub const GET_REGS: u16 = 6;
    pub const GET_STATE: u16 = 7;
    pub const EGRESS: u16 = 8;
    pub const INGRESS: u16 = 9;
    /// Never sent by the vendor in any trace.
    pub const DEINIT: u16 = 13;
    pub const GET_REG: u16 = 16;
    pub const GET_STATS: u16 = 17;
    pub const NUM_REGS_NEW: usize = 932;
    pub const NUM_REGS_OLD: usize = 931;
    /// 10 ms as two band buffers, both families.
    pub const FRAME: usize = 480;
    pub const FRAME_SAMPLES: u16 = 80;
    pub const STATE_BYTES: usize = 40;
    /// Register 0 holds option bits.  The vendor sets bit 1, and bit 15
    /// of the register [`tone_reg`] names, while the speakerphone plays a
    /// local tone ("tone mode"), and clears both when the tone stops
    /// (read back from a stock D60: 2 and 0x8020 with the dial tone on,
    /// 0 and 0x0020 after).
    pub const REG_OPTIONS: u16 = 0;
    pub const OPTIONS_TONE: u16 = 0x0002;
    pub const TONE_REG_BIT: u16 = 0x8000;
    /// Receive gain in dB * 256.
    pub const REG_RX_GAIN: u16 = 2;
    /// Bit 0 of a direction's flag register: the frame job takes and
    /// returns both band buffers.  Without it the DSP returns only the
    /// lower band (twice argument 1 in bytes).  The vendor's canceller
    /// service writes 1 to both registers before its first frames;
    /// measured on a D60, on stock and on this driver.
    pub const FLAG_BOTH_BANDS: u16 = 1;

    use crate::Family;

    /// The second register of tone mode (the old family's register file
    /// is one word shorter below it).
    pub const fn tone_reg(family: Family) -> u16 {
        match family {
            Family::New => 330,
            Family::Old | Family::Polycom => 329,
        }
    }

    /// The flag register of the microphone-side frame job.
    pub const fn ingress_flags_reg(family: Family) -> u16 {
        match family {
            Family::New => 0x300,
            Family::Old | Family::Polycom => 0x2ff,
        }
    }

    /// The flag register of the loudspeaker-side frame job.
    pub const fn egress_flags_reg(family: Family) -> u16 {
        match family {
            Family::New => 0x301,
            Family::Old | Family::Polycom => 0x300,
        }
    }
}

/// BAND (filter bank, new family only) operations.
pub mod band {
    pub const SPLIT_INIT: u16 = 0;
    pub const SPLIT_SWB: u16 = 1;
    pub const SPLIT_WB: u16 = 2;
    pub const COMBINE_INIT: u16 = 3;
    pub const COMBINE_SWB: u16 = 4;
    pub const COMBINE_WB: u16 = 5;
}

/// The Polycom image's vocoder client (client 1, the PVE header): its codec
/// numbers and init body, from stock's `polyapp`.
pub mod polycom {
    pub const G729: u16 = 2;
    pub const G722: u16 = 10;
    pub const ILBC_20: u16 = 0x0c;
    pub const ILBC_30: u16 = 0x0d;
    /// The body of every encoder and decoder init (operations 0 and 3),
    /// whose argument 1 is 1.
    pub const INIT: [u16; 3] = [0, 0x1000, 1];
    /// Argument 2 of the G.722 decoder's init.
    pub const G722_INIT_ARG2: u16 = 40;
    /// Argument 1 of a decode: a frame, or a lost frame without data,
    /// which the decoder conceals.  Argument 2 is 1.
    pub const FRAME_GOOD: u16 = 0x100;
    pub const FRAME_LOST: u16 = 0x600;
    /// Argument 1 of a G.729 decode of a 2-byte SID frame.  A lost G.729
    /// frame is [`FRAME_GOOD`] without data.
    pub const FRAME_SID: u16 = 0x200;

    /// Argument 2 of an encoder's and a decoder's init, as stock sends
    /// them; `None` for a codec stock does not run on client 1.
    pub const fn init_arg2(codec: u16) -> Option<u16> {
        match codec {
            G729 => Some(6),
            G722 => Some(G722_INIT_ARG2),
            ILBC_20 => Some(0x0e),
            ILBC_30 => Some(0x0f),
            _ => None,
        }
    }
}

/// The Polycom image's acoustic path, client 10 ("RP"): one instance per
/// path, with the echo canceller, the echo and noise suppressors, and the
/// gains.  A job's header is 40 bytes, and a result repeats it with the
/// returned length and a status:
///
/// | Offset | Field |
/// | --- | --- |
/// | 0x00 | Job type, channel, client (written by the driver), a zero word |
/// | 0x08 | u32 operation |
/// | 0x0c | u16 body length in words; for audio, the sample count |
/// | 0x10 | u16 instance, from Open's result |
/// | 0x14 | u32 status, 0 for success |
/// | 0x18 | 16 bytes of arguments |
/// | 0x28 | Body |
pub mod rp {
    pub const OPEN: u32 = 0;
    pub const CLOSE: u32 = 1;
    pub const IDLE: u32 = 2;
    pub const ACTIVE: u32 = 3;
    /// Far end in, loudspeaker or receiver signal out.
    pub const RX_FRAME: u32 = 4;
    /// The canceller's output in, what is sent out.
    pub const TX_FRAME: u32 = 5;
    /// Microphone and reference in, the microphone without the echo out.
    pub const AEC: u32 = 6;
    pub const GAIN: u32 = 8;
    pub const LINE_AGC: u32 = 11;
    pub const STATS: u32 = 13;
    /// The echo suppressor.
    pub const AES: u32 = 16;
    /// The noise suppressor.
    pub const NS: u32 = 17;
    pub const BANDWIDTH: u32 = 21;
    /// The echo suppressor's duplex balance.
    pub const DUPLEX_BALANCE: u32 = 26;

    /// 10 ms at the highest rate, 48 kHz.
    pub const MAX_FRAME_SAMPLES: usize = 480;
    pub const STATS_BYTES: usize = 32;
    /// Argument 0x1c of a receive frame, as stock passes it.
    pub const RX_FRAME_ARG: u32 = 15;

    /// Gain directions.
    pub const RX: u16 = 0;
    pub const TX: u16 = 1;

    /// Gains the image takes, in dB, by direction.
    pub const TX_GAIN_DB: (i16, i16) = (-60, 24);
    pub const RX_GAIN_DB: (i16, i16) = (-60, 15);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(u32)]
    pub enum Termination {
        Handset = 0,
        Headset = 1,
        Handsfree = 2,
        UsbHeadset = 3,
        Bluetooth = 4,
    }

    /// The header's bytes after the driver's three words.
    pub const HEADER: usize = 0x28 - DRIVER;
    const DRIVER: usize = 6;
    const ARGS: usize = 0x18;

    /// A header; `args` holds offsets 0x18 to 0x27.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Header {
        pub opcode: u32,
        pub len: u16,
        pub instance: u16,
        pub status: u32,
        pub args: [u8; 16],
    }

    impl Header {
        pub fn new(opcode: u32, instance: u16) -> Self {
            Self {
                opcode,
                instance,
                ..Self::default()
            }
        }

        /// Sets the u16 argument at `offset`, 0x18 to 0x26.
        pub fn u16_at(mut self, offset: usize, v: u16) -> Self {
            self.args[offset - ARGS..][..2].copy_from_slice(&v.to_le_bytes());
            self
        }

        /// Sets the u32 argument at `offset`, 0x18 to 0x24.
        pub fn u32_at(mut self, offset: usize, v: u32) -> Self {
            self.args[offset - ARGS..][..4].copy_from_slice(&v.to_le_bytes());
            self
        }

        /// The u32 argument at `offset`.
        pub fn arg_u32(&self, offset: usize) -> u32 {
            u32::from_le_bytes(self.args[offset - ARGS..][..4].try_into().unwrap())
        }

        /// The frame after the driver's words: this header, then `body`.
        pub fn encode(&self, body: &[u8]) -> Vec<u8> {
            let mut f = vec![0u8; HEADER];
            f[0x08 - DRIVER..][..4].copy_from_slice(&self.opcode.to_le_bytes());
            f[0x0c - DRIVER..][..2].copy_from_slice(&self.len.to_le_bytes());
            f[0x10 - DRIVER..][..2].copy_from_slice(&self.instance.to_le_bytes());
            f[0x14 - DRIVER..][..4].copy_from_slice(&self.status.to_le_bytes());
            f[ARGS - DRIVER..].copy_from_slice(&self.args);
            f.extend_from_slice(body);
            f
        }

        /// The header and body of a frame or result after the driver's
        /// words.
        pub fn decode(frame: &[u8]) -> Option<(Header, &[u8])> {
            if frame.len() < HEADER {
                return None;
            }
            let u16_at = |o: usize| u16::from_le_bytes([frame[o - DRIVER], frame[o - DRIVER + 1]]);
            let u32_at =
                |o: usize| u32::from_le_bytes(frame[o - DRIVER..][..4].try_into().unwrap());
            let h = Header {
                opcode: u32_at(0x08),
                len: u16_at(0x0c),
                instance: u16_at(0x10),
                status: u32_at(0x14),
                args: frame[ARGS - DRIVER..HEADER].try_into().unwrap(),
            };
            Some((h, &frame[HEADER..]))
        }
    }

    /// The noise suppressor's settings (operation 17).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct NoiseSuppressor {
        pub enable: bool,
        pub enhanced: bool,
        pub stationary: u16,
        pub non_stationary: u16,
    }
}

/// The Polycom image's resampler, client 11 ("RSMPL"): contexts that change
/// the rate of PCM by a fixed ratio, one context and one channel each.  A
/// job's header is 48 bytes, and a result repeats it with its own counts
/// and a status:
///
/// | Offset | Field |
/// | --- | --- |
/// | 0x00 | Job type, channel, client (written by the driver), a zero word |
/// | 0x08 | u32 operation |
/// | 0x0c | u16 samples in; the result's, samples out |
/// | 0x10 | u32 context handle, from Init's result |
/// | 0x14 | u32 status, 0 for success |
/// | 0x18 | u32 samples in |
/// | 0x1c | u32 samples out |
/// | 0x20 | u32 ratio of an up job |
/// | 0x24 | u32 ratio of a down job |
/// | 0x30 | Samples |
pub mod rsmpl {
    /// Creates a context; the result's handle names the context.
    pub const INIT: u32 = 0;
    pub const UP: u32 = 1;
    pub const DOWN: u32 = 2;
    pub const RESET: u32 = 3;

    /// The ratio between the context's two rates, as a job gives it.
    /// Stock numbers its contexts with 0 and 1 swapped.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(u32)]
    pub enum Ratio {
        /// 32 kHz and 48 kHz.
        ThreeHalves = 0,
        /// For example, 8 kHz and 16 kHz.
        Two = 1,
        /// 16 kHz and 48 kHz.
        Three = 2,
        Four = 3,
        /// 8 kHz and 48 kHz.
        Six = 4,
    }

    impl Ratio {
        /// (numerator, denominator) of the high rate over the low.
        fn fraction(self) -> (usize, usize) {
            match self {
                Ratio::Two => (2, 1),
                Ratio::ThreeHalves => (3, 2),
                Ratio::Three => (3, 1),
                Ratio::Four => (4, 1),
                Ratio::Six => (6, 1),
            }
        }

        /// The samples an up job makes of `n`, as stock counts them.
        pub fn up(self, n: usize) -> usize {
            let (num, den) = self.fraction();
            n * num / den
        }

        /// The samples a down job makes of `n`, as stock counts them.
        pub fn down(self, n: usize) -> usize {
            let (num, den) = self.fraction();
            n * den / num
        }
    }

    /// The header's bytes after the driver's three words.
    pub const HEADER: usize = 0x30 - DRIVER;
    const DRIVER: usize = 6;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Header {
        pub opcode: u32,
        pub len: u16,
        pub handle: u32,
        pub status: u32,
        pub input: u32,
        pub output: u32,
        pub up: u32,
        pub down: u32,
    }

    impl Header {
        /// The frame after the driver's words: this header, then `body`.
        pub fn encode(&self, body: &[u8]) -> Vec<u8> {
            let mut f = vec![0u8; HEADER];
            let mut put = |o: usize, v: &[u8]| f[o - DRIVER..][..v.len()].copy_from_slice(v);
            put(0x08, &self.opcode.to_le_bytes());
            put(0x0c, &self.len.to_le_bytes());
            put(0x10, &self.handle.to_le_bytes());
            put(0x14, &self.status.to_le_bytes());
            put(0x18, &self.input.to_le_bytes());
            put(0x1c, &self.output.to_le_bytes());
            put(0x20, &self.up.to_le_bytes());
            put(0x24, &self.down.to_le_bytes());
            f.extend_from_slice(body);
            f
        }

        /// The header and body of a frame or result after the driver's
        /// words.
        pub fn decode(frame: &[u8]) -> Option<(Header, &[u8])> {
            if frame.len() < HEADER {
                return None;
            }
            let u32_at =
                |o: usize| u32::from_le_bytes(frame[o - DRIVER..][..4].try_into().unwrap());
            let h = Header {
                opcode: u32_at(0x08),
                len: u16::from_le_bytes([frame[0x0c - DRIVER], frame[0x0d - DRIVER]]),
                handle: u32_at(0x10),
                status: u32_at(0x14),
                input: u32_at(0x18),
                output: u32_at(0x1c),
                up: u32_at(0x20),
                down: u32_at(0x24),
            };
            Some((h, &frame[HEADER..]))
        }
    }
}

/// The Polycom Opus images' Opus codec, client 15: one encoder and one
/// decoder, each a context on a channel of its own.  A job's header is 44
/// bytes, and a result repeats it with the status:
///
/// | Offset | Field |
/// | --- | --- |
/// | 0x00 | Job type, channel, client (written by the driver), a zero word |
/// | 0x08 | u32 operation |
/// | 0x0c | u16 count: samples to encode, body words to decode |
/// | 0x10 | u32 status, 0 for success |
/// | 0x14 | u32 the context's handle, from Create's result |
/// | 0x18 | Five u32 arguments |
/// | 0x2c | Body |
pub mod opus {
    pub const ENC_CREATE: u32 = 0;
    pub const DEC_CREATE: u32 = 1;
    /// Arguments: rate, channels, application (encoder only), then
    /// Create's result arguments 0 and 2.
    pub const ENC_INIT: u32 = 2;
    pub const DEC_INIT: u32 = 3;
    /// Arguments: 1, the most bytes out.  The result's argument 0 is the
    /// packet's bytes.
    pub const ENCODE: u32 = 4;
    /// Arguments: the packet's bytes, decode the next packet's FEC, the
    /// most samples out.  The result's count is the samples.
    pub const DECODE: u32 = 5;
    pub const ENC_RESET: u32 = 6;
    pub const DEC_RESET: u32 = 7;
    /// Arguments: the parameter, its value.
    pub const ENC_SET: u32 = 8;
    pub const DEC_SET: u32 = 10;

    /// Encoder parameters.
    pub const COMPLEXITY: u32 = 0;
    pub const BITRATE: u32 = 1;
    pub const VBR: u32 = 2;
    pub const VBR_CONSTRAINT: u32 = 3;
    pub const FORCE_CHANNELS: u32 = 4;
    pub const MAX_BANDWIDTH: u32 = 5;
    pub const SIGNAL: u32 = 7;
    pub const APPLICATION: u32 = 8;
    pub const INBAND_FEC: u32 = 11;
    pub const PACKET_LOSS_PERC: u32 = 12;
    pub const DTX: u32 = 13;
    pub const LSB_DEPTH: u32 = 14;
    /// Decoder parameter.
    pub const GAIN: u32 = 4;

    /// libopus's values.
    pub const APPLICATION_VOIP: u32 = 2048;
    pub const SIGNAL_VOICE: u32 = 3001;
    pub const BANDWIDTH_WIDEBAND: u32 = 1103;

    /// The PCM rate both coders run at, stock's default.
    pub const RATE: u32 = 16_000;
    /// A frame: 20 ms, as stock sends.
    pub const FRAME_SAMPLES: usize = 320;
    /// The encoder's settings, stock's defaults: constrained VBR at 24
    /// kbit/s, wideband, voice, without FEC or DTX.
    pub const ENCODER: [(u32, u32); 12] = [
        (COMPLEXITY, 7),
        (BITRATE, 24_000),
        (VBR, 1),
        (VBR_CONSTRAINT, 1),
        (FORCE_CHANNELS, 1),
        (MAX_BANDWIDTH, BANDWIDTH_WIDEBAND),
        (SIGNAL, SIGNAL_VOICE),
        (APPLICATION, APPLICATION_VOIP),
        (INBAND_FEC, 0),
        (PACKET_LOSS_PERC, 0),
        (DTX, 0),
        (LSB_DEPTH, 16),
    ];
    /// The most bytes of a packet the encoder makes.
    pub const MAX_PACKET: usize = 400;
    /// The most bytes of a packet the decoder takes.
    pub const MAX_DECODE: usize = 3825;
    /// The most samples a decode gives here: 60 ms.
    pub const MAX_SAMPLES: usize = 960;

    /// The header's bytes after the driver's three words.
    pub const HEADER: usize = 0x2c - DRIVER;
    const DRIVER: usize = 6;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Header {
        pub opcode: u32,
        pub count: u16,
        pub status: u32,
        pub handle: u32,
        pub args: [u32; 5],
    }

    impl Header {
        /// The frame after the driver's words: this header, then `body`,
        /// padded to whole words.
        pub fn encode(&self, body: &[u8]) -> Vec<u8> {
            let mut f = vec![0u8; HEADER];
            let mut put = |o: usize, v: &[u8]| f[o - DRIVER..][..v.len()].copy_from_slice(v);
            put(0x08, &self.opcode.to_le_bytes());
            put(0x0c, &self.count.to_le_bytes());
            put(0x10, &self.status.to_le_bytes());
            put(0x14, &self.handle.to_le_bytes());
            for (i, a) in self.args.iter().enumerate() {
                put(0x18 + 4 * i, &a.to_le_bytes());
            }
            f.extend_from_slice(body);
            if f.len() % 2 == 1 {
                f.push(0);
            }
            f
        }

        /// The header and body of a frame or result after the driver's
        /// words.
        pub fn decode(frame: &[u8]) -> Option<(Header, &[u8])> {
            if frame.len() < HEADER {
                return None;
            }
            let u32_at =
                |o: usize| u32::from_le_bytes(frame[o - DRIVER..][..4].try_into().unwrap());
            let h = Header {
                opcode: u32_at(0x08),
                count: u16::from_le_bytes([frame[0x0c - DRIVER], frame[0x0d - DRIVER]]),
                status: u32_at(0x10),
                handle: u32_at(0x14),
                args: core::array::from_fn(|i| u32_at(0x18 + 4 * i)),
            };
            Some((h, &frame[HEADER..]))
        }
    }

    /// The 10 ms ticks of an Opus packet (RFC 6716, section 3.1), or `None`
    /// for a malformed packet or one that does not last whole ticks.
    pub fn packet_ticks(packet: &[u8]) -> Option<usize> {
        let toc = *packet.first()?;
        let config = toc >> 3;
        // a frame, in units of 2.5 ms
        let quarters: usize = match config {
            0..=11 => [4, 8, 16, 24][usize::from(config & 3)],
            12..=15 => [4, 8][usize::from(config & 1)],
            _ => [1, 2, 4, 8][usize::from(config & 3)],
        };
        let frames = match toc & 3 {
            0 => 1,
            1 | 2 => 2,
            _ => usize::from(*packet.get(1)? & 0x3f),
        };
        let total = frames * quarters;
        (total > 0 && total.is_multiple_of(4)).then_some(total / 4)
    }

    /// `packet` as a packet of an even length, into `out`; returns its
    /// length, or `None` for a malformed packet.  As stock does for its
    /// own packets, a code 0, 1, or 2 packet of an odd length becomes a
    /// code 3 packet, whose frame count byte makes it even, and a code 3
    /// packet gains or drops its padding.
    pub fn even(packet: &[u8], out: &mut [u8]) -> Option<usize> {
        let n = packet.len();
        if n == 0 || out.len() < n + 1 {
            return None;
        }
        if n.is_multiple_of(2) {
            out[..n].copy_from_slice(packet);
            return Some(n);
        }
        let toc = packet[0];
        let count = match toc & 3 {
            0 => 1,
            1 => 2,
            2 => 0x82,
            _ => {
                let info = *packet.get(1)?;
                if info & 0x40 == 0 {
                    // padding of 0 bytes
                    out[0] = toc;
                    out[1] = info | 0x40;
                    out[2] = 0;
                    out[3..n + 1].copy_from_slice(&packet[2..]);
                    return Some(n + 1);
                }
                // without the padding
                let mut at = 2;
                let mut pad = 0;
                loop {
                    let b = usize::from(*packet.get(at)?);
                    at += 1;
                    pad += if b == 255 { 254 } else { b };
                    if b != 255 {
                        break;
                    }
                }
                let end = n.checked_sub(pad).filter(|&e| e >= at)?;
                let body = &packet[at..end];
                out[0] = toc;
                out[1] = info & !0x40;
                let mut len = 2;
                if body.len() % 2 == 1 {
                    out[1] |= 0x40;
                    out[2] = 0;
                    len = 3;
                }
                out[len..len + body.len()].copy_from_slice(body);
                return Some(len + body.len());
            }
        };
        out[0] = toc | 3;
        out[1] = count;
        out[2..n + 1].copy_from_slice(&packet[1..]);
        Some(n + 1)
    }
}

/// The DSP's words are little-endian; so is every CPU these phones have.
pub fn words_to_bytes(words: &[u16]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// A raw job, for diagnostics and replay.
#[derive(Clone, Copy, Debug, Default)]
pub struct Call<'a> {
    pub channel: u16,
    pub client: u16,
    pub instance: u16,
    pub opcode: u16,
    pub codec: u16,
    pub arg1: u16,
    pub arg2: u16,
    pub body: &'a [u8],
    pub timeout_ms: u32,
}

/// A handle on the DSP job interface.
pub struct Vpm<T: Transport> {
    transport: T,
    info: Info,
    family: Family,
    completed: u64,
}

impl<T: Transport> Vpm<T> {
    /// Takes a transport, reads the driver's info, and checks the ABI.
    pub fn new(mut transport: T) -> Result<Self> {
        let info = transport.info()?;
        if info.abi_version != abi::ABI_VERSION {
            return Err(Error::AbiVersion(info.abi_version));
        }
        let family = Family::from_abi(info.family).ok_or(Error::Invalid)?;
        Ok(Self {
            transport,
            info,
            family,
            completed: 0,
        })
    }

    pub fn family(&self) -> Family {
        self.family
    }

    pub fn is_new_family(&self) -> bool {
        self.family == Family::New
    }

    /// Info as of the last refresh.
    pub fn info(&self) -> &Info {
        &self.info
    }

    pub fn refresh_info(&mut self) -> Result<&Info> {
        self.info = self.transport.info()?;
        Ok(&self.info)
    }

    pub fn is_online(&self) -> bool {
        self.info.state == abi::STATE_ONLINE
    }

    /// Jobs the DSP answered, whatever the answer, a result that does not
    /// belong to the request included.
    pub fn completed_jobs(&self) -> u64 {
        self.completed
    }

    fn answered<R>(&mut self, r: Result<R>) -> Result<R> {
        if matches!(r, Ok(_) | Err(Error::Protocol)) {
            self.completed += 1;
        }
        r
    }

    pub fn transport(&mut self) -> &mut T {
        &mut self.transport
    }

    pub fn into_transport(self) -> T {
        self.transport
    }

    /// One job, as given.
    pub fn job(&mut self, c: &Call<'_>, reply: &mut [u8]) -> Result<Reply> {
        let r = self.transport.job(
            &Request {
                channel: c.channel,
                client: c.client,
                instance: c.instance,
                opcode: c.opcode,
                codec: c.codec,
                arg1: c.arg1,
                arg2: c.arg2,
                body: c.body,
                timeout_ms: c.timeout_ms,
            },
            reply,
        );
        self.answered(r)
    }

    /// A job whose result must fill at least `want` bytes of `reply`.
    fn exact(&mut self, c: &Call<'_>, reply: &mut [u8], want: usize) -> Result<Reply> {
        let r = self.job(c, reply)?;
        if r.len < want {
            return Err(Error::ShortReply {
                want,
                got: r.len,
                client: c.client,
                channel: c.channel,
                opcode: c.opcode,
            });
        }
        Ok(r)
    }

    #[allow(clippy::too_many_arguments)]
    fn ctl(
        &mut self,
        client: u16,
        channel: u16,
        instance: u16,
        opcode: u16,
        arg1: u16,
        arg2: u16,
        words: &[u16],
    ) -> Result<Reply> {
        let body = words_to_bytes(words);
        self.job(
            &Call {
                channel,
                client,
                instance,
                opcode,
                arg1,
                arg2,
                body: &body,
                ..Call::default()
            },
            &mut [],
        )
    }

    /// A frame job done in place: `frame` goes in and is replaced by the
    /// result.  Now and then the DSP returns 6 more bytes than it was given
    /// (seen on canceller ingress jobs); they are dropped.
    fn frame(
        &mut self,
        client: u16,
        channel: u16,
        instance: u16,
        opcode: u16,
        arg1: u16,
        frame: &mut [u8],
    ) -> Result<()> {
        let mut out = [0u8; hec::FRAME_NEW + 8];
        let want = frame.len();
        if want > hec::FRAME_NEW {
            return Err(Error::TooLong);
        }
        self.exact(
            &Call {
                channel,
                client,
                instance,
                opcode,
                arg1,
                body: frame,
                ..Call::default()
            },
            &mut out[..want + 8],
            want,
        )?;
        frame.copy_from_slice(&out[..want]);
        Ok(())
    }

    fn fetch(
        &mut self,
        client: u16,
        channel: u16,
        instance: u16,
        opcode: u16,
        out: &mut [u8],
    ) -> Result<usize> {
        let r = self.job(
            &Call {
                channel,
                client,
                instance,
                opcode,
                ..Call::default()
            },
            out,
        )?;
        Ok(r.stored(out.len()))
    }

    // ---- client 1: PVE vocoders ------------------------------------------

    /// Op 7 with codec 0, sent by the vendor on a stream's decode channel:
    /// the firmware's own codec list.  Returns (entries, bytes stored); 76
    /// entries on the new family and 60 on the old, 4 bytes per entry.
    pub fn pve_query_rate_codes(
        &mut self,
        channel: u16,
        instance: u16,
        list: &mut [u8],
    ) -> Result<(u16, usize)> {
        let r = self.job(
            &Call {
                channel,
                client: abi::CLIENT_PVE,
                instance,
                opcode: pve::QUERY_RATE_CODE,
                ..Call::default()
            },
            list,
        )?;
        Ok((r.value1, r.stored(list.len())))
    }

    /// Op 6: codec properties (536 bytes, mostly not decoded).
    pub fn pve_query_codec(
        &mut self,
        channel: u16,
        instance: u16,
        codec: u16,
        props: &mut [u8],
    ) -> Result<usize> {
        let r = self.job(
            &Call {
                channel,
                client: abi::CLIENT_PVE,
                instance,
                opcode: pve::QUERY_CODEC,
                codec,
                ..Call::default()
            },
            props,
        )?;
        Ok(r.stored(props.len()))
    }

    /// Op 0 on the encode channel; `cfg` is three words.
    pub fn pve_enc_init(
        &mut self,
        channel: u16,
        instance: u16,
        codec: u16,
        cfg: &[u16; 3],
    ) -> Result<()> {
        let body = words_to_bytes(cfg);
        self.job(
            &Call {
                channel,
                client: abi::CLIENT_PVE,
                instance,
                opcode: pve::ENC_INIT,
                codec,
                body: &body,
                ..Call::default()
            },
            &mut [],
        )?;
        Ok(())
    }

    /// Op 3 on the decode channel; `cfg` is two words.
    pub fn pve_dec_init(
        &mut self,
        channel: u16,
        instance: u16,
        codec: u16,
        cfg: &[u16; 2],
    ) -> Result<()> {
        let body = words_to_bytes(cfg);
        self.job(
            &Call {
                channel,
                client: abi::CLIENT_PVE,
                instance,
                opcode: pve::DEC_INIT,
                codec,
                body: &body,
                ..Call::default()
            },
            &mut [],
        )?;
        Ok(())
    }

    /// Op 2: one frame of PCM in, one encoded frame out, in the DSP's word
    /// order.  `flags` is argument 1 (0 for G.722 and G.726).  Returns the
    /// encoded length and the status (1 in every frame seen).
    pub fn pve_encode(
        &mut self,
        channel: u16,
        instance: u16,
        codec: u16,
        flags: u16,
        pcm: &[u8],
        out: &mut [u8],
    ) -> Result<(usize, u16)> {
        let r = self.job(
            &Call {
                channel,
                client: abi::CLIENT_PVE,
                instance,
                opcode: pve::ENCODE,
                codec,
                arg1: flags,
                body: pcm,
                ..Call::default()
            },
            out,
        )?;
        Ok((r.bytes(out.len()), r.value1))
    }

    /// Op 5: one encoded frame in (the DSP's word order), PCM out.
    /// `frame_type` is argument 1 (1 for a normal frame; 6 was seen once,
    /// meaning unknown).  The request body is the family's fixed buffer with
    /// the frame at its start; only the new family passes the valid length.
    pub fn pve_decode(
        &mut self,
        channel: u16,
        instance: u16,
        codec: u16,
        frame_type: u16,
        frame: &[u8],
        pcm: &mut [u8],
    ) -> Result<usize> {
        let mut buf = [0u8; pve::DEC_BUF_NEW];
        let new = self.is_new_family();
        let body_len = if new {
            pve::DEC_BUF_NEW
        } else {
            pve::DEC_BUF_OLD
        };
        if frame.len() > body_len {
            return Err(Error::TooLong);
        }
        buf[..frame.len()].copy_from_slice(frame);
        let r = self.job(
            &Call {
                channel,
                client: abi::CLIENT_PVE,
                instance,
                opcode: pve::DECODE,
                codec,
                arg1: frame_type,
                arg2: if new { frame.len() as u16 } else { 0 },
                body: &buf[..body_len],
                ..Call::default()
            },
            pcm,
        )?;
        Ok(r.bytes(pcm.len()))
    }

    // ---- client 4: HEC ----------------------------------------------------

    pub fn hec_frame_bytes(&self) -> usize {
        if self.is_new_family() {
            hec::FRAME_NEW
        } else {
            hec::FRAME_OLD
        }
    }

    /// The Init body is a register file (17 words); arguments 0, 0.
    pub fn hec_init(&mut self, channel: u16, instance: u16, regs: &[u16]) -> Result<()> {
        self.ctl(abi::CLIENT_HEC, channel, instance, hec::INIT, 0, 0, regs)
            .map(drop)
    }

    pub fn hec_enable(&mut self, channel: u16, instance: u16, on: bool) -> Result<()> {
        self.ctl(
            abi::CLIENT_HEC,
            channel,
            instance,
            hec::ENABLE,
            on as u16,
            0,
            &[],
        )
        .map(drop)
    }

    /// Whole register file; arguments 0, 0 as captured.
    pub fn hec_set_regs(&mut self, channel: u16, instance: u16, regs: &[u16]) -> Result<()> {
        self.ctl(
            abi::CLIENT_HEC,
            channel,
            instance,
            hec::SET_REGS,
            0,
            0,
            regs,
        )
        .map(drop)
    }

    pub fn hec_set_reg(&mut self, channel: u16, instance: u16, reg: u16, value: u16) -> Result<()> {
        self.ctl(
            abi::CLIENT_HEC,
            channel,
            instance,
            hec::SET_REG,
            reg,
            value,
            &[],
        )
        .map(drop)
    }

    /// Microphone side, in place; `frame` is [`Self::hec_frame_bytes`] long.
    pub fn hec_ingress(&mut self, channel: u16, instance: u16, frame: &mut [u8]) -> Result<()> {
        self.frame(abi::CLIENT_HEC, channel, instance, hec::INGRESS, 0, frame)
    }

    /// Receiver side, in place.
    pub fn hec_egress(&mut self, channel: u16, instance: u16, frame: &mut [u8]) -> Result<()> {
        self.frame(abi::CLIENT_HEC, channel, instance, hec::EGRESS, 0, frame)
    }

    /// 48-byte state block, not decoded; the vendor polls it every frame.
    pub fn hec_get_state(
        &mut self,
        channel: u16,
        instance: u16,
        state: &mut [u8],
    ) -> Result<usize> {
        self.fetch(abi::CLIENT_HEC, channel, instance, hec::GET_STATE, state)
    }

    /// Internal statistics (6 bytes seen), sent by the vendor once a second.
    pub fn hec_get_stats(
        &mut self,
        channel: u16,
        instance: u16,
        stats: &mut [u8],
    ) -> Result<usize> {
        self.fetch(abi::CLIENT_HEC, channel, instance, hec::GET_STATS, stats)
    }

    // ---- client 3: SBAEC --------------------------------------------------

    pub fn sbaec_num_regs(&self) -> usize {
        if self.is_new_family() {
            sbaec::NUM_REGS_NEW
        } else {
            sbaec::NUM_REGS_OLD
        }
    }

    /// The Init body is a register file; `arg1` is 2 in the vendor's code.
    pub fn sbaec_init(
        &mut self,
        channel: u16,
        instance: u16,
        arg1: u16,
        regs: &[u16],
    ) -> Result<()> {
        self.ctl(
            abi::CLIENT_SBAEC,
            channel,
            instance,
            sbaec::INIT,
            arg1,
            0,
            regs,
        )
        .map(drop)
    }

    pub fn sbaec_enable(&mut self, channel: u16, instance: u16, on: bool) -> Result<()> {
        self.ctl(
            abi::CLIENT_SBAEC,
            channel,
            instance,
            sbaec::ENABLE,
            on as u16,
            0,
            &[],
        )
        .map(drop)
    }

    pub fn sbaec_set_reg(
        &mut self,
        channel: u16,
        instance: u16,
        reg: u16,
        value: u16,
    ) -> Result<()> {
        self.ctl(
            abi::CLIENT_SBAEC,
            channel,
            instance,
            sbaec::SET_REG,
            reg,
            value,
            &[],
        )
        .map(drop)
    }

    /// Registers `first..first + regs.len()`; arguments are first and last.
    pub fn sbaec_set_regs(
        &mut self,
        channel: u16,
        instance: u16,
        first: u16,
        regs: &[u16],
    ) -> Result<()> {
        if regs.is_empty() {
            return Err(Error::Invalid);
        }
        let last = first + regs.len() as u16 - 1;
        self.ctl(
            abi::CLIENT_SBAEC,
            channel,
            instance,
            sbaec::SET_REGS,
            first,
            last,
            regs,
        )
        .map(drop)
    }

    /// Microphone side, in place; `frame` is [`sbaec::FRAME`] bytes.
    ///
    /// Argument 1 is the frame's sample count at 8 kHz (80), as the
    /// vendor's wrapper passes it.  The whole frame comes back only while
    /// bit 0 of the direction's flag register is set (see
    /// [`sbaec::FLAG_BOTH_BANDS`]); the start-up sequence sets it.
    pub fn sbaec_ingress(&mut self, channel: u16, instance: u16, frame: &mut [u8]) -> Result<()> {
        self.frame(
            abi::CLIENT_SBAEC,
            channel,
            instance,
            sbaec::INGRESS,
            sbaec::FRAME_SAMPLES,
            frame,
        )
    }

    /// Loudspeaker side, in place; as [`Self::sbaec_ingress`].
    pub fn sbaec_egress(&mut self, channel: u16, instance: u16, frame: &mut [u8]) -> Result<()> {
        self.frame(
            abi::CLIENT_SBAEC,
            channel,
            instance,
            sbaec::EGRESS,
            sbaec::FRAME_SAMPLES,
            frame,
        )
    }

    /// 40-byte state block, not decoded.
    pub fn sbaec_get_state(
        &mut self,
        channel: u16,
        instance: u16,
        state: &mut [u8],
    ) -> Result<usize> {
        self.fetch(
            abi::CLIENT_SBAEC,
            channel,
            instance,
            sbaec::GET_STATE,
            state,
        )
    }

    /// Two signed result values, meaning not established (levels, by the
    /// look); the vendor asks once a second.
    pub fn sbaec_get_stats(&mut self, channel: u16, instance: u16) -> Result<(i16, i16)> {
        let r = self.job(
            &Call {
                channel,
                client: abi::CLIENT_SBAEC,
                instance,
                opcode: sbaec::GET_STATS,
                ..Call::default()
            },
            &mut [],
        )?;
        Ok((r.value1 as i16, r.value2 as i16))
    }

    // ---- client 8: BAND (new family only) ---------------------------------

    fn band_ok(&self, n: usize) -> Result<()> {
        if !self.is_new_family() {
            return Err(Error::NotOnThisFamily);
        }
        if n == 0 || n > 480 {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    /// Op 0 on a split channel; carries nothing.
    pub fn band_split_init(&mut self, channel: u16, instance: u16) -> Result<()> {
        self.band_ok(1)?;
        self.ctl(
            abi::CLIENT_BAND,
            channel,
            instance,
            band::SPLIT_INIT,
            0,
            0,
            &[],
        )
        .map(drop)
    }

    /// Op 3 on a combine channel; carries nothing.
    pub fn band_combine_init(&mut self, channel: u16, instance: u16) -> Result<()> {
        self.band_ok(1)?;
        self.ctl(
            abi::CLIENT_BAND,
            channel,
            instance,
            band::COMBINE_INIT,
            0,
            0,
            &[],
        )
        .map(drop)
    }

    #[allow(clippy::too_many_arguments)]
    fn band_job(
        &mut self,
        channel: u16,
        instance: u16,
        opcode: u16,
        n: usize,
        input: &[u8],
        out: &mut [u8],
        want: usize,
    ) -> Result<usize> {
        self.band_ok(n)?;
        let r = self.exact(
            &Call {
                channel,
                client: abi::CLIENT_BAND,
                instance,
                opcode,
                arg1: n as u16,
                body: input,
                ..Call::default()
            },
            out,
            want.min(out.len()),
        )?;
        Ok(r.stored(out.len()))
    }

    /// `n` narrowband samples per frame (80 for 10 ms).  In: 8n bytes of
    /// 32 kHz PCM.  Out: 14n bytes, three buffers: 2n (0 to 4 kHz at 8 kHz),
    /// 4n (the 4 to 8 kHz part, at 16 kHz), 8n (the part above 8 kHz, at
    /// 32 kHz).
    pub fn band_split_swb(
        &mut self,
        channel: u16,
        instance: u16,
        n: usize,
        input: &[u8],
        out: &mut [u8],
    ) -> Result<usize> {
        self.band_job(
            channel,
            instance,
            band::SPLIT_SWB,
            n,
            &input[..8 * n],
            out,
            14 * n,
        )
    }

    /// In: 4n bytes of 16 kHz PCM.  Out: 6n bytes, two buffers.
    pub fn band_split_wb(
        &mut self,
        channel: u16,
        instance: u16,
        n: usize,
        input: &[u8],
        out: &mut [u8],
    ) -> Result<usize> {
        self.band_job(
            channel,
            instance,
            band::SPLIT_WB,
            n,
            &input[..4 * n],
            out,
            6 * n,
        )
    }

    /// In: the three band buffers (14n bytes).  Out: 14n bytes again; the
    /// 32 kHz signal is in the third buffer and the 16 kHz signal in the
    /// second (read off the traces: both hold full-band audio in results).
    pub fn band_combine_swb(
        &mut self,
        channel: u16,
        instance: u16,
        n: usize,
        input: &[u8],
        out: &mut [u8],
    ) -> Result<usize> {
        self.band_job(
            channel,
            instance,
            band::COMBINE_SWB,
            n,
            &input[..14 * n],
            out,
            14 * n,
        )
    }

    /// In: two band buffers (6n bytes).  Out: 6n bytes again; the 16 kHz
    /// signal is in the second buffer (it is what the encoder is then given).
    pub fn band_combine_wb(
        &mut self,
        channel: u16,
        instance: u16,
        n: usize,
        input: &[u8],
        out: &mut [u8],
    ) -> Result<usize> {
        self.band_job(
            channel,
            instance,
            band::COMBINE_WB,
            n,
            &input[..6 * n],
            out,
            6 * n,
        )
    }
}

fn pcm_bytes(pcm: &[i16], out: &mut Vec<u8>) {
    out.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
}

fn bytes_pcm(bytes: &[u8], out: &mut [i16]) {
    for (s, b) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
        *s = i16::from_le_bytes(*b);
    }
}

/// Jobs of the Polycom image.
impl<T: Transport> Vpm<T> {
    /// Operation 3 on a decode channel, as stock initializes a decoder.
    pub fn polycom_dec_init(
        &mut self,
        channel: u16,
        instance: u16,
        codec: u16,
        arg2: u16,
    ) -> Result<()> {
        let body = words_to_bytes(&polycom::INIT);
        self.job(
            &Call {
                channel,
                client: abi::CLIENT_PVE,
                instance,
                opcode: pve::DEC_INIT,
                codec,
                arg1: 1,
                arg2,
                body: &body,
                ..Call::default()
            },
            &mut [],
        )
        .map(drop)
    }

    /// Operation 0 on an encode channel, as stock initializes an encoder.
    pub fn polycom_enc_init(
        &mut self,
        channel: u16,
        instance: u16,
        codec: u16,
        arg2: u16,
    ) -> Result<()> {
        let body = words_to_bytes(&polycom::INIT);
        self.job(
            &Call {
                channel,
                client: abi::CLIENT_PVE,
                instance,
                opcode: pve::ENC_INIT,
                codec,
                arg1: 1,
                arg2,
                body: &body,
                ..Call::default()
            },
            &mut [],
        )
        .map(drop)
    }

    /// Operation 2: one frame of PCM in, the encoded frame out in the
    /// DSP's word order.  Returns the encoded bytes, which G.729's Annex B
    /// makes 10, 2 (a SID frame), or 0 (nothing to send).
    pub fn polycom_encode(
        &mut self,
        channel: u16,
        instance: u16,
        codec: u16,
        pcm: &[u8],
        out: &mut [u8],
    ) -> Result<usize> {
        let r = self.job(
            &Call {
                channel,
                client: abi::CLIENT_PVE,
                instance,
                opcode: pve::ENCODE,
                codec,
                body: pcm,
                ..Call::default()
            },
            out,
        )?;
        Ok(usize::from(r.len_field).min(r.stored(out.len())))
    }

    /// Operation 5: one encoded frame in the DSP's word order, or `None`
    /// for a lost frame; PCM out.  Returns the PCM bytes.
    pub fn polycom_decode(
        &mut self,
        channel: u16,
        instance: u16,
        codec: u16,
        frame: Option<&[u8]>,
        pcm: &mut [u8],
    ) -> Result<usize> {
        let kind = if frame.is_some() {
            polycom::FRAME_GOOD
        } else {
            polycom::FRAME_LOST
        };
        self.polycom_decode_as(
            channel,
            instance,
            codec,
            kind,
            frame.unwrap_or_default(),
            pcm,
        )
    }

    /// Operation 5 with `kind` as argument 1 (a `polycom::FRAME_*`).
    pub fn polycom_decode_as(
        &mut self,
        channel: u16,
        instance: u16,
        codec: u16,
        kind: u16,
        frame: &[u8],
        pcm: &mut [u8],
    ) -> Result<usize> {
        let r = self.job(
            &Call {
                channel,
                client: abi::CLIENT_PVE,
                instance,
                opcode: pve::DECODE,
                codec,
                arg1: kind,
                arg2: 1,
                body: frame,
                ..Call::default()
            },
            pcm,
        )?;
        Ok(r.bytes(pcm.len()))
    }

    /// One RP job: returns the result's header, and its body in `out`
    /// (the bytes stored).  A nonzero status, or one other than `status`
    /// where the DSP echoes a value, is an error.
    fn rp_job(
        &mut self,
        channel: u16,
        h: &rp::Header,
        body: &[u8],
        out: &mut [u8],
        status: u32,
    ) -> Result<(rp::Header, usize)> {
        let frame = h.encode(body);
        let mut reply = [0u8; rp::HEADER + 4 * rp::MAX_FRAME_SAMPLES];
        let n = self.transport.raw_job(
            &RawRequest {
                channel,
                client: abi::CLIENT_POLY_RP,
                frame: &frame,
                timeout_ms: 0,
            },
            &mut reply,
        );
        let n = self.answered(n)?;
        let n = n.min(reply.len());
        let (r, rbody) = rp::Header::decode(&reply[..n]).ok_or(Error::ShortReply {
            want: rp::HEADER,
            got: n,
            client: abi::CLIENT_POLY_RP,
            channel,
            opcode: h.opcode as u16,
        })?;
        if r.status != status {
            return Err(Error::Rejected {
                client: abi::CLIENT_POLY_RP,
                opcode: h.opcode,
                status: r.status,
            });
        }
        let stored = rbody.len().min(out.len());
        out[..stored].copy_from_slice(&rbody[..stored]);
        Ok((r, stored))
    }

    fn rp_ctl(&mut self, channel: u16, h: rp::Header) -> Result<()> {
        self.rp_job(channel, &h, &[], &mut [], 0).map(drop)
    }

    /// Operation 0: opens an instance for a path, with frames of 10 ms at
    /// `rate`.  `pcm_channel` is the stock's slot number (0 to 4).  Returns
    /// the instance.
    pub fn rp_open(
        &mut self,
        channel: u16,
        pcm_channel: u16,
        termination: rp::Termination,
        rate: u32,
    ) -> Result<u16> {
        let h = rp::Header::new(rp::OPEN, 0)
            .u16_at(0x18, pcm_channel)
            .u32_at(0x1c, termination as u32)
            .u32_at(0x20, rate);
        Ok(self.rp_job(channel, &h, &[], &mut [], 0)?.0.instance)
    }

    pub fn rp_close(&mut self, channel: u16, instance: u16) -> Result<()> {
        self.rp_ctl(channel, rp::Header::new(rp::CLOSE, instance))
    }

    pub fn rp_idle(&mut self, channel: u16, instance: u16) -> Result<()> {
        self.rp_ctl(channel, rp::Header::new(rp::IDLE, instance))
    }

    /// Operation 3; the frame jobs need an active instance.
    pub fn rp_active(&mut self, channel: u16, instance: u16, port: u16) -> Result<()> {
        self.rp_ctl(
            channel,
            rp::Header::new(rp::ACTIVE, instance).u16_at(0x18, port),
        )
    }

    /// A frame job: `pcm` goes in and is replaced by the result, which
    /// must be no longer.
    fn rp_frame(
        &mut self,
        channel: u16,
        h: rp::Header,
        body: &[u8],
        pcm: &mut [i16],
    ) -> Result<()> {
        let mut out = [0u8; 2 * rp::MAX_FRAME_SAMPLES];
        let (r, stored) = self.rp_job(channel, &h, body, &mut out, 0)?;
        let samples = usize::from(r.len);
        if samples > pcm.len() || 2 * samples > stored {
            return Err(Error::ShortReply {
                want: 2 * pcm.len(),
                got: stored,
                client: abi::CLIENT_POLY_RP,
                channel,
                opcode: h.opcode as u16,
            });
        }
        bytes_pcm(&out[..2 * samples], &mut pcm[..samples]);
        Ok(())
    }

    /// Operation 4: the far end in place, as it is to be played.  `flags`
    /// is argument 0x18 (bit 0: the frame holds audio).
    pub fn rp_rx_frame(
        &mut self,
        channel: u16,
        instance: u16,
        flags: u16,
        pcm: &mut [i16],
    ) -> Result<()> {
        let h = rp::Header {
            len: pcm.len() as u16,
            ..rp::Header::new(rp::RX_FRAME, instance)
                .u16_at(0x18, flags)
                .u32_at(0x1c, rp::RX_FRAME_ARG)
        };
        let mut body = Vec::with_capacity(2 * pcm.len());
        pcm_bytes(pcm, &mut body);
        self.rp_frame(channel, h, &body, pcm)
    }

    /// Operation 5: the canceller's output in place, as it is to be sent.
    pub fn rp_tx_frame(&mut self, channel: u16, instance: u16, pcm: &mut [i16]) -> Result<()> {
        let h = rp::Header {
            len: pcm.len() as u16,
            ..rp::Header::new(rp::TX_FRAME, instance)
        };
        let mut body = Vec::with_capacity(2 * pcm.len());
        pcm_bytes(pcm, &mut body);
        self.rp_frame(channel, h, &body, pcm)
    }

    /// Operation 6 with one microphone: `mic` in place, without the echo of
    /// `reference`, the loudspeaker's signal.  `reference_flag` is
    /// argument 0x1c (bit 0 of the reference frame's flags).
    pub fn rp_aec(
        &mut self,
        channel: u16,
        instance: u16,
        mic: &mut [i16],
        reference: &[i16],
        reference_flag: bool,
    ) -> Result<()> {
        if reference.len() != mic.len() {
            return Err(Error::Invalid);
        }
        let h = rp::Header {
            len: 2 * mic.len() as u16,
            ..rp::Header::new(rp::AEC, instance)
                .u16_at(0x18, 1)
                .u32_at(0x1c, reference_flag as u32)
        };
        let mut body = Vec::with_capacity(4 * mic.len());
        pcm_bytes(mic, &mut body);
        pcm_bytes(reference, &mut body);
        self.rp_frame(channel, h, &body, mic)
    }

    /// Operation 8: a direction's digital gain in dB, clamped to what the
    /// image takes.
    pub fn rp_gain(&mut self, channel: u16, instance: u16, direction: u16, db: i16) -> Result<()> {
        let (lo, hi) = if direction == rp::RX {
            rp::RX_GAIN_DB
        } else {
            rp::TX_GAIN_DB
        };
        self.rp_ctl(
            channel,
            rp::Header::new(rp::GAIN, instance)
                .u16_at(0x18, direction)
                .u16_at(0x1a, db.clamp(lo, hi) as u16),
        )
    }

    pub fn rp_line_agc(&mut self, channel: u16, instance: u16, on: bool) -> Result<()> {
        self.rp_ctl(
            channel,
            rp::Header::new(rp::LINE_AGC, instance).u32_at(0x18, on as u32),
        )
    }

    pub fn rp_aes(&mut self, channel: u16, instance: u16, on: bool) -> Result<()> {
        let h = rp::Header::new(rp::AES, instance).u32_at(0x18, on as u32);
        self.rp_job(channel, &h, &[], &mut [], on as u32).map(drop)
    }

    pub fn rp_duplex_balance(&mut self, channel: u16, instance: u16, level: u32) -> Result<()> {
        self.rp_ctl(
            channel,
            rp::Header::new(rp::DUPLEX_BALANCE, instance).u32_at(0x18, level),
        )
    }

    pub fn rp_ns(&mut self, channel: u16, instance: u16, ns: &rp::NoiseSuppressor) -> Result<()> {
        let h = rp::Header::new(rp::NS, instance)
            .u32_at(0x18, ns.enable as u32)
            .u32_at(0x1c, ns.enhanced as u32)
            .u16_at(0x20, ns.stationary)
            .u16_at(0x22, ns.non_stationary);
        self.rp_job(channel, &h, &[], &mut [], ns.enable as u32)
            .map(drop)
    }

    /// Operation 21: the highest frequency of the call's audio.
    pub fn rp_bandwidth(&mut self, channel: u16, instance: u16, hz: u32) -> Result<()> {
        let h = rp::Header::new(rp::BANDWIDTH, instance).u32_at(0x18, hz);
        self.rp_job(channel, &h, &[], &mut [], hz).map(drop)
    }

    /// Operation 13: the canceller's statistics ([`rp::STATS_BYTES`], not
    /// decoded).
    pub fn rp_stats(
        &mut self,
        channel: u16,
        instance: u16,
        stats: &mut [u8; rp::STATS_BYTES],
    ) -> Result<()> {
        let (_, n) = self.rp_job(
            channel,
            &rp::Header::new(rp::STATS, instance),
            &[],
            stats,
            0,
        )?;
        if n < rp::STATS_BYTES {
            return Err(Error::ShortReply {
                want: rp::STATS_BYTES,
                got: n,
                client: abi::CLIENT_POLY_RP,
                channel,
                opcode: rp::STATS as u16,
            });
        }
        Ok(())
    }

    /// One resampler job: returns the result's header, and its body in
    /// `out` (the bytes stored).  A nonzero status is an error.
    fn rsmpl_job(
        &mut self,
        channel: u16,
        h: &rsmpl::Header,
        body: &[u8],
        out: &mut [u8],
    ) -> Result<(rsmpl::Header, usize)> {
        let frame = h.encode(body);
        let mut reply = [0u8; rsmpl::HEADER + 2 * rp::MAX_FRAME_SAMPLES];
        let n = self.transport.raw_job(
            &RawRequest {
                channel,
                client: abi::CLIENT_POLY_RSMPL,
                frame: &frame,
                timeout_ms: 0,
            },
            &mut reply,
        );
        let n = self.answered(n)?.min(reply.len());
        let (r, rbody) = rsmpl::Header::decode(&reply[..n]).ok_or(Error::ShortReply {
            want: rsmpl::HEADER,
            got: n,
            client: abi::CLIENT_POLY_RSMPL,
            channel,
            opcode: h.opcode as u16,
        })?;
        if r.status != 0 {
            return Err(Error::Rejected {
                client: abi::CLIENT_POLY_RSMPL,
                opcode: h.opcode,
                status: r.status,
            });
        }
        let stored = rbody.len().min(out.len());
        out[..stored].copy_from_slice(&rbody[..stored]);
        Ok((r, stored))
    }

    /// Operation 0: creates a context on `channel`, and returns the
    /// context's handle.  Stock gives each context a separate channel.
    pub fn rsmpl_init(&mut self, channel: u16) -> Result<u32> {
        let h = rsmpl::Header {
            opcode: rsmpl::INIT,
            ..Default::default()
        };
        Ok(self.rsmpl_job(channel, &h, &[], &mut [])?.0.handle)
    }

    /// Operation 3, which stock sends after Init and at the end of a call,
    /// and which reads as a reset.  The handle stays valid.
    pub fn rsmpl_reset(&mut self, channel: u16, handle: u32) -> Result<()> {
        let h = rsmpl::Header {
            opcode: rsmpl::RESET,
            handle,
            ..Default::default()
        };
        self.rsmpl_job(channel, &h, &[], &mut []).map(drop)
    }

    /// Operation 1: `input` at the low rate to `out` at the high, which
    /// must hold [`rsmpl::Ratio::up`] of it.
    pub fn rsmpl_up(
        &mut self,
        channel: u16,
        handle: u32,
        ratio: rsmpl::Ratio,
        input: &[i16],
        out: &mut [i16],
    ) -> Result<()> {
        if out.len() != ratio.up(input.len()) {
            return Err(Error::Invalid);
        }
        let h = rsmpl::Header {
            opcode: rsmpl::UP,
            up: ratio as u32,
            ..rsmpl::Header::default()
        };
        self.rsmpl_resample(channel, handle, h, input, out)
    }

    /// Operation 2: `input` at the high rate to `out` at the low, which
    /// must hold [`rsmpl::Ratio::down`] of it.
    pub fn rsmpl_down(
        &mut self,
        channel: u16,
        handle: u32,
        ratio: rsmpl::Ratio,
        input: &[i16],
        out: &mut [i16],
    ) -> Result<()> {
        if out.len() != ratio.down(input.len()) {
            return Err(Error::Invalid);
        }
        let h = rsmpl::Header {
            opcode: rsmpl::DOWN,
            down: ratio as u32,
            ..rsmpl::Header::default()
        };
        self.rsmpl_resample(channel, handle, h, input, out)
    }

    /// A result must hold as many samples as `out`, by both of its counts.
    fn rsmpl_resample(
        &mut self,
        channel: u16,
        handle: u32,
        h: rsmpl::Header,
        input: &[i16],
        out: &mut [i16],
    ) -> Result<()> {
        if input.len() > rp::MAX_FRAME_SAMPLES || out.len() > rp::MAX_FRAME_SAMPLES {
            return Err(Error::TooLong);
        }
        let h = rsmpl::Header {
            len: input.len() as u16,
            handle,
            input: input.len() as u32,
            output: out.len() as u32,
            ..h
        };
        let mut body = Vec::with_capacity(2 * input.len());
        pcm_bytes(input, &mut body);
        let mut bytes = [0u8; 2 * rp::MAX_FRAME_SAMPLES];
        let (r, stored) = self.rsmpl_job(channel, &h, &body, &mut bytes)?;
        let want = 2 * out.len();
        let got = [2 * r.output as usize, 2 * usize::from(r.len)]
            .into_iter()
            .find(|&n| n != want)
            .unwrap_or(stored.min(want));
        if got != want {
            return Err(Error::ShortReply {
                want,
                got,
                client: abi::CLIENT_POLY_RSMPL,
                channel,
                opcode: h.opcode as u16,
            });
        }
        bytes_pcm(&bytes[..want], out);
        Ok(())
    }

    /// One Opus job: returns the result's header, and its body in `out`
    /// (the bytes stored).  A nonzero status is an error.
    fn opus_job(
        &mut self,
        channel: u16,
        h: &opus::Header,
        body: &[u8],
        out: &mut [u8],
    ) -> Result<(opus::Header, usize)> {
        let frame = h.encode(body);
        let mut reply = [0u8; opus::HEADER + 2 * opus::MAX_SAMPLES];
        let n = self.transport.raw_job(
            &RawRequest {
                channel,
                client: abi::CLIENT_POLY_OPUS,
                frame: &frame,
                timeout_ms: 0,
            },
            &mut reply,
        );
        let n = self.answered(n)?.min(reply.len());
        let (r, rbody) = opus::Header::decode(&reply[..n]).ok_or(Error::ShortReply {
            want: opus::HEADER,
            got: n,
            client: abi::CLIENT_POLY_OPUS,
            channel,
            opcode: h.opcode as u16,
        })?;
        if r.status != 0 {
            return Err(Error::Rejected {
                client: abi::CLIENT_POLY_OPUS,
                opcode: h.opcode,
                status: r.status,
            });
        }
        let stored = rbody.len().min(out.len());
        out[..stored].copy_from_slice(&rbody[..stored]);
        Ok((r, stored))
    }

    /// Creates and inits an Opus encoder (`encoder`) or decoder on
    /// `channel`, mono at [`opus::RATE`], as stock does at start-up, and
    /// returns its handle.
    pub fn opus_open(&mut self, channel: u16, encoder: bool) -> Result<u32> {
        let (create, init) = if encoder {
            (opus::ENC_CREATE, opus::ENC_INIT)
        } else {
            (opus::DEC_CREATE, opus::DEC_INIT)
        };
        let h = opus::Header {
            opcode: create,
            args: [1, 0, 0, 0, 0],
            ..Default::default()
        };
        let (c, _) = self.opus_job(channel, &h, &[], &mut [])?;
        let [a, _, b, _, _] = c.args;
        let args = if encoder {
            [opus::RATE, 1, opus::APPLICATION_VOIP, a, b]
        } else {
            [opus::RATE, 1, a, b, 0]
        };
        let h = opus::Header {
            opcode: init,
            handle: c.handle,
            args,
            ..Default::default()
        };
        self.opus_job(channel, &h, &[], &mut [])?;
        Ok(c.handle)
    }

    /// Sets a parameter of the encoder (`encoder`) or the decoder.
    pub fn opus_set(
        &mut self,
        channel: u16,
        handle: u32,
        encoder: bool,
        param: u32,
        value: u32,
    ) -> Result<()> {
        let h = opus::Header {
            opcode: if encoder {
                opus::ENC_SET
            } else {
                opus::DEC_SET
            },
            handle,
            args: [param, value, 0, 0, 0],
            ..Default::default()
        };
        self.opus_job(channel, &h, &[], &mut []).map(drop)
    }

    /// Resets the encoder (`encoder`) or the decoder for a new stream.
    pub fn opus_reset(&mut self, channel: u16, handle: u32, encoder: bool) -> Result<()> {
        let h = opus::Header {
            opcode: if encoder {
                opus::ENC_RESET
            } else {
                opus::DEC_RESET
            },
            handle,
            ..Default::default()
        };
        self.opus_job(channel, &h, &[], &mut []).map(drop)
    }

    /// Encodes a frame of `pcm` into `out`; returns the packet's bytes, 0
    /// when the encoder sends no packet.
    pub fn opus_encode(
        &mut self,
        channel: u16,
        handle: u32,
        pcm: &[i16],
        out: &mut [u8],
    ) -> Result<usize> {
        if pcm.len() > rp::MAX_FRAME_SAMPLES {
            return Err(Error::TooLong);
        }
        let h = opus::Header {
            opcode: opus::ENCODE,
            count: pcm.len() as u16,
            handle,
            args: [1, out.len() as u32, 0, 0, 0],
            ..Default::default()
        };
        let mut body = Vec::with_capacity(2 * pcm.len());
        pcm_bytes(pcm, &mut body);
        let (r, stored) = self.opus_job(channel, &h, &body, out)?;
        let n = r.args[0] as usize;
        Ok(if n < 2 { 0 } else { n.min(stored) })
    }

    /// Decodes `packet`, of an even length, into `pcm`, or with `None`
    /// conceals a lost packet of `pcm.len()` samples; returns the samples.
    pub fn opus_decode(
        &mut self,
        channel: u16,
        handle: u32,
        packet: Option<&[u8]>,
        pcm: &mut [i16],
    ) -> Result<usize> {
        let packet = packet.unwrap_or_default();
        if packet.len() % 2 == 1 || pcm.len() > opus::MAX_SAMPLES {
            return Err(Error::Invalid);
        }
        if packet.len() > opus::MAX_DECODE {
            return Err(Error::TooLong);
        }
        let h = opus::Header {
            opcode: opus::DECODE,
            count: (packet.len() / 2) as u16,
            handle,
            args: [packet.len() as u32, 0, pcm.len() as u32, 0, 0],
            ..Default::default()
        };
        let mut bytes = [0u8; 2 * opus::MAX_SAMPLES];
        let (r, stored) = self.opus_job(channel, &h, packet, &mut bytes)?;
        let n = usize::from(r.count).min(pcm.len()).min(stored / 2);
        bytes_pcm(&bytes[..2 * n], &mut pcm[..n]);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MockTransport;
    use crate::transport::Frame;

    fn vpm() -> Vpm<MockTransport> {
        let mut t = MockTransport::new(Family::Polycom);
        t.log = Some(Vec::new());
        Vpm::new(t).unwrap()
    }

    fn last(vpm: &mut Vpm<MockTransport>) -> Frame {
        vpm.transport()
            .log
            .as_ref()
            .unwrap()
            .last()
            .unwrap()
            .clone()
    }

    /// The word at byte `offset` of the whole job frame, counting the three
    /// words the driver writes.
    fn word(f: &Frame, offset: usize) -> u16 {
        f.words[(offset - 6) / 2]
    }

    fn dword(f: &Frame, offset: usize) -> u32 {
        u32::from(word(f, offset)) | u32::from(word(f, offset + 2)) << 16
    }

    #[test]
    fn rp_jobs_have_stocks_layout() {
        let mut v = vpm();
        let rp_ch = 47;

        assert_eq!(
            v.rp_open(rp_ch, 0, rp::Termination::Handsfree, 16_000)
                .unwrap(),
            1
        );
        let f = last(&mut v);
        assert_eq!((f.client, f.channel, f.words.len()), (10, rp_ch, 17));
        assert_eq!(word(&f, 0x06), 0);
        assert_eq!(dword(&f, 0x08), rp::OPEN);
        assert_eq!(word(&f, 0x10), 0);
        assert_eq!(word(&f, 0x18), 0);
        assert_eq!(dword(&f, 0x1c), 2);
        assert_eq!(dword(&f, 0x20), 16_000);

        v.rp_active(rp_ch, 1, 0).unwrap();
        let f = last(&mut v);
        assert_eq!((dword(&f, 0x08), word(&f, 0x10)), (rp::ACTIVE, 1));

        let mut pcm = [7i16; 160];
        v.rp_rx_frame(rp_ch, 1, 1, &mut pcm).unwrap();
        let f = last(&mut v);
        assert_eq!(dword(&f, 0x08), rp::RX_FRAME);
        assert_eq!(word(&f, 0x0c), 160);
        assert_eq!(word(&f, 0x18), 1);
        assert_eq!(dword(&f, 0x1c), 15);
        assert_eq!(f.words.len(), 17 + 160);
        assert_eq!(f.words[17], 7);

        let mut mic = [3i16; 160];
        let reference = [5i16; 160];
        v.rp_aec(rp_ch, 1, &mut mic, &reference, true).unwrap();
        let f = last(&mut v);
        assert_eq!(dword(&f, 0x08), rp::AEC);
        assert_eq!(word(&f, 0x0c), 320);
        assert_eq!(word(&f, 0x18), 1);
        assert_eq!(dword(&f, 0x1c), 1);
        assert_eq!((f.words[17], f.words[17 + 160]), (3, 5));
        assert_eq!(f.words.len(), 17 + 320);

        v.rp_tx_frame(rp_ch, 1, &mut mic).unwrap();
        let f = last(&mut v);
        assert_eq!((dword(&f, 0x08), word(&f, 0x0c)), (rp::TX_FRAME, 160));

        v.rp_gain(rp_ch, 1, rp::RX, -90).unwrap();
        let f = last(&mut v);
        assert_eq!(dword(&f, 0x08), rp::GAIN);
        assert_eq!(word(&f, 0x0c), 0);
        assert_eq!((word(&f, 0x18), word(&f, 0x1a) as i16), (rp::RX, -60));
        v.rp_gain(rp_ch, 1, rp::TX, 30).unwrap();
        let f = last(&mut v);
        assert_eq!((word(&f, 0x18), word(&f, 0x1a) as i16), (rp::TX, 24));

        v.rp_ns(
            rp_ch,
            1,
            &rp::NoiseSuppressor {
                enable: true,
                enhanced: true,
                stationary: 195,
                non_stationary: 8,
            },
        )
        .unwrap();
        let f = last(&mut v);
        assert_eq!(dword(&f, 0x08), rp::NS);
        assert_eq!((dword(&f, 0x18), dword(&f, 0x1c)), (1, 1));
        assert_eq!((word(&f, 0x20), word(&f, 0x22)), (195, 8));

        v.rp_aes(rp_ch, 1, true).unwrap();
        v.rp_duplex_balance(rp_ch, 1, 0).unwrap();
        v.rp_bandwidth(rp_ch, 1, 7000).unwrap();
        let f = last(&mut v);
        assert_eq!((dword(&f, 0x08), dword(&f, 0x18)), (rp::BANDWIDTH, 7000));

        let mut stats = [1u8; rp::STATS_BYTES];
        v.rp_stats(rp_ch, 1, &mut stats).unwrap();
        assert_eq!(stats, [0; rp::STATS_BYTES]);

        v.rp_idle(rp_ch, 1).unwrap();
        v.rp_close(rp_ch, 1).unwrap();
        let f = last(&mut v);
        assert_eq!((dword(&f, 0x08), word(&f, 0x10)), (rp::CLOSE, 1));
    }

    #[test]
    fn rp_results_are_checked() {
        let mut v = vpm();
        // a status other than the echoed value
        v.transport().set_raw_handler(|req, reply| {
            let (mut h, _) = rp::Header::decode(req.frame).unwrap();
            h.status = 0x7e0;
            h.len = 161;
            let f = h.encode(&[0; 322]);
            let n = f.len().min(reply.len());
            reply[..n].copy_from_slice(&f[..n]);
            Ok(f.len())
        });
        assert_eq!(
            v.rp_aes(47, 1, true),
            Err(Error::Rejected {
                client: 10,
                opcode: rp::AES,
                status: 0x7e0
            })
        );
        // a frame result longer than its request
        v.transport().set_raw_handler(|req, reply| {
            let (mut h, body) = rp::Header::decode(req.frame).unwrap();
            h.len += 1;
            let mut out = body.to_vec();
            out.extend([0, 0]);
            let f = h.encode(&out);
            reply[..f.len()].copy_from_slice(&f);
            Ok(f.len())
        });
        let mut pcm = [0i16; 160];
        assert!(matches!(
            v.rp_tx_frame(47, 1, &mut pcm),
            Err(Error::ShortReply { .. })
        ));
        // a result without a whole header
        v.transport().set_raw_handler(|_, _| Ok(10));
        assert!(matches!(
            v.rp_idle(47, 1),
            Err(Error::ShortReply {
                want: rp::HEADER,
                got: 10,
                ..
            })
        ));
    }

    #[test]
    fn polycom_decoder_jobs() {
        let mut v = vpm();
        v.polycom_dec_init(0, 0, polycom::G722, polycom::G722_INIT_ARG2)
            .unwrap();
        let f = last(&mut v);
        // word 3, instance, codec, operation, arguments, body bytes, body
        assert_eq!(f.client, abi::CLIENT_PVE);
        assert_eq!(f.words, [0, 0, 10, 3, 1, 40, 6, 0, 0x1000, 1]);

        let mut pcm = [0u8; 320];
        let n = v
            .polycom_decode(0, 0, polycom::G722, Some(&[0x11; 80]), &mut pcm)
            .unwrap();
        assert_eq!(n, 320);
        let f = last(&mut v);
        assert_eq!(&f.words[..7], [0, 0, 10, 5, 0x100, 1, 80]);
        assert_eq!(f.words.len(), 7 + 40);

        v.polycom_decode(0, 0, polycom::G722, None, &mut pcm)
            .unwrap();
        let f = last(&mut v);
        assert_eq!(f.words, [0, 0, 10, 5, 0x600, 1, 0]);
    }

    #[test]
    fn opus_jobs() {
        let mut v = vpm();
        let enc = v.opus_open(17, true).unwrap();
        let log = v.transport().log.replace(Vec::new()).unwrap();
        let jobs: Vec<_> = log
            .iter()
            .map(|f| {
                let args: Vec<_> = (0..5).map(|i| dword(f, 0x18 + 4 * i)).collect();
                (f.client, f.channel, dword(f, 0x08), dword(f, 0x14), args)
            })
            .collect();
        // Create, then Init with Create's first and third results
        assert_eq!(
            jobs,
            [
                (15, 17, opus::ENC_CREATE, 0, vec![1, 0, 0, 0, 0]),
                (
                    15,
                    17,
                    opus::ENC_INIT,
                    enc,
                    vec![16_000, 1, 2048, 0x1000, 0x3000]
                ),
            ]
        );

        let mut packet = [0u8; opus::MAX_PACKET];
        let n = v.opus_encode(17, enc, &[0x100; 320], &mut packet).unwrap();
        let f = last(&mut v);
        assert_eq!(
            (f.words[3], dword(&f, 0x18), dword(&f, 0x1c)),
            (320, 1, 400)
        );
        assert_eq!(n, 41);

        let dec = v.opus_open(18, false).unwrap();
        let mut even = [0u8; opus::MAX_PACKET + 1];
        let m = opus::even(&packet[..n], &mut even).unwrap();
        let mut pcm = [0i16; opus::MAX_SAMPLES];
        assert_eq!(v.opus_decode(18, dec, Some(&even[..m]), &mut pcm), Ok(320));
        // body words in the count, bytes and the most samples in the arguments
        let f = last(&mut v);
        assert_eq!(
            (f.words[3], dword(&f, 0x18), dword(&f, 0x20)),
            (21, 42, opus::MAX_SAMPLES as u32)
        );
        assert_eq!(
            v.opus_decode(18, dec, Some(&packet[..n]), &mut pcm),
            Err(Error::Invalid)
        );
        assert_eq!(v.opus_decode(18, dec, None, &mut pcm[..320]), Ok(320));
    }

    #[test]
    fn opus_packets() {
        // SILK 20 ms; four CELT 2.5 ms frames; CELT 5 ms; two SILK 60 ms
        assert_eq!(opus::packet_ticks(&[9 << 3]), Some(2));
        assert_eq!(opus::packet_ticks(&[16 << 3 | 3, 4]), Some(1));
        assert_eq!(opus::packet_ticks(&[17 << 3]), None);
        assert_eq!(opus::packet_ticks(&[3 << 3 | 1]), Some(12));
        assert_eq!(opus::packet_ticks(&[]), None);

        let even = |p: &[u8]| {
            let mut out = [0u8; 16];
            opus::even(p, &mut out).map(|n| out[..n].to_vec())
        };
        assert_eq!(even(&[0x48, 1, 2, 3]), Some(vec![0x48, 1, 2, 3]));
        // code 0, 1, and 2 become code 3
        assert_eq!(even(&[0x48, 1, 2]), Some(vec![0x4b, 1, 1, 2]));
        assert_eq!(even(&[0x49, 1, 2]), Some(vec![0x4b, 2, 1, 2]));
        assert_eq!(
            even(&[0x4a, 1, 9, 8, 7]),
            Some(vec![0x4b, 0x82, 1, 9, 8, 7])
        );
        // code 3 gains padding of 0 bytes, or drops its padding
        assert_eq!(even(&[0x4b, 1, 5]), Some(vec![0x4b, 0x41, 0, 5]));
        assert_eq!(
            even(&[0x4b, 0x42, 2, 5, 6, 0, 0]),
            Some(vec![0x4b, 2, 5, 6])
        );
        assert_eq!(
            even(&[0x4b, 0x41, 1, 5, 6, 0, 0]),
            Some(vec![0x4b, 0x41, 0, 5, 6, 0])
        );
        assert_eq!(even(&[0x4b, 0x42, 9]), None);
    }

    #[test]
    fn polycom_encoder_jobs() {
        let mut v = vpm();
        v.polycom_enc_init(5, 5, polycom::ILBC_30, 0x0f).unwrap();
        let f = last(&mut v);
        assert_eq!(f.words, [0, 5, 0x0d, 0, 1, 0x0f, 6, 0, 0x1000, 1]);

        let mut out = [0u8; 64];
        let n = v
            .polycom_encode(5, 5, polycom::ILBC_30, &[0; 480], &mut out)
            .unwrap();
        assert_eq!(n, 50);
        let f = last(&mut v);
        assert_eq!(&f.words[..7], [0, 5, 0x0d, 2, 0, 0, 480]);

        v.polycom_decode_as(8, 8, polycom::G729, polycom::FRAME_SID, &[1, 2], &mut out)
            .unwrap();
        let f = last(&mut v);
        assert_eq!(f.words, [0, 8, 2, 5, 0x200, 1, 2, 0x0201]);
    }
}
