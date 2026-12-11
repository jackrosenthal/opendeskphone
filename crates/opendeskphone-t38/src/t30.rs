//! The T.30 control frames the gateway reads and edits: the modulation and
//! ECM of DCS, the switch to image data at CFR, and the capabilities of
//! DIS and DTC.  Frames are HDLC frames in line order: address, control,
//! FCF, FIF.

use crate::ifp::Modulation;

const DIS: u8 = 0x80;
const DTC: u8 = 0x81;
const DCS: u8 = 0x82;
const CTC: u8 = 0x12;
const CFR: u8 = 0x84;
const CTR: u8 = 0xC4;
const RTN: u8 = 0x4C;
const RTP: u8 = 0xCC;

/// FIF octet 1, bit 6: V.8 capabilities.
const V8: u8 = 0x20;
/// FIF octet 2, bits 11 to 14: the modulations.
const RATE_MASK: u8 = 0x3C;
const BIT_V29: u8 = 0x04;
const BIT_V17: u8 = 0x20;
/// FIF octet 4, bit 27: error correction mode.
const ECM: u8 = 0x04;

/// DCS and CTC codes of bits 11 to 14.
const RATES: [(u8, Modulation); 8] = [
    (0x20, Modulation::V17_14400),
    (0x28, Modulation::V17_12000),
    (0x24, Modulation::V17_9600),
    (0x04, Modulation::V29_9600),
    (0x2C, Modulation::V17_7200),
    (0x0C, Modulation::V29_7200),
    (0x08, Modulation::V27_4800),
    (0x00, Modulation::V27_2400),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// From the fax machine on the line.
    Line,
    /// From the T.38 peer.
    Network,
}

/// What the frames so far say about the session.
pub struct Session {
    /// The fastest bit rate both T.38 and the modem take.
    max_bit_rate: u32,
    /// The modulation the line's fax machine sends image data with.
    pub line_fast: Option<Modulation>,
    pub ecm: bool,
    /// Past CFR: fast carriers carry image data, not TCF.
    pub image: bool,
    /// V.17 trains short.
    pub short_train: bool,
}

impl Session {
    pub fn new(max_bit_rate: u32) -> Session {
        Session {
            max_bit_rate,
            line_fast: None,
            ecm: false,
            image: false,
            short_train: false,
        }
    }

    /// Reads `frame` and edits it in place before it goes on.
    pub fn frame(&mut self, from: Side, frame: &mut [u8]) {
        let Some(&fcf) = frame.get(2) else {
            return;
        };
        match fcf {
            DIS | DTC => self.capabilities(frame),
            _ => match fcf & 0xFE {
                DCS => {
                    let m = rate(frame);
                    self.image = false;
                    self.short_train = false;
                    self.ecm = frame.get(6).is_some_and(|b| b & ECM != 0);
                    if from == Side::Line {
                        self.line_fast = m;
                    }
                }
                CTC => {
                    if from == Side::Line {
                        self.line_fast = rate(frame).or(self.line_fast);
                    }
                }
                CFR => {
                    self.image = true;
                    self.short_train = true;
                }
                CTR => self.short_train = false,
                RTN | RTP => {
                    self.image = false;
                    self.short_train = false;
                }
                _ => {}
            },
        }
    }

    fn capabilities(&self, frame: &mut [u8]) {
        if let Some(b) = frame.get_mut(3) {
            // Two V.34 machines would start V.8 over a relay that cannot
            // carry it.
            *b &= !V8;
        }
        if let Some(b) = frame.get_mut(4) {
            if *b & RATE_MASK == 0x2C && self.max_bit_rate < 14400 {
                *b &= !BIT_V17;
            }
            if *b & RATE_MASK == 0x0C && self.max_bit_rate < 9600 {
                *b &= !BIT_V29;
            }
        }
    }
}

fn rate(frame: &[u8]) -> Option<Modulation> {
    let code = frame.get(4)? & RATE_MASK;
    RATES.iter().find(|(c, _)| *c == code).map(|(_, m)| *m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dcs_and_dis() {
        let mut s = Session::new(9600);
        let mut dis = [0xFF, 0x13, DIS, 0x20, 0x2C | 0xC0, 0x00, 0x04];
        s.frame(Side::Network, &mut dis);
        // V.8 off; V.17 off for a 9600 bit/s session, V.29 and V.27ter kept.
        assert_eq!(dis[3..5], [0x00, 0x0C | 0xC0]);

        let mut dcs = [0xFF, 0x13, DCS | 1, 0x00, 0x04 | 0x40, 0x00, ECM];
        s.frame(Side::Line, &mut dcs);
        assert_eq!(s.line_fast, Some(Modulation::V29_9600));
        assert!(s.ecm && !s.image);
        s.frame(Side::Network, &mut [0xFF, 0x13, CFR]);
        assert!(s.image && s.short_train);
        s.frame(Side::Network, &mut [0xFF, 0x13, RTN | 1]);
        assert!(!s.image);
    }
}
