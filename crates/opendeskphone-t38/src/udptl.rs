//! UDPTL (ITU-T T.38 clause 9.1): the IFP packets in datagrams with a
//! sequence number, and the redundancy that carries earlier IFP packets.
//! FEC is read only for the primary packet.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// Our datagrams carry at most this many earlier IFP packets.
pub const MAX_REDUNDANCY: usize = 3;

#[derive(Debug, PartialEq, Eq)]
pub struct Malformed;

struct Reader<'a> {
    buf: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Result<u8, Malformed> {
        let b = *self.buf.get(self.at).ok_or(Malformed)?;
        self.at += 1;
        Ok(b)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Malformed> {
        let s = self.buf.get(self.at..self.at + n).ok_or(Malformed)?;
        self.at += n;
        Ok(s)
    }

    /// An X.691 length determinant; fragments are not taken.
    fn length(&mut self) -> Result<usize, Malformed> {
        let b = self.byte()?;
        match b >> 6 {
            0 | 1 => Ok(usize::from(b)),
            2 => Ok(usize::from(b & 0x3F) << 8 | usize::from(self.byte()?)),
            _ => Err(Malformed),
        }
    }

    fn open(&mut self) -> Result<&'a [u8], Malformed> {
        let n = self.length()?;
        self.take(n)
    }
}

fn put_length(out: &mut Vec<u8>, n: usize) {
    if n < 0x80 {
        out.push(n as u8);
    } else {
        out.push(0x80 | (n >> 8) as u8);
        out.push(n as u8);
    }
}

fn put_open(out: &mut Vec<u8>, data: &[u8]) {
    put_length(out, data.len());
    out.extend_from_slice(data);
}

/// One received datagram: its sequence number, its IFP packet, and the
/// earlier packets of its redundancy, newest first.
pub struct Datagram<'a> {
    pub seq: u16,
    pub primary: &'a [u8],
    pub secondary: Vec<&'a [u8]>,
}

pub fn parse(buf: &[u8]) -> Result<Datagram<'_>, Malformed> {
    let mut r = Reader { buf, at: 0 };
    let seq = u16::from_be_bytes([r.byte()?, r.byte()?]);
    let primary = r.open()?;
    let mut secondary = Vec::new();
    // A datagram without the recovery field is seen from some gateways.
    if r.at < buf.len() && r.byte()? & 0x80 == 0 {
        for _ in 0..r.length()? {
            secondary.push(r.open()?);
        }
    }
    Ok(Datagram {
        seq,
        primary,
        secondary,
    })
}

/// Builds our datagrams.
pub struct Encoder {
    seq: u16,
    redundancy: usize,
    max_datagram: usize,
    /// The last IFP packets sent, newest first.
    history: VecDeque<Vec<u8>>,
}

impl Encoder {
    /// `redundancy`: earlier packets each datagram repeats, up to
    /// [`MAX_REDUNDANCY`]; they are left out where the datagram would
    /// pass `max_datagram`.
    pub fn new(redundancy: usize, max_datagram: usize) -> Encoder {
        Encoder {
            seq: 0,
            redundancy: redundancy.min(MAX_REDUNDANCY),
            max_datagram,
            history: VecDeque::new(),
        }
    }

    pub fn encode(&mut self, ifp: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.max_datagram.max(ifp.len() + 8));
        out.extend_from_slice(&self.seq.to_be_bytes());
        put_open(&mut out, ifp);
        // secondary-ifp-packets
        out.push(0);
        let count_at = out.len();
        out.push(0);
        let mut count = 0;
        for p in self.history.iter().take(self.redundancy) {
            let before = out.len();
            put_open(&mut out, p);
            if out.len() > self.max_datagram {
                out.truncate(before);
                break;
            }
            count += 1;
        }
        out[count_at] = count;
        self.seq = self.seq.wrapping_add(1);
        if self.redundancy > 0 {
            self.history.push_front(ifp.into());
            self.history.truncate(self.redundancy);
        }
        out
    }
}

/// Puts received datagrams back in order, recovering lost IFP packets
/// from the redundancy of later ones.
#[derive(Default)]
pub struct Decoder {
    /// The sequence number of the next IFP packet to deliver.
    next: Option<u16>,
}

/// What a datagram gives: IFP packets in order, after `lost` packets
/// that no redundancy brought back.
pub struct Delivered<'a> {
    pub lost: u16,
    pub packets: Vec<(u16, &'a [u8])>,
}

impl Decoder {
    pub fn receive<'a>(&mut self, d: &Datagram<'a>) -> Delivered<'a> {
        let mut out = Delivered {
            lost: 0,
            packets: Vec::new(),
        };
        let next = *self.next.get_or_insert(d.seq);
        let ahead = d.seq.wrapping_sub(next);
        // A repeat or a late packet; half the space back counts as old.
        if ahead >= 0x8000 {
            return out;
        }
        let back = usize::from(ahead).min(d.secondary.len());
        out.lost = ahead - back as u16;
        for k in (0..back).rev() {
            let seq = d.seq.wrapping_sub(k as u16 + 1);
            out.packets.push((seq, d.secondary[k]));
        }
        out.packets.push((d.seq, d.primary));
        self.next = Some(d.seq.wrapping_add(1));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redundancy_recovers_losses() {
        let mut enc = Encoder::new(2, 400);
        let sent: Vec<Vec<u8>> = (0..6u8).map(|i| enc.encode(&[i; 3])).collect();
        let mut dec = Decoder::default();
        let mut got = Vec::new();
        let mut lost = 0;
        // 1 is recovered from 2; 3, 4, and 5 are gone except 5's own
        // redundancy brings back 3 and 4.
        for i in [0, 2, 5, 5, 1] {
            let d = parse(&sent[i]).unwrap();
            let r = dec.receive(&d);
            lost += r.lost;
            got.extend(r.packets.iter().map(|(s, p)| (*s, p[0])));
        }
        assert_eq!(lost, 0);
        assert_eq!(got, (0..6).map(|i| (i as u16, i as u8)).collect::<Vec<_>>());

        // Three in a row, one more than the redundancy, lose one.
        let mut enc = Encoder::new(2, 400);
        let sent: Vec<Vec<u8>> = (0..5u8).map(|i| enc.encode(&[i])).collect();
        let mut dec = Decoder::default();
        dec.receive(&parse(&sent[0]).unwrap());
        let r = dec.receive(&parse(&sent[4]).unwrap());
        assert_eq!(r.lost, 1);
        assert_eq!(
            r.packets.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
            [2, 3, 4]
        );
    }

    #[test]
    fn redundancy_stays_within_the_datagram_limit() {
        let mut enc = Encoder::new(3, 30);
        enc.encode(&[1; 10]);
        enc.encode(&[2; 10]);
        let d = enc.encode(&[3; 10]);
        assert!(d.len() <= 30);
        assert_eq!(parse(&d).unwrap().secondary.len(), 1);
    }

    #[test]
    fn long_packets_and_fec() {
        let mut enc = Encoder::new(0, 1000);
        let d = enc.encode(&[7; 300]);
        assert_eq!(&d[..4], &[0, 0, 0x81, 0x2C]);
        let p = parse(&d).unwrap();
        assert_eq!(p.primary.len(), 300);
        // fec-info: npackets 3, one FEC entry.
        let fec = [0, 9, 1, 0xAA, 0x80, 1, 3, 1, 2, 0x55, 0x55];
        let p = parse(&fec).unwrap();
        assert_eq!((p.seq, p.primary, p.secondary.len()), (9, &[0xAA][..], 0));
    }
}
