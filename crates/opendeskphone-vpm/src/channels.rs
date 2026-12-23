// SPDX-License-Identifier: GPL-2.0-or-later
//! The vendor's channel map.  Channel numbers are the caller's choice (the
//! DSP learns of a channel from the first job that names it), but the stock
//! firmware always ends up with this allocation, so it is the safe one.
//! The Polycom family's is stock's order (codecs, then the resampler, then
//! the acoustic path), but not stock's numbers, which come from the order in
//! which its host code opens channels.

use crate::{Codec, Family};

/// Voice streams the vendor opens.
pub const NUM_STREAMS: usize = 3;

/// Channels and instance of one filter bank (new family).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BandChannels {
    pub split: u16,
    pub combine: u16,
    pub instance: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelMap {
    pub family: Family,
}

impl ChannelMap {
    pub fn new(family: Family) -> Self {
        Self { family }
    }

    /// (encode channel, decode channel) of voice stream 0..3.  The PVE
    /// instance of a stream is the stream number.  The Polycom family has
    /// decoders only: stock encodes on the ARM.
    pub fn pve(&self, stream: usize) -> (u16, u16) {
        let s = stream as u16;
        match self.family {
            Family::New => (4 * s, 4 * s + 1),
            Family::Old => (2 * s, 2 * s + 1),
            Family::Polycom => (s, s),
        }
    }

    /// The Polycom family's (encode channel, decode channel) of voice
    /// stream 0..3's `codec`.  As in stock, each encoder and decoder has a
    /// channel of its own; a job's instance is its channel.  The G.722
    /// decoder's is [`Self::pve`].  Every stream shares Opus's one encoder
    /// and one decoder.
    pub fn polycom_codec(&self, stream: usize, codec: Codec) -> (u16, u16) {
        let s = stream as u16;
        let first = match codec {
            Codec::G722 => return self.pve(stream),
            Codec::G729 => 5,
            Codec::Ilbc20 | Codec::Ilbc30 => 11,
            _ => return (17, 18),
        };
        (first + 2 * s, first + 2 * s + 1)
    }

    /// The Polycom family's acoustic path (the RP client), which holds the
    /// canceller of every path.  Stock's come after its 47 or so codec,
    /// resampler, and tone channels.
    pub fn rp(&self) -> u16 {
        47
    }

    /// The Polycom family's resampler (client 11): the channel of the
    /// context that raises the rate, and of the one that lowers the rate.
    /// Stock opens a channel for each of its contexts, those that raise
    /// first.
    pub fn rsmpl(&self) -> (u16, u16) {
        let first = NUM_STREAMS as u16;
        (first, first + 1)
    }

    /// Filter bank of voice stream 0..3 (new family).
    pub fn stream_band(&self, stream: usize) -> Option<BandChannels> {
        let s = stream as u16;
        (self.family == Family::New).then_some(BandChannels {
            split: 4 * s + 2,
            combine: 4 * s + 3,
            instance: s,
        })
    }

    /// HEC instance 0 (handset) or 1 (headset; inferred): channel.
    pub fn hec(&self, instance: u16) -> u16 {
        match self.family {
            Family::New => 12 + 3 * instance,
            Family::Old => 6 + instance,
            Family::Polycom => self.rp(),
        }
    }

    /// Filter bank beside a HEC instance (new family).
    pub fn hec_band(&self, instance: u16) -> Option<BandChannels> {
        (self.family == Family::New).then_some(BandChannels {
            split: 13 + 3 * instance,
            combine: 14 + 3 * instance,
            instance: 3 + instance,
        })
    }

    /// The speakerphone canceller's channel (instance 0).
    pub fn sbaec(&self) -> u16 {
        match self.family {
            Family::New => 18,
            Family::Old => 8,
            Family::Polycom => self.rp(),
        }
    }

    /// Filter bank beside the speakerphone canceller (new family).
    pub fn sbaec_band(&self) -> Option<BandChannels> {
        (self.family == Family::New).then_some(BandChannels {
            split: 19,
            combine: 20,
            instance: 5,
        })
    }

    /// First channel the vendor leaves unused (what its module hands a new
    /// client; diagnostics that must not disturb anything can use it).
    pub fn first_free(&self) -> u16 {
        match self.family {
            Family::New => 21,
            Family::Old => 9,
            Family::Polycom => self.rp() + 1,
        }
    }
}
