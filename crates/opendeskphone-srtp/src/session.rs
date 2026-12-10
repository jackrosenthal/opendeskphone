use alloc::vec;
use alloc::vec::Vec;

use crate::{MasterKey, SrtpContext, SrtpError, Suite};

/// The most SSRCs an [`SrtpSession`] tracks in each direction.
pub const MAX_STREAMS: usize = 4;

/// The SRTP and SRTCP of one call: our key protects what we send, and the
/// peer's key checks what we receive.  Each SSRC, in either direction, gets
/// its own rollover counter, replay window, and SRTCP index, so the peer may
/// change SSRC mid-call.  A packet from a new SSRC takes one of the
/// [`MAX_STREAMS`] only once it authenticates.
pub struct SrtpSession {
    tx: Direction,
    rx: Direction,
}

struct Direction {
    /// At most one context has no SSRC yet; it is still fresh, since a
    /// context changes only on a packet that authenticates.
    streams: Vec<(Option<u32>, SrtpContext)>,
}

impl Direction {
    fn new(suite: Suite, master: &MasterKey) -> Self {
        Self {
            streams: vec![(None, SrtpContext::new(suite, master))],
        }
    }

    fn run(
        &mut self,
        ssrc: u32,
        f: impl FnOnce(&mut SrtpContext) -> Result<usize, SrtpError>,
    ) -> Result<usize, SrtpError> {
        let i = match self
            .streams
            .iter()
            .position(|(s, _)| *s == Some(ssrc))
            .or_else(|| self.streams.iter().position(|(s, _)| s.is_none()))
        {
            Some(i) => i,
            None if self.streams.len() < MAX_STREAMS => {
                let fresh = self.streams[0].1.fresh();
                self.streams.push((None, fresh));
                self.streams.len() - 1
            }
            None => return Err(SrtpError::TooManyStreams),
        };
        let (owner, ctx) = &mut self.streams[i];
        let len = f(ctx)?;
        *owner = Some(ssrc);
        Ok(len)
    }
}

fn ssrc(pkt: &[u8], len: usize, at: usize) -> Result<u32, SrtpError> {
    match pkt.get(at..at + 4) {
        Some(b) if len >= at + 4 => Ok(u32::from_be_bytes(b.try_into().expect("4 bytes"))),
        _ => Err(SrtpError::Short),
    }
}

impl SrtpSession {
    pub fn new(suite: Suite, tx: &MasterKey, rx: &MasterKey) -> Self {
        Self {
            tx: Direction::new(suite, tx),
            rx: Direction::new(suite, rx),
        }
    }

    /// As [`SrtpContext::protect`].
    pub fn protect(&mut self, buf: &mut [u8], len: usize) -> Result<usize, SrtpError> {
        let ssrc = ssrc(buf, len, 8)?;
        self.tx.run(ssrc, |c| c.protect(buf, len))
    }

    /// As [`SrtpContext::unprotect`].
    pub fn unprotect(&mut self, pkt: &mut [u8]) -> Result<usize, SrtpError> {
        let ssrc = ssrc(pkt, pkt.len(), 8)?;
        self.rx.run(ssrc, |c| c.unprotect(pkt))
    }

    /// As [`SrtpContext::protect_rtcp`].
    pub fn protect_rtcp(&mut self, buf: &mut [u8], len: usize) -> Result<usize, SrtpError> {
        let ssrc = ssrc(buf, len, 4)?;
        self.tx.run(ssrc, |c| c.protect_rtcp(buf, len))
    }

    /// As [`SrtpContext::unprotect_rtcp`].
    pub fn unprotect_rtcp(&mut self, pkt: &mut [u8]) -> Result<usize, SrtpError> {
        let ssrc = ssrc(pkt, pkt.len(), 4)?;
        self.rx.run(ssrc, |c| c.unprotect_rtcp(pkt))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SRTP_MAX_OVERHEAD;

    fn packet(ssrc: u32, seq: u16) -> Vec<u8> {
        let mut p = vec![0x80, 0x00];
        p.extend_from_slice(&seq.to_be_bytes());
        p.extend_from_slice(&0u32.to_be_bytes());
        p.extend_from_slice(&ssrc.to_be_bytes());
        p.extend_from_slice(&[ssrc as u8; 20]);
        p
    }

    fn protect(ctx: &mut SrtpContext, plain: &[u8]) -> Vec<u8> {
        let mut buf = plain.to_vec();
        buf.resize(plain.len() + SRTP_MAX_OVERHEAD, 0);
        let n = ctx.protect(&mut buf, plain.len()).unwrap();
        buf.truncate(n);
        buf
    }

    #[test]
    fn peer_changes_ssrc() {
        let suite = Suite::AesCm128HmacSha1_80;
        let (ours, theirs) = (MasterKey::from_raw(&[1; 30]), MasterKey::from_raw(&[2; 30]));
        let mut session = SrtpSession::new(suite, &ours, &theirs);
        let mut forger = SrtpContext::new(suite, &ours);
        let mut peer: Vec<SrtpContext> = (0..=MAX_STREAMS)
            .map(|_| SrtpContext::new(suite, &theirs))
            .collect();
        let mut first = Vec::new();
        for (i, ctx) in peer.iter_mut().enumerate().take(MAX_STREAMS) {
            let ssrc = 100 + i as u32;
            // Packets that fail to authenticate do not use up a stream.
            let mut forged = protect(&mut forger, &packet(900 + i as u32, 1));
            assert_eq!(session.unprotect(&mut forged), Err(SrtpError::Auth));

            // Each SSRC starts its own sequence and rollover counter.
            let seq = 0xffff - i as u16;
            let mut pkt = protect(ctx, &packet(ssrc, seq));
            first.push(pkt.clone());
            let n = session.unprotect(&mut pkt).unwrap();
            assert_eq!(pkt[..n], packet(ssrc, seq));
        }
        let mut late = protect(&mut peer[MAX_STREAMS], &packet(200, 1));
        assert_eq!(session.unprotect(&mut late), Err(SrtpError::TooManyStreams));
        assert_eq!(session.unprotect(&mut first[1]), Err(SrtpError::Replay));
        let mut wrapped = protect(&mut peer[0], &packet(100, 0));
        let n = session.unprotect(&mut wrapped).unwrap();
        assert_eq!(wrapped[..n], packet(100, 0));
    }
}
