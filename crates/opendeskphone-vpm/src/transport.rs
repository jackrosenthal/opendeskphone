// SPDX-License-Identifier: GPL-2.0-or-later
//! How a job reaches the DSP: the kernel device, or a mock for tests.

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::Path;

use crate::abi::{self, Info, Job, RawJob};
use crate::{Error, Family, Result};

pub const DEFAULT_DEVICE: &str = "/dev/bcmring-vpm";

/// One request as the transport sees it.
#[derive(Debug)]
pub struct Request<'a> {
    pub channel: u16,
    pub client: u16,
    pub instance: u16,
    pub opcode: u16,
    pub codec: u16,
    pub arg1: u16,
    pub arg2: u16,
    pub body: &'a [u8],
    /// 0 selects the driver default (1000 ms).
    pub timeout_ms: u32,
}

/// A job given as its frame: what follows the three words the driver
/// writes (job type, channel, client), header and body.
#[derive(Debug)]
pub struct RawRequest<'a> {
    pub channel: u16,
    pub client: u16,
    pub frame: &'a [u8],
    /// 0 selects the driver default (1000 ms).
    pub timeout_ms: u32,
}

/// What came back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    pub value1: u16,
    pub value2: u16,
    /// The body-length word of the result header.  The DSP leaves 0 here
    /// for some results that carry a body.
    pub len_field: u16,
    /// Result body bytes as carried by the transport; may exceed the buffer.
    pub len: usize,
}

impl Reply {
    /// Bytes stored in a buffer of `max` bytes.
    pub fn stored(&self, max: usize) -> usize {
        self.len.min(max)
    }

    /// How many bytes of the result are meaningful: the header's length word
    /// if it is plausible, otherwise what the transport carried.
    pub fn bytes(&self, max: usize) -> usize {
        let n = self.stored(max);
        if self.len_field != 0 && usize::from(self.len_field) <= n {
            usize::from(self.len_field)
        } else {
            n
        }
    }
}

pub trait Transport {
    fn info(&mut self) -> Result<Info>;
    fn job(&mut self, req: &Request<'_>, reply: &mut [u8]) -> Result<Reply>;
    /// Stores the result after its first three words in `reply` and
    /// returns its length as carried, which may exceed `reply`.
    fn raw_job(&mut self, req: &RawRequest<'_>, reply: &mut [u8]) -> Result<usize>;
}

impl<T: Transport + ?Sized> Transport for Box<T> {
    fn info(&mut self) -> Result<Info> {
        (**self).info()
    }
    fn job(&mut self, req: &Request<'_>, reply: &mut [u8]) -> Result<Reply> {
        (**self).job(req, reply)
    }
    fn raw_job(&mut self, req: &RawRequest<'_>, reply: &mut [u8]) -> Result<usize> {
        (**self).raw_job(req, reply)
    }
}

/// `/dev/bcmring-vpm`.
#[derive(Debug)]
pub struct Device {
    file: File,
}

impl Device {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        Ok(Self { file })
    }

    pub fn open_default() -> Result<Self> {
        Self::open(DEFAULT_DEVICE)
    }
}

impl Transport for Device {
    fn info(&mut self) -> Result<Info> {
        let mut info = Info::default();
        // SAFETY: the ioctl writes one `Info` to the pointer.
        let r = unsafe {
            libc::ioctl(
                self.file.as_raw_fd(),
                abi::IOC_INFO as _,
                &mut info as *mut Info,
            )
        };
        if r < 0 {
            return Err(Error::last_os());
        }
        Ok(info)
    }

    fn job(&mut self, req: &Request<'_>, reply: &mut [u8]) -> Result<Reply> {
        let mut job = Job {
            channel: req.channel,
            client: req.client,
            instance: req.instance,
            opcode: req.opcode,
            codec: req.codec,
            arg1: req.arg1,
            arg2: req.arg2,
            reply_len_field: 0,
            body_len: req.body.len() as u32,
            reply_max: reply.len() as u32,
            reply_len: 0,
            timeout_ms: req.timeout_ms,
            body: if req.body.is_empty() {
                0
            } else {
                req.body.as_ptr() as usize as u64
            },
            reply: if reply.is_empty() {
                0
            } else {
                reply.as_mut_ptr() as usize as u64
            },
        };
        // SAFETY: the pointers in `job` are valid for the lengths given for
        // the duration of the call.
        let r = unsafe {
            libc::ioctl(
                self.file.as_raw_fd(),
                abi::IOC_JOB as _,
                &mut job as *mut Job,
            )
        };
        if r < 0 {
            return Err(Error::last_os());
        }
        Ok(Reply {
            value1: job.arg1,
            value2: job.arg2,
            len_field: job.reply_len_field,
            len: job.reply_len as usize,
        })
    }

    fn raw_job(&mut self, req: &RawRequest<'_>, reply: &mut [u8]) -> Result<usize> {
        let mut job = RawJob {
            channel: req.channel,
            client: req.client,
            len: req.frame.len() as u32,
            reply_max: reply.len() as u32,
            timeout_ms: req.timeout_ms,
            frame: req.frame.as_ptr() as usize as u64,
            reply: if reply.is_empty() {
                0
            } else {
                reply.as_mut_ptr() as usize as u64
            },
            ..RawJob::default()
        };
        // SAFETY: the pointers in `job` are valid for the lengths given for
        // the duration of the call.
        let r = unsafe {
            libc::ioctl(
                self.file.as_raw_fd(),
                abi::IOC_RAW_JOB as _,
                &mut job as *mut RawJob,
            )
        };
        if r < 0 {
            return Err(Error::last_os());
        }
        Ok(job.reply_len as usize)
    }
}

/// A job as recorded by [`MockTransport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub channel: u16,
    pub client: u16,
    pub instance: u16,
    pub opcode: u16,
    pub codec: u16,
    pub arg1: u16,
    pub arg2: u16,
    pub body: Vec<u8>,
}

/// A job's frame after its first three words, as the driver would write
/// it to the ring, for [`MockTransport::log`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub client: u16,
    pub channel: u16,
    pub words: Vec<u16>,
}

impl Frame {
    fn of_job(req: &Request<'_>) -> Self {
        let mut words = vec![0, req.instance];
        if req.client == abi::CLIENT_PVE {
            words.push(req.codec);
        }
        words.extend([req.opcode, req.arg1, req.arg2, req.body.len() as u16]);
        if req.client == abi::CLIENT_SBAEC {
            words.push(0);
        }
        words.extend(bytes_to_words(req.body));
        Self {
            client: req.client,
            channel: req.channel,
            words,
        }
    }
}

/// Samples and encoded bytes of a frame of the Polycom image's codec.
fn polycom_frame(codec: u16) -> Option<(usize, usize)> {
    use crate::vpm::polycom;
    match codec {
        polycom::G722 => Some((160, 80)),
        polycom::G729 => Some((80, 10)),
        polycom::ILBC_20 => Some((160, 38)),
        polycom::ILBC_30 => Some((240, 50)),
        _ => None,
    }
}

fn bytes_to_words(bytes: &[u8]) -> impl Iterator<Item = u16> + '_ {
    bytes
        .chunks(2)
        .map(|c| u16::from_le_bytes([c[0], c.get(1).copied().unwrap_or(0)]))
}

type Handler = Box<dyn FnMut(&Request<'_>, &mut [u8]) -> Result<Reply> + Send>;
type RawHandler = Box<dyn FnMut(&RawRequest<'_>, &mut [u8]) -> Result<usize> + Send>;

/// A transport without hardware.  It records every job and answers with
/// results of the right size: frames are returned unchanged, queries and
/// state polls return zeros, and the two captured codecs get a stand-in
/// that keeps frame sizes (not a codec).  A handler can replace the answers.
pub struct MockTransport {
    pub family: Family,
    pub state: u32,
    pub jobs: Vec<Recorded>,
    /// Keep at most this many recorded jobs (oldest dropped); 0 = unlimited.
    pub keep: usize,
    /// Every job's frame, raw jobs included, in order, while `Some`.
    pub log: Option<Vec<Frame>>,
    handler: Option<Handler>,
    raw_handler: Option<RawHandler>,
    count: u32,
    /// The speakerphone canceller's flag registers (microphone side,
    /// loudspeaker side), as the DSP keeps them.
    sbaec_flags: [u16; 2],
}

impl MockTransport {
    pub fn new(family: Family) -> Self {
        Self {
            family,
            state: abi::STATE_ONLINE,
            jobs: Vec::new(),
            keep: 0,
            log: None,
            handler: None,
            raw_handler: None,
            count: 0,
            sbaec_flags: [0; 2],
        }
    }

    pub fn with_handler(
        family: Family,
        handler: impl FnMut(&Request<'_>, &mut [u8]) -> Result<Reply> + Send + 'static,
    ) -> Self {
        let mut t = Self::new(family);
        t.handler = Some(Box::new(handler));
        t
    }

    /// Replaces the answers to raw jobs.
    pub fn set_raw_handler(
        &mut self,
        handler: impl FnMut(&RawRequest<'_>, &mut [u8]) -> Result<usize> + Send + 'static,
    ) {
        self.raw_handler = Some(Box::new(handler));
    }

    /// The default answers to raw jobs, usable from a custom handler as a
    /// fallback.  The Polycom image's RP client answers each job with its
    /// header, status 0 (or the value the job sets, where the DSP echoes
    /// it), and: Open the instance 1, the frame jobs their frame (the
    /// canceller its microphone), and Statistics 32 zero bytes.  The
    /// resampler answers Init with the handle 0x100 plus the channel, and a
    /// resampling job with the samples it asks for, each the nearest input
    /// sample.  The Opus client answers Create with the handle 0x100 plus
    /// the channel, an encode with a 20 ms wideband packet of one byte per
    /// eight samples, and a decode with the packet's samples (as many as
    /// asked for a lost packet), each a byte of the packet in its high
    /// byte.  Other clients answer with nothing.
    pub fn default_raw_answer(req: &RawRequest<'_>, reply: &mut [u8]) -> Result<usize> {
        use crate::vpm::rp;
        if req.client == abi::CLIENT_POLY_RSMPL {
            return Self::rsmpl_answer(req, reply);
        }
        if req.client == abi::CLIENT_POLY_OPUS {
            return Self::opus_answer(req, reply);
        }
        if req.client != abi::CLIENT_POLY_RP {
            return Ok(0);
        }
        let (mut h, body) = rp::Header::decode(req.frame).ok_or(Error::Invalid)?;
        let out: Vec<u8> = match h.opcode {
            rp::OPEN => {
                h.instance = 1;
                Vec::new()
            }
            rp::RX_FRAME | rp::TX_FRAME => body.to_vec(),
            rp::AEC => {
                h.len /= 2;
                body[..body.len().min(2 * usize::from(h.len))].to_vec()
            }
            rp::STATS => {
                h.len = (rp::STATS_BYTES / 2) as u16;
                vec![0; rp::STATS_BYTES]
            }
            _ => Vec::new(),
        };
        if matches!(h.opcode, rp::AES | rp::NS | rp::BANDWIDTH) {
            h.status = h.arg_u32(0x18);
        }
        let frame = h.encode(&out);
        let n = frame.len().min(reply.len());
        reply[..n].copy_from_slice(&frame[..n]);
        Ok(frame.len())
    }

    fn rsmpl_answer(req: &RawRequest<'_>, reply: &mut [u8]) -> Result<usize> {
        use crate::vpm::rsmpl;
        let (mut h, body) = rsmpl::Header::decode(req.frame).ok_or(Error::Invalid)?;
        let mut out = Vec::new();
        match h.opcode {
            rsmpl::INIT => h.handle = 0x100 + u32::from(req.channel),
            rsmpl::UP | rsmpl::DOWN => {
                let input: Vec<_> = bytes_to_words(body).collect();
                let n = h.output as usize;
                for i in 0..n {
                    let s = input.get(i * input.len() / n).copied().unwrap_or(0);
                    out.extend(s.to_le_bytes());
                }
                h.len = n as u16;
            }
            _ => {}
        }
        let frame = h.encode(&out);
        let n = frame.len().min(reply.len());
        reply[..n].copy_from_slice(&frame[..n]);
        Ok(frame.len())
    }

    fn opus_answer(req: &RawRequest<'_>, reply: &mut [u8]) -> Result<usize> {
        use crate::vpm::opus;
        let (mut h, body) = opus::Header::decode(req.frame).ok_or(Error::Invalid)?;
        let mut out = Vec::new();
        match h.opcode {
            opus::ENC_CREATE | opus::DEC_CREATE => {
                h.handle = 0x100 + u32::from(req.channel);
                h.args = [0x1000, 0x2000, 0x3000, 0, 0];
            }
            opus::ENCODE => {
                let pcm: Vec<_> = bytes_to_words(body).collect();
                out.push(9 << 3);
                out.extend(pcm.iter().step_by(8).map(|s| (s >> 8) as u8));
                h.args[0] = out.len() as u32;
            }
            opus::DECODE => {
                let packet = &body[..(h.args[0] as usize).min(body.len())];
                let want = h.args[2] as usize;
                let n = match opus::packet_ticks(packet) {
                    Some(ticks) => (ticks * 160).min(want),
                    None if packet.is_empty() => want,
                    None => 0,
                };
                for i in 0..n {
                    let b = packet.get(1 + i / 8).copied().unwrap_or(0);
                    out.extend((i16::from(b as i8) << 8).to_le_bytes());
                }
                h.count = n as u16;
            }
            _ => {}
        }
        let frame = h.encode(&out);
        let n = frame.len().min(reply.len());
        reply[..n].copy_from_slice(&frame[..n]);
        Ok(frame.len())
    }

    /// The default answers, usable from a custom handler as a fallback.
    pub fn default_answer(family: Family, req: &Request<'_>, reply: &mut [u8]) -> Result<Reply> {
        let new = family == Family::New;
        let mut r = Reply {
            value1: req.arg1,
            value2: req.arg2,
            len_field: 0,
            len: 0,
        };
        let mut fill = |data: &[u8]| {
            let n = data.len().min(reply.len());
            reply[..n].copy_from_slice(&data[..n]);
            data.len()
        };
        match (req.client, req.opcode) {
            (abi::CLIENT_PVE, 7) => {
                let count = if new { 76 } else { 60 };
                r.value1 = count;
                r.len = fill(&vec![0u8; 4 * usize::from(count)]);
            }
            (abi::CLIENT_PVE, 6) => r.len = fill(&[0u8; 536]),
            (abi::CLIENT_PVE, 2) if family == Family::Polycom => {
                // A frame of the codec's size, each byte a sample's high byte.
                let n = polycom_frame(req.codec).map_or(0, |(_, bytes)| bytes);
                let out: Vec<u8> = (0..n)
                    .map(|i| req.body.get(2 * i + 1).copied().unwrap_or(0))
                    .collect();
                r.len_field = out.len() as u16;
                r.len = fill(&out);
            }
            (abi::CLIENT_PVE, 2) => {
                // Stand-in "encoder": keeps sizes (4:1), not a codec.
                let out: Vec<u8> = req.body.as_chunks::<4>().0.iter().map(|c| c[1]).collect();
                r.value1 = 1;
                r.value2 = 0;
                r.len_field = out.len() as u16;
                r.len = fill(&out);
            }
            (abi::CLIENT_PVE, 5) if family == Family::Polycom => {
                // A frame's samples, or as many of concealment for a lost
                // frame, each byte the high byte of two samples
                let samples = polycom_frame(req.codec).map_or(160, |(samples, _)| samples);
                let mut out = vec![0u8; 2 * samples];
                for (i, &b) in req.body.iter().take(samples / 2).enumerate() {
                    out[4 * i + 1] = b;
                    out[4 * i + 3] = b;
                }
                r.len_field = out.len() as u16;
                r.len = fill(&out);
            }
            (abi::CLIENT_PVE, 5) => {
                let valid = if new {
                    usize::from(req.arg2)
                } else if req.codec == 4 {
                    20
                } else {
                    80
                };
                let valid = valid.min(req.body.len());
                let mut out = Vec::with_capacity(valid * 4);
                for &b in &req.body[..valid] {
                    out.extend_from_slice(&[0, b, 0, b]);
                }
                r.len_field = out.len() as u16;
                r.len = fill(&out);
            }
            (abi::CLIENT_HEC, 2 | 3) | (abi::CLIENT_SBAEC, 8 | 9) => r.len = fill(req.body),
            (abi::CLIENT_HEC, 8) => r.len = fill(&[0u8; 48]),
            (abi::CLIENT_SBAEC, 7) => r.len = fill(&[0u8; 40]),
            (abi::CLIENT_HEC, 14) => r.len = fill(&[0u8; 6]),
            (abi::CLIENT_BAND, _) if !new => return Err(Error::Invalid),
            (abi::CLIENT_BAND, 1) => {
                // 8n in, 14n out: crude decimation, enough to keep sizes.
                let n = usize::from(req.arg1);
                let mut out = vec![0u8; 14 * n];
                for i in 0..n.min(req.body.len() / 8) {
                    out[2 * i..2 * i + 2].copy_from_slice(&req.body[8 * i..8 * i + 2]);
                }
                r.len = fill(&out);
            }
            (abi::CLIENT_BAND, 2) => {
                let n = usize::from(req.arg1);
                let mut out = vec![0u8; 6 * n];
                for i in 0..n.min(req.body.len() / 4) {
                    out[2 * i..2 * i + 2].copy_from_slice(&req.body[4 * i..4 * i + 2]);
                }
                r.len = fill(&out);
            }
            (abi::CLIENT_BAND, 4) => {
                let n = usize::from(req.arg1);
                let mut out = req.body.to_vec();
                out.resize(14 * n, 0);
                for i in 0..n {
                    let s = [out[2 * i], out[2 * i + 1]];
                    for k in 0..2 {
                        out[2 * n + 4 * i + 2 * k..][..2].copy_from_slice(&s);
                    }
                    for k in 0..4 {
                        out[6 * n + 8 * i + 2 * k..][..2].copy_from_slice(&s);
                    }
                }
                r.len = fill(&out);
            }
            (abi::CLIENT_BAND, 5) => {
                let n = usize::from(req.arg1);
                let mut out = req.body.to_vec();
                out.resize(6 * n, 0);
                for i in 0..n {
                    let s = [out[2 * i], out[2 * i + 1]];
                    for k in 0..2 {
                        out[2 * n + 4 * i + 2 * k..][..2].copy_from_slice(&s);
                    }
                }
                r.len = fill(&out);
            }
            _ => {}
        }
        Ok(r)
    }
}

impl MockTransport {
    /// What a D60's DSP was measured to do with the speakerphone
    /// canceller's frame jobs: the result carries both band buffers only
    /// while bit 0 of the direction's flag register is set, and otherwise
    /// twice argument 1 in bytes.  Register writes are followed here so
    /// that a caller that forgets the flags sees the short result.
    fn sbaec_model(&mut self, req: &Request<'_>, answer: Result<Reply>) -> Result<Reply> {
        use crate::vpm::sbaec;
        if req.client != abi::CLIENT_SBAEC {
            return answer;
        }
        let regs = [
            sbaec::ingress_flags_reg(self.family),
            sbaec::egress_flags_reg(self.family),
        ];
        match req.opcode {
            sbaec::SET_REG => {
                for (flag, reg) in self.sbaec_flags.iter_mut().zip(regs) {
                    if req.arg1 == reg {
                        *flag = req.arg2;
                    }
                }
            }
            sbaec::INIT | sbaec::SET_REGS => {
                let first = if req.opcode == sbaec::INIT {
                    0
                } else {
                    usize::from(req.arg1)
                };
                for (flag, reg) in self.sbaec_flags.iter_mut().zip(regs) {
                    if let Some(word) = usize::from(reg)
                        .checked_sub(first)
                        .and_then(|i| req.body.get(2 * i..2 * i + 2))
                    {
                        *flag = u16::from_le_bytes([word[0], word[1]]);
                    }
                }
            }
            sbaec::INGRESS | sbaec::EGRESS => {
                let flag = self.sbaec_flags[usize::from(req.opcode == sbaec::EGRESS)];
                if flag & sbaec::FLAG_BOTH_BANDS == 0 {
                    return answer.map(|mut r| {
                        r.len = r.len.min(2 * usize::from(req.arg1));
                        r
                    });
                }
            }
            _ => {}
        }
        answer
    }
}

impl Transport for MockTransport {
    fn info(&mut self) -> Result<Info> {
        Ok(Info {
            abi_version: abi::ABI_VERSION,
            family: self.family.to_abi(),
            state: self.state,
            num_channels: match self.family {
                Family::Old => 16,
                Family::New => 32,
                Family::Polycom => 64,
            },
            max_body: 4096,
            jobs: self.count,
            ..Info::default()
        })
    }

    fn job(&mut self, req: &Request<'_>, reply: &mut [u8]) -> Result<Reply> {
        self.online()?;
        // the driver encodes no other header of this family
        if self.family == Family::Polycom && req.client != abi::CLIENT_PVE {
            return Err(Error::Invalid);
        }
        if let Some(log) = &mut self.log {
            log.push(Frame::of_job(req));
        }
        self.count = self.count.wrapping_add(1);
        if self.keep != 0 && self.jobs.len() >= self.keep {
            self.jobs.remove(0);
        }
        self.jobs.push(Recorded {
            channel: req.channel,
            client: req.client,
            instance: req.instance,
            opcode: req.opcode,
            codec: req.codec,
            arg1: req.arg1,
            arg2: req.arg2,
            body: req.body.to_vec(),
        });
        let answer = match &mut self.handler {
            Some(h) => h(req, reply),
            None => Self::default_answer(self.family, req, reply),
        };
        self.sbaec_model(req, answer)
    }

    fn raw_job(&mut self, req: &RawRequest<'_>, reply: &mut [u8]) -> Result<usize> {
        self.online()?;
        if req.frame.is_empty() || !req.frame.len().is_multiple_of(2) {
            return Err(Error::Invalid);
        }
        if let Some(log) = &mut self.log {
            log.push(Frame {
                client: req.client,
                channel: req.channel,
                words: bytes_to_words(req.frame).collect(),
            });
        }
        self.count = self.count.wrapping_add(1);
        match &mut self.raw_handler {
            Some(h) => h(req, reply),
            None => Self::default_raw_answer(req, reply),
        }
    }
}

impl MockTransport {
    fn online(&self) -> Result<()> {
        match self.state {
            abi::STATE_ONLINE => Ok(()),
            abi::STATE_FAILED => Err(Error::Failed),
            _ => Err(Error::NotStarted),
        }
    }
}
