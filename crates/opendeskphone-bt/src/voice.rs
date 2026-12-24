//! Call audio over HCI, for a controller without audio pins, i.e., a USB
//! dongle.  The socket carries 16-bit samples at 8 kHz, which the controller
//! codes, or for wide-band speech mSBC frames, which are coded here.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bt_classic_sbc::msbc::{
    H2_SYNC, MSBC_PACKET_LEN, MSBC_PCM_SAMPLES, MsbcDecoder, MsbcEncoder, h2_sequence,
};

use crate::sock;

/// First byte of an mSBC frame, after the two bytes of its H2 header.
const MSBC_SYNC: u8 = 0xad;

/// How late the headset's audio may be before silence takes its place.
const PATIENCE: Duration = Duration::from_millis(20);
/// The most audio that waits for the headset.  More is old, and only adds
/// delay.
const QUEUE_LIMIT: Duration = Duration::from_millis(60);

/// An open voice connection whose audio [`VoiceStream`] exchanges.
#[derive(Clone, Debug)]
pub struct VoiceSocket(Arc<OwnedFd>);

impl VoiceSocket {
    pub(crate) fn new(fd: OwnedFd) -> VoiceSocket {
        VoiceSocket(Arc::new(fd))
    }
}

impl PartialEq for VoiceSocket {
    fn eq(&self, other: &VoiceSocket) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for VoiceSocket {}

struct Msbc {
    encoder: MsbcEncoder,
    decoder: MsbcDecoder,
    /// Samples short of a frame.
    pcm: Vec<i16>,
    /// Received bytes short of a frame.
    bytes: Vec<u8>,
}

/// Mono audio to and from the headset, at [`VoiceStream::rate`].
pub struct VoiceStream {
    socket: VoiceSocket,
    msbc: Option<Msbc>,
    received: VecDeque<i16>,
    queued: VecDeque<u8>,
}

impl VoiceStream {
    pub fn new(socket: VoiceSocket, wideband: bool) -> io::Result<VoiceStream> {
        // What came before now is old.
        let mut packet = [0; 256];
        while sock::read(socket.0.as_raw_fd(), &mut packet)?.is_some_and(|n| n > 0) {}
        Ok(VoiceStream {
            socket,
            msbc: wideband.then(|| Msbc {
                encoder: MsbcEncoder::new(),
                decoder: MsbcDecoder::new(),
                pcm: Vec::new(),
                bytes: Vec::new(),
            }),
            received: VecDeque::new(),
            queued: VecDeque::new(),
        })
    }

    pub fn rate(&self) -> u32 {
        if self.msbc.is_some() { 16_000 } else { 8_000 }
    }

    fn samples(&self, time: Duration) -> usize {
        (time.as_millis() as u32 * self.rate() / 1000) as usize
    }

    /// Fills `buf`, at the headset's pace.  Fails when the connection has
    /// ended.
    pub fn read(&mut self, buf: &mut [i16]) -> io::Result<()> {
        let time = Duration::from_secs(1) * buf.len() as u32 / self.rate();
        let deadline = Instant::now() + time + PATIENCE;
        loop {
            self.receive()?;
            let left = deadline.saturating_duration_since(Instant::now());
            if self.received.len() >= buf.len() || left.is_zero() {
                break;
            }
            sock::wait_readable(self.socket.0.as_raw_fd(), left)?;
        }
        let most = buf.len() + self.samples(PATIENCE);
        let old = self.received.len().saturating_sub(most);
        self.received.drain(..old);
        for sample in buf {
            *sample = self.received.pop_front().unwrap_or(0);
        }
        Ok(())
    }

    /// Queues samples for the headset.  [`VoiceStream::read`] sends them.
    pub fn write(&mut self, buf: &[i16]) {
        match &mut self.msbc {
            None => self.queued.extend(buf.iter().flat_map(|s| s.to_le_bytes())),
            Some(msbc) => {
                msbc.pcm.extend_from_slice(buf);
                let (frames, rest) = msbc.pcm.as_chunks::<MSBC_PCM_SAMPLES>();
                for frame in frames {
                    self.queued.extend(encode(&mut msbc.encoder, frame));
                }
                msbc.pcm = rest.to_vec();
            }
        }
        // A whole number of frames goes, for the headset to stay in step.
        while self.queued_time() > QUEUE_LIMIT {
            self.queued.drain(..MSBC_PACKET_LEN);
        }
    }

    /// How long the queued audio plays.
    pub fn queued_time(&self) -> Duration {
        let bytes = self.queued.len() as u32;
        match self.msbc {
            // 60 bytes for 7.5 ms, and 16 for 1 ms.
            Some(_) => Duration::from_micros(125) * bytes,
            None => Duration::from_micros(1000) * bytes / 16,
        }
    }

    /// Takes the packets that have arrived.  The controller has no flow
    /// control for voice: each packet from it asks for one of the same size.
    fn receive(&mut self) -> io::Result<()> {
        let mut packet = [0; 256];
        while let Some(n) = sock::read(self.socket.0.as_raw_fd(), &mut packet)? {
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.decode(&packet[..n]);
            self.send(n)?;
        }
        Ok(())
    }

    fn decode(&mut self, packet: &[u8]) {
        let Some(msbc) = &mut self.msbc else {
            let samples = packet.as_chunks::<2>().0;
            self.received
                .extend(samples.iter().map(|s| i16::from_le_bytes(*s)));
            return;
        };
        msbc.bytes.extend_from_slice(packet);
        let mut at = 0;
        // The packets do not start where the frames do.
        while let Some(frame) = msbc.bytes.get(at..at + MSBC_PACKET_LEN) {
            if frame[0] != H2_SYNC || h2_sequence(frame[1]).is_none() || frame[2] != MSBC_SYNC {
                at += 1;
                continue;
            }
            let mut pcm = [0; MSBC_PCM_SAMPLES];
            if let Ok(decoded) = msbc.decoder.decode_packet(frame, &mut pcm) {
                for _ in 0..decoded.lost {
                    self.received.extend(pcm);
                }
                self.received.extend(pcm);
            }
            at += MSBC_PACKET_LEN;
        }
        msbc.bytes.drain(..at);
    }

    fn send(&mut self, n: usize) -> io::Result<()> {
        while self.queued.len() < n {
            match &mut self.msbc {
                None => self.queued.resize(n, 0),
                Some(msbc) => {
                    let silence = encode(&mut msbc.encoder, &[0; MSBC_PCM_SAMPLES]);
                    self.queued.extend(silence);
                }
            }
        }
        let packet: Vec<u8> = self.queued.drain(..n).collect();
        match sock::write(self.socket.0.as_raw_fd(), &packet) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
            result => result,
        }
    }
}

fn encode(encoder: &mut MsbcEncoder, pcm: &[i16]) -> [u8; MSBC_PACKET_LEN] {
    let mut packet = [0; MSBC_PACKET_LEN];
    encoder
        .encode_packet(pcm, &mut packet)
        .expect("one frame of samples, and room for its packet");
    packet
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    fn stream(wideband: bool) -> (VoiceStream, OwnedFd) {
        let mut fds = [0; 2];
        // SAFETY: `fds` has room for the two descriptors, which are new.
        let (ours, controller) = unsafe {
            let kind = libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
            assert_eq!(
                libc::socketpair(libc::AF_UNIX, kind, 0, fds.as_mut_ptr()),
                0
            );
            (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
        };
        let stream = VoiceStream::new(VoiceSocket::new(ours), wideband).unwrap();
        (stream, controller)
    }

    fn sent(controller: &OwnedFd) -> Vec<Vec<u8>> {
        let mut packets = Vec::new();
        let mut buf = [0; 256];
        while let Ok(Some(n)) = sock::read(controller.as_raw_fd(), &mut buf) {
            packets.push(buf[..n].to_vec());
        }
        packets
    }

    fn sine(samples: usize) -> Vec<i16> {
        (0..samples)
            .map(|i| ((i as f64 * 0.2).sin() * 8000.0) as i16)
            .collect()
    }

    /// The largest correlation of `a` with `b` at any delay, as a part of
    /// the power of `b`.
    fn likeness(a: &[i16], b: &[i16]) -> f64 {
        let power: f64 = b.iter().map(|s| f64::from(*s).powi(2)).sum();
        a.windows(b.len())
            .map(|w| {
                let product: f64 = w
                    .iter()
                    .zip(b)
                    .map(|(x, y)| f64::from(*x) * f64::from(*y))
                    .sum();
                product / power
            })
            .fold(0.0, f64::max)
    }

    #[test]
    fn narrowband_sends_a_packet_for_each_received() {
        let (mut stream, controller) = stream(false);
        stream.write(&[1, -2, 3]);
        for _ in 0..2 {
            sock::write(controller.as_raw_fd(), &[5, 0, 0xff, 0xff]).unwrap();
        }
        let mut buf = [0; 4];
        stream.read(&mut buf).unwrap();
        assert_eq!(buf, [5, -1, 5, -1]);
        // Silence follows the last sample.
        assert_eq!(sent(&controller), [[1, 0, 0xfe, 0xff], [3, 0, 0, 0]]);
    }

    #[test]
    fn wideband_frames_cross_packets_and_garbage() {
        let (mut stream, controller) = stream(true);
        let audio = sine(1200);
        let mut encoder = MsbcEncoder::new();
        let mut bytes = vec![1, 8, 0];
        for frame in audio.as_chunks::<MSBC_PCM_SAMPLES>().0 {
            bytes.extend(encode(&mut encoder, frame));
        }
        stream.write(&audio[..960]);
        for packet in bytes.as_chunks::<24>().0 {
            sock::write(controller.as_raw_fd(), packet).unwrap();
        }
        let mut heard = vec![0; 1080];
        stream.read(&mut heard).unwrap();
        assert!(likeness(&heard, &audio[..600]) > 0.9);

        let mut decoder = MsbcDecoder::new();
        let mut said = Vec::new();
        for frame in sent(&controller).concat().as_chunks::<MSBC_PACKET_LEN>().0 {
            let mut pcm = [0; MSBC_PCM_SAMPLES];
            assert_eq!(decoder.decode_packet(frame, &mut pcm).unwrap().lost, 0);
            said.extend(pcm);
        }
        assert!(likeness(&said, &audio[..600]) > 0.9);
    }

    #[test]
    fn a_late_headset_is_silent_and_an_absent_one_is_an_error() {
        let (mut stream, controller) = stream(false);
        let mut buf = [7; 8];
        stream.read(&mut buf).unwrap();
        assert_eq!(buf, [0; 8]);
        drop(controller);
        assert!(stream.read(&mut buf).is_err());
    }
}
