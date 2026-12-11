//! HDLC framing of T.30 (ITU-T T.30 clause 5.3): flags, zero-bit
//! insertion, and the 16-bit FCS.  Bytes on the line side go first bit in
//! the least significant bit.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use crc::{CRC_16_IBM_SDLC, Crc};

const FCS: Crc<u16> = Crc::<u16>::new(&CRC_16_IBM_SDLC);
pub const FLAG: u8 = 0x7E;
/// Longer frames are noise: T.30 frames carry at most 256 octets of
/// facsimile data.
const MAX_FRAME: usize = 300;

#[derive(Debug, PartialEq, Eq)]
pub enum Frame {
    /// A frame with a good FCS, without the FCS.
    Good(Vec<u8>),
    /// A frame between flags whose FCS does not match.
    Bad,
}

/// Finds frames in a bit stream.
#[derive(Default)]
pub struct Decoder {
    ones: u8,
    /// A flag was seen since the start or the last abort.
    synced: bool,
    frame: Vec<u8>,
    byte: u8,
    bits: u8,
}

impl Decoder {
    pub fn put(&mut self, bytes: &[u8], frames: &mut Vec<Frame>) {
        for &b in bytes {
            for i in 0..8 {
                self.bit(b >> i & 1, frames);
            }
        }
    }

    fn bit(&mut self, bit: u8, frames: &mut Vec<Frame>) {
        if bit == 1 {
            self.ones += 1;
            if self.ones >= 7 {
                self.synced = false;
                self.reset();
                return;
            }
        } else {
            match self.ones {
                5 => {
                    // A zero inserted after five ones.
                    self.ones = 0;
                    return;
                }
                6 => {
                    self.ones = 0;
                    self.flag(frames);
                    return;
                }
                _ => self.ones = 0,
            }
        }
        self.byte |= bit << self.bits;
        self.bits += 1;
        if self.bits == 8 {
            if self.frame.len() < MAX_FRAME {
                self.frame.push(self.byte);
            } else {
                self.synced = false;
            }
            self.byte = 0;
            self.bits = 0;
        }
    }

    /// A flag closed what came before it: its first seven bits are in the
    /// last byte, so a whole frame leaves seven bits there.
    fn flag(&mut self, frames: &mut Vec<Frame>) {
        if self.synced && self.frame.len() >= 4 {
            let n = self.frame.len() - 2;
            let fcs = u16::from_le_bytes([self.frame[n], self.frame[n + 1]]);
            if self.bits == 7 && FCS.checksum(&self.frame[..n]) == fcs {
                self.frame.truncate(n);
                frames.push(Frame::Good(core::mem::take(&mut self.frame)));
            } else {
                frames.push(Frame::Bad);
            }
        }
        self.synced = true;
        self.reset();
    }

    fn reset(&mut self) {
        self.frame.clear();
        self.byte = 0;
        self.bits = 0;
    }
}

/// Builds the bit stream of frames and flags.
#[derive(Default)]
pub struct Encoder {
    out: VecDeque<u8>,
    byte: u8,
    bits: u8,
    ones: u8,
    /// Flags since the start.
    pub flags: usize,
}

impl Encoder {
    fn raw(&mut self, bit: u8) {
        self.byte |= bit << self.bits;
        self.bits += 1;
        if self.bits == 8 {
            self.out.push_back(self.byte);
            self.byte = 0;
            self.bits = 0;
        }
    }

    pub fn flag(&mut self) {
        for i in 0..8 {
            self.raw(FLAG >> i & 1);
        }
        self.ones = 0;
        self.flags += 1;
    }

    /// `data` with its FCS and a closing flag.
    pub fn frame(&mut self, data: &[u8]) {
        let fcs = FCS.checksum(data).to_le_bytes();
        for &b in data.iter().chain(&fcs) {
            for i in 0..8 {
                let bit = b >> i & 1;
                self.raw(bit);
                if bit == 1 {
                    self.ones += 1;
                    if self.ones == 5 {
                        self.raw(0);
                        self.ones = 0;
                    }
                } else {
                    self.ones = 0;
                }
            }
        }
        self.flag();
    }

    /// Ends the stream on a byte boundary with idle ones.
    pub fn finish(&mut self) {
        while self.bits != 0 {
            self.raw(1);
        }
    }

    /// Whole bytes ready.
    pub fn len(&self) -> usize {
        self.out.len()
    }

    pub fn pop(&mut self) -> Option<u8> {
        self.out.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_through_any_alignment() {
        // Five ones in a row force inserted zeros.
        let frames: [&[u8]; 2] = [&[0xFF, 0x13, 0x80, 0x00, 0xEE, 0xF8], &[0xFF, 0x03, 0x84]];
        let mut enc = Encoder::default();
        for _ in 0..3 {
            enc.flag();
        }
        enc.frame(frames[0]);
        enc.frame(frames[1]);
        enc.flag();
        enc.finish();
        let bytes: Vec<u8> = core::iter::from_fn(|| enc.pop()).collect();
        // Delay the stream by five bits, as a demodulator that starts
        // mid-byte delivers it.
        let mut shifted = Vec::new();
        let mut acc = 0u16;
        for &b in &bytes {
            acc = acc >> 8 | u16::from(b) << 5;
            shifted.push(acc as u8);
        }
        let mut dec = Decoder::default();
        let mut got = Vec::new();
        dec.put(&shifted, &mut got);
        assert_eq!(
            got,
            [Frame::Good(frames[0].into()), Frame::Good(frames[1].into())]
        );

        let mut bad = bytes.clone();
        bad[6] ^= 0x10;
        let mut got = Vec::new();
        Decoder::default().put(&bad, &mut got);
        assert_eq!(got[0], Frame::Bad);
    }
}
