//! Driver for the Infineon VINETIC-2ATA (PEB 3342 V2.2) with the open DSP
//! firmware of `dsp/vinetic`: download, line feed, hook, ringing with
//! caller ID, tones, DTMF, fax tone detection, local playback, RTP
//! packets of the coder channels, and the fax data pump for T.38.
//!
//! The off-hook warning, a recording and tones, is made in software and
//! streamed to the line's decoder as local playback.
//!
//! [`Bank`] implements [`opendeskphone_fxs::Fxs`] for one or more chips
//! of two lines each.  A second media leg per line
//! ([`opendeskphone_fxs::LineMedia::start_leg`] with leg 1) runs on its own
//! coder channel and is mixed with the line and the first leg, for
//! three-way calls.

#![no_std]
#![allow(async_fn_in_trait)]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod bank;
mod bbd;
mod chip;
mod cid;
mod fax;
mod hook;
mod image;
mod regs;
mod tone;

use core::cell::RefCell;

use embassy_futures::yield_now;
use embassy_sync::blocking_mutex::Mutex as BlockingMutex;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Instant, Timer};
use heapless::Vec;
use opendeskphone_fxs::{
    CallerId, Codec, Coin, FaxSignal, FxsError, FxsEvent, Line, MediaConfig, MediaMode, Tone,
};

pub use bank::Bank;
use bbd::Bbd;
use chip::Chip;
use hook::{Hook, HookEvent};
use image::{HostCrc, Ram};
use opendeskphone_tones::synth::ToneGen;
use opendeskphone_tones::{Part, Program, ToneSet, off_hook_warning, program};
use regs::*;

/// Byte access to one chip's host port (offsets 0x00..=0x1F); the board
/// implements this.
pub trait VineticPort {
    fn read8(&mut self, offset: u8) -> u8;
    fn write8(&mut self, offset: u8, value: u8);
}

/// The reset and interrupt lines that every chip of a [`Bank`] shares;
/// the board implements this.
pub trait VineticPins {
    fn set_reset(&mut self, asserted: bool);
    /// Resolves when the interrupt line is asserted; level-triggered.
    async fn wait_irq(&mut self);
}

/// The DSP firmware: `pram.bin` and `dram.bin` of `dsp/vinetic`.
#[derive(Clone, Copy)]
pub struct Firmware<'a> {
    pub pram: &'a [u8],
    pub dram: &'a [u8],
}

/// The words of `ECMD_VERS` that the running firmware returns.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Version(pub [u16; 2]);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// REVISION after reset: not a VINETIC-2CPE V2.2.
    Revision(u16),
    /// A malformed firmware image.
    Image,
    /// A malformed BBD file.
    Bbd,
    /// The chip's CRC of a downloaded image differs from the image's.
    Crc {
        ram: ImageKind,
        chip: u16,
        host: u16,
    },
    /// The chip did not take a command or answer in time.
    Timeout,
    /// A read command's answer has another header.
    Answer,
    /// The firmware flagged a command error during initialization.
    Command,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Error::Revision(r) if r & 0xFF == REVISION_V21 => {
                write!(f, "VINETIC V2.1 is not supported")
            }
            Error::Revision(r) => write!(f, "unknown VINETIC, REVISION {r:#06x}"),
            Error::Image => write!(f, "malformed firmware image"),
            Error::Bbd => write!(f, "malformed BBD file"),
            Error::Crc { ram, chip, host } => {
                write!(f, "{ram:?} CRC {chip:#06x}, expected {host:#06x}")
            }
            Error::Timeout => write!(f, "command timed out"),
            Error::Answer => write!(f, "unexpected command answer"),
            Error::Command => write!(f, "command error during initialization"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImageKind {
    Pram,
    Dram,
}

/// The FSK caller ID standard of on-hook and off-hook caller ID.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CallerIdStandard {
    /// Bell 202 (GR-30-CORE), after the first ring.
    #[default]
    Bell202,
    /// ETSI EN 300 659 with V.23 FSK, after the first ring.
    EtsiV23,
}

/// Lines per chip.
pub const LINES: u8 = 2;
const LEGS: usize = 2;
const CODER_CHANNELS: usize = LINES as usize * LEGS;
/// The largest packet of the packet mailbox: 253 data words.
pub const MAX_PACKET: usize = 506;
const RX_DEPTH: usize = 4;
/// Demodulated data comes every 10 ms.
const FAX_DEPTH: usize = 16;
const COIN_DEPTH: usize = 4;
const TICK: Duration = Duration::from_millis(5);
const RING_ON: Duration = Duration::from_millis(2000);
const RING_OFF: Duration = Duration::from_millis(4000);
/// From the end of the first ring to the start of the caller ID.
const CID_DELAY: Duration = Duration::from_millis(500);
/// Off-hook caller ID: the wait for the telephone's acknowledgement, and
/// the gap from the acknowledgement to the FSK.
const CAS_ACK_WAIT: Duration = Duration::from_millis(160);
const CAS_ACK_GAP: Duration = Duration::from_millis(80);
/// From the start of one call waiting alert to the next.
const CW_REPEAT: Duration = Duration::from_secs(10);
const PLAY_SSRC: u32 = 0x0D5B_0001;
const PLAY_FRAME: usize = 160;
type PlayPacket = Vec<u8, { 12 + PLAY_FRAME }>;
/// G.729's static payload type (RFC 3551), and its bytes per packet: two
/// frames.
const G729_PT: u8 = 18;
const G729_PACKET: usize = 20;
/// Local playback runs this many packets ahead of the play-out.
const PLAY_LEAD: u32 = 2;
/// The SIG_CH_RTP bit that keeps voice packets back during an event.
const SIG_RTP_VBLOCK: u16 = 0x8000;
/// Tone generator, CID, and event adders: 1 adds to the voice, 2 replaces
/// it.
const ADD_VOICE: u16 = 1;
const ADD_REPLACE: u16 = 2;

type Packet = Vec<u8, MAX_PACKET>;
type Raw = NoopRawMutex;
type Events = Channel<Raw, FxsEvent, { bank::EVENT_DEPTH }>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CidStage {
    /// The sender runs and asks for data.
    Sending,
    /// All data went out; the sender stops by itself.
    Draining,
}

struct CidTx {
    msg: cid::Message,
    /// Off-hook caller ID, which mutes the far end.
    off_hook: bool,
    /// Words sent.
    pos: usize,
    stage: CidStage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CwStage {
    Sas,
    Cas,
    /// The wait for the telephone's acknowledgement of the CAS.
    AwaitAck,
    /// From the acknowledgement to the FSK.
    Gap,
    /// Between alerts.
    Idle,
}

/// The alerts of a waiting call: an SAS every [`CW_REPEAT`], the first one
/// followed by off-hook caller ID when `msg` is set.
struct CallWaiting {
    stage: CwStage,
    until: Instant,
    /// The start of the next SAS.
    next: Instant,
    msg: Option<cid::Message>,
}

impl CallWaiting {
    fn idle(&mut self) {
        self.stage = CwStage::Idle;
        self.until = self.next;
    }
}

struct Ring {
    on: bool,
    until: Instant,
    /// Caller ID for the first pause.
    cid: Option<cid::Message>,
    cid_at: Option<Instant>,
}

/// The off-hook warning, made in software, a packet each [`PLAY_FRAME`]
/// samples.
struct Synth {
    parts: [Part; 3],
    part: usize,
    /// The tone of a [`Part::Tone`], and its packets left.
    tone: Option<(ToneGen, u32)>,
    /// Bytes played of a [`Part::Recording`].
    played: usize,
    start: Instant,
    sent: u32,
}

impl Synth {
    fn new(set: ToneSet) -> Self {
        let mut s = Synth {
            parts: off_hook_warning(set),
            part: 0,
            tone: None,
            played: 0,
            start: Instant::now(),
            sent: 0,
        };
        s.enter();
        s
    }

    fn enter(&mut self) {
        self.played = 0;
        self.tone = match self.parts[self.part] {
            Part::Tone(p, secs) => Some((ToneGen::new(*p), u32::from(secs) * 50)),
            Part::Recording(_) => None,
        };
    }

    fn due(&self) -> Instant {
        self.start + Duration::from_millis(20 * u64::from(self.sent.saturating_sub(PLAY_LEAD)))
    }

    fn packet(&mut self) -> PlayPacket {
        let (packet, done) = match (&mut self.tone, self.parts[self.part]) {
            (Some((tone, left)), _) => {
                let mut pcm = [0i16; PLAY_FRAME];
                tone.mix_into(&mut pcm);
                *left -= 1;
                let ulaw = pcm.map(nanoaudio_g711::encode_mu_law);
                (play_packet(self.sent, &ulaw), *left == 0)
            }
            (None, Part::Recording(clip)) => {
                let end = clip.len().min(self.played + G729_PACKET);
                let mut packet = rtp_header(self.sent, G729_PT);
                let _ = packet.extend_from_slice(&clip[self.played..end]);
                self.played = end;
                (packet, end == clip.len())
            }
            (None, Part::Tone(..)) => unreachable!(),
        };
        if done {
            self.part = (self.part + 1) % self.parts.len();
            self.enter();
        }
        self.sent = self.sent.wrapping_add(1);
        packet
    }
}

/// Packet `k` of local playback: up to [`PLAY_FRAME`] bytes of PCMU,
/// padded with silence.
fn play_packet(k: u32, ulaw: &[u8]) -> PlayPacket {
    let mut packet = rtp_header(k, 0);
    let _ = packet.extend_from_slice(ulaw);
    let _ = packet.resize(12 + PLAY_FRAME, 0xFF);
    packet
}

fn rtp_header(k: u32, pt: u8) -> PlayPacket {
    let mut h = [0; 12];
    h[0] = 0x80;
    h[1] = pt | if k == 0 { 0x80 } else { 0 };
    h[2..4].copy_from_slice(&(k as u16).to_be_bytes());
    h[4..8].copy_from_slice(&k.wrapping_mul(PLAY_FRAME as u32).to_be_bytes());
    h[8..12].copy_from_slice(&PLAY_SSRC.to_be_bytes());
    Vec::from_slice(&h).unwrap()
}

struct LineState {
    hook: Hook,
    ring: Option<Ring>,
    cid: Option<CidTx>,
    cw: Option<CallWaiting>,
    media: [Option<MediaConfig>; LEGS],
    /// The legs do not hear the line; see [`far_end_muted`].
    muted: bool,
    playing: bool,
    synth: Option<Synth>,
    /// The last tone index of the detectors on the line's and the
    /// network's signal.
    mftd: [u8; 2],
    /// The fax pump has the line, without its tone detectors and echo
    /// canceller.
    fax_active: bool,
    fax: Option<fax::Pump>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Health {
    /// Not started, or starting.
    Down,
    /// The chip runs the firmware, and the service loop serves the chip.
    Up,
    /// The last start failed; the chip takes no commands.
    Faulted,
}

struct State {
    health: Health,
    lines: [LineState; LINES as usize],
    standard: CallerIdStandard,
    tone_set: ToneSet,
    leds: u16,
    leds_written: u16,
    errors: u32,
}

/// One VINETIC-2ATA and its two lines, which are the ports from `base`.
struct Vinetic<P: VineticPort> {
    base: u8,
    chip: Mutex<Raw, Chip<P>>,
    state: BlockingMutex<Raw, RefCell<State>>,
    rx: [Channel<Raw, Packet, RX_DEPTH>; CODER_CHANNELS],
    fax: [Channel<Raw, fax::FaxMsg, FAX_DEPTH>; LINES as usize],
    coins: [Channel<Raw, Coin, COIN_DEPTH>; LINES as usize],
}

fn line_state(now: Instant) -> LineState {
    LineState {
        hook: Hook::new(false, now),
        ring: None,
        cid: None,
        cw: None,
        media: [None; LEGS],
        muted: false,
        playing: false,
        synth: None,
        mftd: [0; 2],
        fax_active: false,
        fax: None,
    }
}

/// During each call waiting alert, through the end of the FSK of off-hook
/// caller ID, the far end hears neither the line nor the telephone's
/// acknowledgement (GR-575).  The alert tones reach the line only, but
/// their echo from the line's hybrid would reach the far end.
fn far_end_muted(line: &LineState) -> bool {
    line.cw.as_ref().is_some_and(|c| c.stage != CwStage::Idle)
        || line.cid.as_ref().is_some_and(|t| t.off_hook)
}

fn check_line(line: Line) -> Result<u16, FxsError> {
    if line.0 < LINES {
        Ok(u16::from(line.0))
    } else {
        Err(FxsError)
    }
}

fn coder_channel(line: u16, leg: u8) -> u16 {
    line + u16::from(LINES) * u16::from(leg)
}

impl From<Error> for FxsError {
    fn from(_: Error) -> FxsError {
        FxsError
    }
}

impl<P: VineticPort> Vinetic<P> {
    fn new(port: P, base: u8) -> Self {
        let now = Instant::now();
        Vinetic {
            base,
            chip: Mutex::new(Chip::new(port)),
            state: BlockingMutex::new(RefCell::new(State {
                health: Health::Down,
                lines: [line_state(now), line_state(now)],
                standard: CallerIdStandard::default(),
                tone_set: ToneSet::default(),
                leds: 0,
                leds_written: 0,
                errors: 0,
            })),
            rx: [const { Channel::new() }; CODER_CHANNELS],
            fax: [const { Channel::new() }; LINES as usize],
            coins: [const { Channel::new() }; LINES as usize],
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        self.state.lock(|s| f(&mut s.borrow_mut()))
    }

    fn health(&self) -> Health {
        self.with(|s| s.health)
    }

    fn set_health(&self, health: Health) {
        self.with(|s| s.health = health);
    }

    /// The chip, unless the last start failed.
    async fn lock(&self) -> Result<embassy_sync::mutex::MutexGuard<'_, Raw, Chip<P>>, FxsError> {
        let chip = self.chip.lock().await;
        if self.health() == Health::Faulted {
            return Err(FxsError);
        }
        Ok(chip)
    }

    fn port(&self, n: u16) -> Line {
        Line(self.base + n as u8)
    }

    fn set_caller_id_standard(&self, standard: CallerIdStandard) {
        self.with(|s| s.standard = standard);
    }

    fn set_tone_set(&self, set: ToneSet) {
        self.with(|s| s.tone_set = set);
    }

    fn command_errors(&self) -> u32 {
        self.with(|s| s.errors)
    }

    async fn line_status(&self, line: Line) -> Result<(u16, u16), FxsError> {
        let n = check_line(line)?;
        let mut chip = self.lock().await?;
        let mut opmod = [0];
        chip.sop_read(n, SOP_OPMOD, &mut opmod)?;
        Ok((opmod[0], chip.r16(LINE_STAT + 2 * n as u8)))
    }

    /// Checks the chip after the reset, downloads `fw`, writes the line
    /// coefficients of `bbd`, and brings both lines up in standby.
    async fn start(
        &self,
        chip: &mut Chip<P>,
        fw: Firmware<'_>,
        bbd: &Bbd<'_>,
    ) -> Result<Version, Error> {
        let revision = chip.r16(REVISION);
        if revision != REVISION_V22 {
            return Err(Error::Revision(revision));
        }

        set_inbox(chip, true)?;
        let ctrl = chip.r16(GLB_CTRL);
        chip.w16(
            GLB_CTRL,
            ctrl & !GLB_CTRL_HBOOT | GLB_CTRL_RST | GLB_CTRL_ED | 3,
        );
        download(chip, Ram::Pram, fw.pram).await?;
        download(chip, Ram::Dram, fw.dram).await?;
        chip.poll(BOX_CLEN, Duration::from_millis(100), |v| {
            v >> 8 == INBOX_BIG
        })?;
        Timer::after_millis(1).await;
        set_inbox(chip, false)?;
        Timer::after_millis(1).await;
        chip.cmd(&[CMD1_EOP, ECMD_DWLD_END])?;
        let end = Instant::now() + Duration::from_secs(1);
        while chip.r16(STAT) & STAT_DL_RDY == 0 {
            if Instant::now() >= end {
                return Err(Error::Timeout);
            }
            Timer::after_millis(1).await;
        }
        Timer::after_millis(30).await;
        let mut version = [0; 2];
        chip.eop_read(0, ECMD_VERS, &mut version)?;

        write_bbd(chip, bbd)?;
        bring_up(chip)?;
        if chip.r16(ERR) & ERR_CMD != 0 {
            return Err(Error::Command);
        }
        let now = Instant::now();
        self.with(|s| {
            for (n, line) in s.lines.iter_mut().enumerate() {
                *line = line_state(now);
                let off = line_off_hook(chip, n as u16);
                line.hook = Hook::new(off, now);
            }
            s.leds_written = 0;
            s.health = Health::Up;
        });
        Ok(Version(version))
    }

    fn deadline(&self) -> Instant {
        let mut at = Instant::now() + TICK;
        self.with(|s| {
            for line in &s.lines {
                let times = [
                    line.hook.deadline(),
                    line.ring.as_ref().map(|r| r.until),
                    line.ring.as_ref().and_then(|r| r.cid_at),
                    line.cw.as_ref().map(|c| c.until),
                    line.synth.as_ref().map(Synth::due),
                ];
                for t in times.into_iter().flatten() {
                    at = at.min(t);
                }
            }
        });
        at
    }

    fn event(&self, events: &Events, event: FxsEvent) {
        if events.try_send(event).is_err() {
            log::warn!("vinetic: event queue full, dropped {event:?}");
        }
    }

    /// Serves the chip's interrupts, the packet outbox, and the timers;
    /// returns whether the chip had an interrupt pending.
    fn service(&self, chip: &mut Chip<P>, events: &Events) -> bool {
        let mut pending = false;
        for _ in 0..4 {
            let stat = chip.r16(STAT_INT);
            if stat == 0 {
                break;
            }
            pending = true;
            if stat & STAT_INT_ERR != 0 {
                self.serve_errors(chip);
            }
            if stat & STAT_INT_CH != 0 {
                self.serve_channels(chip, events);
            }
        }
        self.drain_outbox(chip);
        self.fax_poll(chip, Instant::now());
        self.timers(chip, events);
        self.synth_packets(chip);
        let leds = self.with(|s| (s.leds != s.leds_written).then_some(s.leds));
        if let Some(leds) = leds {
            chip.w16(IO_OUT, leds);
            self.with(|s| s.leds_written = leds);
        }
        pending
    }

    fn serve_errors(&self, chip: &mut Chip<P>) {
        let err = chip.r16(ERR_INT);
        if err & ERR_CMD != 0 {
            self.with(|s| s.errors += 1);
            log::warn!("vinetic: command error");
            if chip.ack_cmd_error().is_err() {
                log::error!("vinetic: command error acknowledge timed out");
            }
        }
        if err & (ERR_HW | ERR_WD_FAIL | ERR_MIPS_OL | ERR_VI_OV | ERR_CI_OV) != 0 {
            log::error!("vinetic: ERR_INT {err:#06x}");
        }
        chip.w16(ERR_INT, err);
    }

    fn serve_channels(&self, chip: &mut Chip<P>, events: &Events) {
        let chan = chip.r16(STAT_CHAN);
        let now = Instant::now();
        for n in 0..u16::from(LINES) {
            if chan >> 8 & (1 << n) == 0 {
                continue;
            }
            let int = chip.r16(LINE_INT + 2 * n as u8);
            let off = line_off_hook(chip, n);
            if int & LINE_OTEMP != 0 {
                log::error!("vinetic: line {n} over temperature, powered down");
                let _ = chip.sop(n, SOP_OPMOD, &[0]);
                self.event(events, FxsEvent::Fault(self.port(n)));
            }
            let ringing = self.with(|s| {
                let line = &mut s.lines[usize::from(n)];
                line.hook.raw(off, now);
                off && line.ring.take().is_some()
            });
            if ringing {
                // Ring trip: the DC control switched to active itself.
                let _ = stop_cid_sender(chip, n);
                self.with(|s| s.lines[usize::from(n)].cid = None);
            }
        }
        for n in 0..CODER_CHANNELS as u16 {
            if chan & (1 << n) == 0 {
                continue;
            }
            let reg = |r: u8| r + 4 * n as u8;
            let int1 = chip.r16(reg(EDSP_INT1));
            let int2 = chip.r16(reg(EDSP_INT2));
            let stat1 = chip.r16(reg(EDSP_STAT1));
            let stat2 = chip.r16(reg(EDSP_STAT2));
            if n >= u16::from(LINES) {
                continue;
            }
            if int1 & STAT1_DTMFR_DT != 0 && stat1 & STAT1_DTMFR_DT != 0 {
                self.digit(events, n, (stat1 >> 10 & 0xF) as u8, now);
            }
            if int1 & (STAT1_CIS_REQ | STAT1_CIS_BUF | STAT1_CIS_ACT) != 0 {
                self.serve_cid(chip, n, int1, stat1);
            }
            if int2 & (STAT2_MFTD1 | STAT2_MFTD2) != 0 {
                let up = (stat2 & STAT2_MFTD1) >> 8;
                let down = (stat2 >> 13 & 7) << 2 | stat2 >> 2 & 3;
                for (dir, index) in [up, down].into_iter().enumerate() {
                    self.tone_index(events, n, dir, index as u8);
                }
            }
        }
    }

    fn digit(&self, events: &Events, n: u16, code: u8, now: Instant) {
        const A: u8 = 12;
        const D: u8 = 15;
        let ack = self.with(|s| {
            let line = &mut s.lines[usize::from(n)];
            match &mut line.cw {
                Some(c) if c.stage == CwStage::AwaitAck && (code == A || code == D) => {
                    c.stage = CwStage::Gap;
                    c.until = now + CAS_ACK_GAP;
                    true
                }
                _ => false,
            }
        });
        if !ack {
            self.event(events, FxsEvent::Digit(self.port(n), code));
        }
    }

    fn tone_index(&self, events: &Events, n: u16, dir: usize, index: u8) {
        let signal = |i: u8| match i {
            2 => Some(FaxSignal::V21Preamble),
            4..=11 => Some(FaxSignal::Ced),
            16 => Some(FaxSignal::Cng),
            _ => None,
        };
        let coin = |i: u8| match i {
            0x1B => Some(Coin::Nickel),
            0x1C => Some(Coin::Dime),
            0x1D => Some(Coin::Quarter),
            _ => None,
        };
        let last = self.with(|s| core::mem::replace(&mut s.lines[usize::from(n)].mftd[dir], index));
        if let Some(sig) = signal(index)
            && signal(last) != Some(sig)
        {
            self.event(events, FxsEvent::Fax(self.port(n), sig));
        }
        if dir == 0
            && last != index
            && let Some(c) = coin(index)
            && self.coins[usize::from(n)].try_send(c).is_err()
        {
            log::warn!("vinetic: line {n} coin {c:?} dropped");
        }
    }

    async fn coin(&self, line: Line) -> Coin {
        self.coins[usize::from(line.0.min(LINES - 1))]
            .receive()
            .await
    }

    fn serve_cid(&self, chip: &mut Chip<P>, n: u16, int1: u16, stat1: u16) {
        let mut stop = false;
        let mut done = false;
        let mut chunk: Vec<u16, { CID_CHUNK + 1 }> = Vec::new();
        self.with(|s| {
            let line = &mut s.lines[usize::from(n)];
            let Some(tx) = line.cid.as_mut() else {
                return;
            };
            if int1 & STAT1_CIS_BUF != 0 && stat1 & STAT1_CIS_BUF != 0 {
                log::warn!("vinetic: line {n} caller ID underrun");
                stop = true;
                return;
            }
            if int1 & STAT1_CIS_ACT != 0 && stat1 & STAT1_CIS_ACT == 0 {
                log::debug!("vinetic: line {n} caller ID sent");
                done = true;
                return;
            }
            if int1 & STAT1_CIS_REQ != 0 && tx.stage == CidStage::Sending {
                let words = tx.msg.len().div_ceil(2);
                let take = (words - tx.pos).min(CID_CHUNK);
                let last = tx.pos + take == words;
                let _ = chunk.push(u16::from(last && tx.msg.len() % 2 == 1));
                for i in tx.pos..tx.pos + take {
                    let hi = tx.msg[2 * i];
                    let lo = tx.msg.get(2 * i + 1).copied().unwrap_or(0);
                    let _ = chunk.push(u16::from(hi) << 8 | u16::from(lo));
                }
                tx.pos += take;
                if last {
                    tx.stage = CidStage::Draining;
                }
            }
        });
        if !chunk.is_empty() {
            let (draining, off_hook) = self.with(|s| {
                s.lines[usize::from(n)]
                    .cid
                    .as_ref()
                    .map_or((false, false), |t| {
                        (t.stage == CidStage::Draining, t.off_hook)
                    })
            });
            let _ = chip.eop(n, ECMD_CID_DATA, &chunk);
            if draining {
                // Auto deactivation: the sender stops once the data is out.
                let word = cid_send_word(n, false, self.with(|s| s.standard), true, off_hook);
                let _ = chip.eop(n, ECMD_CID_SEND, &[word]);
            }
        }
        if stop || done {
            if stop {
                let _ = stop_cid_sender(chip, n);
            }
            self.with(|s| s.lines[usize::from(n)].cid = None);
            self.sync_mute(chip, n);
        }
    }

    fn drain_outbox(&self, chip: &mut Chip<P>) {
        let mut buf = [0u8; MAX_PACKET];
        for _ in 0..32 {
            match chip.packet_read(&mut buf) {
                Ok(Some((cmd1, len))) => {
                    let ch = usize::from(cmd1 & CMD1_CH);
                    let kind = cmd1 & CMD1_KIND;
                    if (kind == CMD1_FRD || kind == CMD1_FRS) && ch < usize::from(LINES) {
                        self.fax_packet(chip, ch as u16, kind, &buf[..len]);
                        continue;
                    }
                    if len == 0 || ch >= CODER_CHANNELS || !(kind == CMD1_VOP || kind == CMD1_EVT) {
                        continue;
                    }
                    let packet = Packet::from_slice(&buf[..len]).unwrap_or_default();
                    if self.rx[ch].try_send(packet).is_err() {
                        // The reader fell behind; the newest packet goes.
                    }
                }
                Ok(None) => return,
                Err(_) => {
                    log::warn!("vinetic: packet outbox read timed out");
                    return;
                }
            }
        }
    }

    /// Sends each synthesized tone's packets that are due.
    fn synth_packets(&self, chip: &mut Chip<P>) {
        const WORDS: u16 = 2 + (12 + PLAY_FRAME as u16) / 2;
        let now = Instant::now();
        for n in 0..u16::from(LINES) {
            let i = usize::from(n);
            // A stalled executor catches up a few packets at a time.
            for _ in 0..4 {
                let due = self.with(|s| s.lines[i].synth.as_ref().is_some_and(|t| t.due() <= now));
                if !due || chip.packet_room() < WORDS {
                    break;
                }
                let Some(packet) = self.with(|s| s.lines[i].synth.as_mut().map(Synth::packet))
                else {
                    break;
                };
                chip.packet_write(CMD1_VOP, n, &packet);
            }
        }
    }

    /// Plays the off-hook warning on line `n`, in place of a tone that
    /// plays there.
    fn start_synth(&self, chip: &mut Chip<P>, n: u16, set: ToneSet) -> Result<(), FxsError> {
        let busy = self.with(|s| {
            let l = &s.lines[usize::from(n)];
            l.playing || l.media[0].is_some()
        });
        if busy {
            return Err(FxsError);
        }
        utg(chip, n, None, 0)?;
        start_decoder(chip, n)?;
        self.with(|s| s.lines[usize::from(n)].synth = Some(Synth::new(set)));
        Ok(())
    }

    fn stop_synth(&self, chip: &mut Chip<P>, n: u16) -> Result<(), Error> {
        if self
            .with(|s| s.lines[usize::from(n)].synth.take())
            .is_none()
        {
            return Ok(());
        }
        self.rx[usize::from(n)].clear();
        stop_decoder(chip, n)
    }

    fn timers(&self, chip: &mut Chip<P>, events: &Events) {
        let now = Instant::now();
        for n in 0..u16::from(LINES) {
            let i = usize::from(n);
            let line = self.port(n);
            let hook = self.with(|s| s.lines[i].hook.poll(now));
            match hook {
                Some(HookEvent::OffHook) => {
                    let ringing = self.with(|s| s.lines[i].ring.take().is_some());
                    if ringing {
                        let _ = stop_cid_sender(chip, n);
                        self.with(|s| s.lines[i].cid = None);
                        let _ = chip.sop(n, SOP_OPMOD, &[2]);
                    }
                    self.event(events, FxsEvent::OffHook(line));
                }
                Some(HookEvent::OnHook) => {
                    let _ = chip.sop(n, SOP_OPMOD, &[1]);
                    self.event(events, FxsEvent::OnHook(line));
                }
                Some(HookEvent::Flash) => self.event(events, FxsEvent::Flash(line)),
                Some(HookEvent::Digit(d)) => self.event(events, FxsEvent::Digit(line, d)),
                None => {}
            }
            self.ring_timer(chip, n, now);
            self.cw_timer(chip, n, now);
        }
    }

    fn ring_timer(&self, chip: &mut Chip<P>, n: u16, now: Instant) {
        let i = usize::from(n);
        enum Act {
            Burst,
            Pause,
            Cid(cid::Message),
        }
        let act = self.with(|s| {
            let ring = s.lines[i].ring.as_mut()?;
            if let Some(at) = ring.cid_at
                && now >= at
            {
                ring.cid_at = None;
                return ring.cid.take().map(Act::Cid);
            }
            if now < ring.until {
                return None;
            }
            ring.on = !ring.on;
            ring.until = now + if ring.on { RING_ON } else { RING_OFF };
            if ring.on {
                ring.cid = None;
                Some(Act::Burst)
            } else {
                if ring.cid.is_some() {
                    ring.cid_at = Some(now + CID_DELAY);
                }
                Some(Act::Pause)
            }
        });
        match act {
            Some(Act::Burst) => {
                let _ = set_feed(chip, n, Feed::Ring);
            }
            Some(Act::Pause) => {
                let _ = set_feed(chip, n, Feed::RingPause);
            }
            Some(Act::Cid(msg)) => {
                if self.start_cid(chip, n, msg, false).is_err() {
                    log::warn!("vinetic: line {n} caller ID start failed");
                }
            }
            None => {}
        }
    }

    fn cw_timer(&self, chip: &mut Chip<P>, n: u16, now: Instant) {
        let i = usize::from(n);
        enum Act {
            Tone(&'static Program),
            Stop,
            Fsk(cid::Message),
        }
        let act = self.with(|s| {
            let c = s.lines[i].cw.as_mut().filter(|c| now >= c.until)?;
            match c.stage {
                CwStage::Idle => {
                    c.stage = CwStage::Sas;
                    c.next = c.until + CW_REPEAT;
                    c.until = now + Duration::from_millis(tone::SAS_MS.into());
                    Some(Act::Tone(&tone::SAS))
                }
                CwStage::Sas if c.msg.is_some() => {
                    c.stage = CwStage::Cas;
                    c.until = now + Duration::from_millis(tone::CAS_MS.into());
                    Some(Act::Tone(&tone::CAS))
                }
                CwStage::Sas => {
                    c.idle();
                    Some(Act::Stop)
                }
                CwStage::Cas => {
                    c.stage = CwStage::AwaitAck;
                    c.until = now + CAS_ACK_WAIT;
                    Some(Act::Stop)
                }
                CwStage::AwaitAck => {
                    log::info!("vinetic: line {n} no caller ID acknowledgement");
                    c.msg = None;
                    c.idle();
                    None
                }
                CwStage::Gap => {
                    let msg = c.msg.take();
                    c.idle();
                    msg.map(Act::Fsk)
                }
            }
        });
        // The far end loses the line before an alert sounds, and gets the
        // line back after the alert stops.
        if self.with(|s| far_end_muted(&s.lines[i])) {
            self.sync_mute(chip, n);
        }
        match act {
            Some(Act::Tone(program)) => {
                let _ = utg(chip, n, Some(program), ADD_REPLACE);
            }
            Some(Act::Stop) => {
                let _ = utg(chip, n, None, 0);
            }
            Some(Act::Fsk(msg)) => {
                if self.start_cid(chip, n, msg, true).is_err() {
                    log::warn!("vinetic: line {n} off-hook caller ID start failed");
                }
            }
            None => {}
        }
        self.sync_mute(chip, n);
    }

    /// Starts the alerts of a waiting call; see [`CallWaiting`].
    fn call_waiting(&self, chip: &mut Chip<P>, n: u16, msg: Option<cid::Message>) {
        let now = Instant::now();
        self.with(|s| {
            s.lines[usize::from(n)].cw = Some(CallWaiting {
                stage: CwStage::Idle,
                until: now,
                next: now,
                msg,
            })
        });
        self.cw_timer(chip, n, now);
    }

    /// Cuts or restores the line's signal to the legs and the DTMF events
    /// to the far end, after a change of [`far_end_muted`].
    fn sync_mute(&self, chip: &mut Chip<P>, n: u16) {
        let change = self.with(|s| {
            let l = &mut s.lines[usize::from(n)];
            let muted = far_end_muted(l);
            (muted != l.muted).then(|| {
                l.muted = muted;
                (muted, l.media)
            })
        });
        let Some((muted, media)) = change else {
            return;
        };
        let events = media[0].is_some_and(|cfg| cfg.telephone_event_pt.is_some());
        if dtmf_receiver(chip, n, events && !muted)
            .and_then(|()| route(chip, n, &media, muted))
            .is_err()
        {
            log::warn!("vinetic: line {n} mute change failed");
        }
    }

    fn start_cid(
        &self,
        chip: &mut Chip<P>,
        n: u16,
        msg: cid::Message,
        off_hook: bool,
    ) -> Result<(), Error> {
        // Level -14 dB; seizure and mark bits of GR-30-CORE and ETSI.
        const LEVEL: u16 = 0x25A5;
        let (seizure, mark) = if off_hook { (0, 80) } else { (300, 180) };
        log::debug!("vinetic: line {n} caller ID of {} bytes", msg.len());
        let words = msg.len().div_ceil(2) as u16;
        chip.eop(
            n,
            ECMD_CID_COEF,
            &[LEVEL, seizure, mark, words.min(CID_CHUNK as u16)],
        )?;
        let standard = self.with(|s| {
            s.lines[usize::from(n)].cid = Some(CidTx {
                msg,
                off_hook,
                pos: 0,
                stage: CidStage::Sending,
            });
            s.standard
        });
        chip.eop(
            n,
            ECMD_CID_SEND,
            &[cid_send_word(n, true, standard, false, off_hook)],
        )
    }

    async fn leg_start(&self, line: Line, leg: u8, cfg: MediaConfig) -> Result<(), FxsError> {
        let n = check_line(line)?;
        if usize::from(leg) >= LEGS {
            return Err(FxsError);
        }
        let mut chip = self.lock().await?;
        if self.with(|s| s.lines[usize::from(n)].playing) {
            return Err(FxsError);
        }
        set_howler(&mut chip, n, false)?;
        if leg == 0 {
            // The media takes the channel from a synthesized tone.
            self.with(|s| s.lines[usize::from(n)].synth = None);
        }
        let ch = coder_channel(n, leg);
        self.rx[usize::from(ch)].clear();
        configure_rtp(&mut chip, ch, &cfg)?;
        let (media, muted) = self.with(|s| {
            let l = &mut s.lines[usize::from(n)];
            l.media[usize::from(leg)] = Some(cfg);
            (l.media, l.muted)
        });
        if leg == 0 {
            self.coins[usize::from(n)].clear();
            configure_events(&mut chip, n, &cfg, muted)?;
        }
        route(&mut chip, n, &media, muted)?;
        Ok(())
    }

    async fn leg_stop(&self, line: Line, leg: u8) -> Result<(), FxsError> {
        let n = check_line(line)?;
        if usize::from(leg) >= LEGS {
            return Err(FxsError);
        }
        let mut chip = self.lock().await?;
        let (media, muted) = self.with(|s| {
            let l = &mut s.lines[usize::from(n)];
            l.media[usize::from(leg)] = None;
            (l.media, l.muted)
        });
        let ch = coder_channel(n, leg);
        chip.eop(ch, ECMD_COD_CH, &[ch << 8, 0, 0x6060, 0, 0])?;
        if leg == 0 {
            disable_events(&mut chip, n)?;
        }
        route(&mut chip, n, &media, muted)?;
        self.rx[usize::from(ch)].clear();
        Ok(())
    }

    async fn leg_send(&self, line: Line, leg: u8, packet: &[u8]) -> Result<(), FxsError> {
        let n = check_line(line)?;
        if packet.len() < 12 || packet.len() > MAX_PACKET || usize::from(leg) >= LEGS {
            return Err(FxsError);
        }
        let te = self.with(|s| {
            s.lines[usize::from(n)].media[usize::from(leg)].and_then(|m| m.telephone_event_pt)
        });
        let pt = packet[1] & 0x7F;
        let (kind, ch) = if leg == 0 && te == Some(pt) {
            (CMD1_EVT, n)
        } else {
            (CMD1_VOP, coder_channel(n, leg))
        };
        let words = 2 + packet.len().div_ceil(2) as u16;
        let end = Instant::now() + Duration::from_millis(40);
        loop {
            {
                let mut chip = self.lock().await?;
                if chip.packet_room() >= words {
                    chip.packet_write(kind, ch, packet);
                    return Ok(());
                }
            }
            if Instant::now() >= end {
                return Err(FxsError);
            }
            Timer::after_millis(1).await;
        }
    }

    /// Through the event generator of the line's signaling channel, which
    /// sends with leg 0's telephone-event payload type and counts whole 10 ms.
    async fn leg_event(&self, line: Line, leg: u8, event: u8, ms: u16) -> Result<(), FxsError> {
        let n = check_line(line)?;
        let mut chip = self.lock().await?;
        let ready = self.with(|s| {
            let l = &s.lines[usize::from(n)];
            leg == 0 && !l.muted && l.media[0].is_some_and(|m| m.telephone_event_pt.is_some())
        });
        if !ready {
            return Err(FxsError);
        }
        let units = ((ms + 5) / 10).clamp(1, 0xFF);
        chip.eop(n, ECMD_SIG_EV_GEN, &[EN | units, u16::from(event)])?;
        Ok(())
    }

    async fn leg_recv(&self, line: Line, leg: u8, buf: &mut [u8]) -> usize {
        let ch = coder_channel(u16::from(line.0.min(LINES - 1)), leg.min(LEGS as u8 - 1));
        let packet = self.rx[usize::from(ch)].receive().await;
        let len = packet.len().min(buf.len());
        buf[..len].copy_from_slice(&packet[..len]);
        len
    }
}

impl<P: VineticPort> Vinetic<P> {
    fn off_hook(&self, line: Line) -> bool {
        self.with(|s| {
            s.lines
                .get(usize::from(line.0))
                .is_some_and(|l| l.hook.off_hook())
        })
    }

    async fn set_tone(&self, line: Line, tone: Option<Tone>) -> Result<(), FxsError> {
        let n = check_line(line)?;
        let mut chip = self.lock().await?;
        self.stop_synth(&mut chip, n)?;
        let warning = tone == Some(Tone::OffHookWarning);
        if !warning {
            set_howler(&mut chip, n, false)?;
        }
        if tone == Some(Tone::CallWaiting) {
            self.call_waiting(&mut chip, n, None);
            return Ok(());
        }
        self.with(|s| s.lines[usize::from(n)].cw = None);
        let set = self.with(|s| s.tone_set);
        let r = match warning {
            true => self.start_synth(&mut chip, n, set),
            false => Ok(utg(&mut chip, n, tone.map(|t| program(set, t)), ADD_VOICE)?),
        };
        let r = r.and_then(|()| match warning {
            true => Ok(set_howler(&mut chip, n, true)?),
            false => Ok(()),
        });
        self.sync_mute(&mut chip, n);
        r
    }

    async fn set_ringing(
        &self,
        line: Line,
        on: bool,
        caller_id: Option<CallerId<'_>>,
    ) -> Result<(), FxsError> {
        let n = check_line(line)?;
        let mut chip = self.lock().await?;
        let i = usize::from(n);
        if !on {
            let was = self.with(|s| s.lines[i].ring.take().is_some());
            if was {
                stop_cid_sender(&mut chip, n)?;
                self.with(|s| s.lines[i].cid = None);
                if !self.with(|s| s.lines[i].hook.off_hook()) {
                    set_feed(&mut chip, n, Feed::Standby)?;
                }
            }
            return Ok(());
        }
        if self.with(|s| s.lines[i].hook.off_hook()) {
            return Err(FxsError);
        }
        set_feed(&mut chip, n, Feed::Ring)?;
        self.with(|s| {
            s.lines[i].ring = Some(Ring {
                on: true,
                until: Instant::now() + RING_ON,
                cid: caller_id.as_ref().map(cid::message),
                cid_at: None,
            })
        });
        Ok(())
    }

    async fn send_caller_id(&self, line: Line, caller_id: CallerId<'_>) -> Result<(), FxsError> {
        let n = check_line(line)?;
        let mut chip = self.lock().await?;
        set_howler(&mut chip, n, false)?;
        self.call_waiting(&mut chip, n, Some(cid::message(&caller_id)));
        Ok(())
    }

    async fn play(&self, line: Line, ulaw: &[u8]) -> Result<(), FxsError> {
        let n = check_line(line)?;
        {
            let mut chip = self.lock().await?;
            let busy = self.with(|s| {
                let l = &mut s.lines[usize::from(n)];
                let busy = l.playing || l.synth.is_some() || l.media.iter().any(Option::is_some);
                l.playing |= !busy;
                busy
            });
            if busy {
                return Err(FxsError);
            }
            if start_decoder(&mut chip, n).is_err() {
                self.with(|s| s.lines[usize::from(n)].playing = false);
                return Err(FxsError);
            }
        }
        let start = Instant::now();
        let mut result = Ok(());
        for (k, frame) in ulaw.chunks(PLAY_FRAME).enumerate() {
            let k = k as u32;
            Timer::at(start + Duration::from_millis(20 * u64::from(k.saturating_sub(PLAY_LEAD))))
                .await;
            if self
                .leg_send(line, 0, &play_packet(k, frame))
                .await
                .is_err()
            {
                result = Err(FxsError);
                break;
            }
        }
        let frames = ulaw.len().div_ceil(PLAY_FRAME) as u64;
        Timer::at(start + Duration::from_millis(20 * frames + 80)).await;
        if let Ok(mut chip) = self.lock().await {
            let _ = stop_decoder(&mut chip, n);
        }
        self.with(|s| s.lines[usize::from(n)].playing = false);
        self.rx[usize::from(n)].clear();
        result
    }

    async fn set_media_mode(&self, line: Line, mode: MediaMode) -> Result<(), FxsError> {
        let n = check_line(line)?;
        let cfg = self.with(|s| s.lines[usize::from(n)].media[0]);
        let Some(mut cfg) = cfg else {
            return Err(FxsError);
        };
        cfg.mode = mode;
        self.leg_start(line, 0, cfg).await
    }

    fn set_led(&self, line: Line, on: bool) {
        if line.0 >= LINES {
            return;
        }
        // GPIO1 lights PHONE1 and GPIO2 PHONE2.
        let bit = 2 << line.0;
        self.with(|s| {
            if on {
                s.leds |= bit;
            } else {
                s.leds &= !bit;
            }
        });
    }
}

fn line_off_hook<P: VineticPort>(chip: &mut Chip<P>, n: u16) -> bool {
    chip.r16(LINE_STAT + 2 * n as u8) & LINE_OFFHOOK != 0
}

fn set_inbox<P: VineticPort>(chip: &mut Chip<P>, big: bool) -> Result<(), Error> {
    let cfg = chip.r16(GLB_CFG);
    let (cfg, size) = if big {
        (cfg | GLB_CFG_FIFO_MD, INBOX_BIG)
    } else {
        (cfg & !GLB_CFG_FIFO_MD, INBOX_SMALL)
    };
    chip.w16(GLB_CFG, cfg);
    chip.poll(BOX_CLEN, Duration::from_millis(100), |v| v >> 8 == size)?;
    Ok(())
}

/// Downloads one image the way the reference driver does: the records in
/// chunks, and a CRC command over each record, the last of which covers
/// the whole image.
async fn download<P: VineticPort>(chip: &mut Chip<P>, ram: Ram, bytes: &[u8]) -> Result<(), Error> {
    const PRAM_CHUNK: usize = 252;
    const DRAM_CHUNK: usize = 253;
    let eop = CMD1_EOP | MEM_PAGE;
    let (crc_cmd, kind) = match ram {
        Ram::Pram => (ECMD_CRC_PRAM, ImageKind::Pram),
        Ram::Dram => (ECMD_CRC_DRAM, ImageKind::Dram),
    };
    chip.cmd(&[CMD1_EOP, crc_cmd])?;
    let mut host = HostCrc::new();
    let mut chip_crc = None;
    let mut records = image::records(bytes)?.peekable();
    while let Some(record) = records.next() {
        let next = records.peek().copied();
        let mut data: Vec<u16, DRAM_CHUNK> = Vec::new();
        let addr = record.addr;
        match ram {
            Ram::Pram => {
                if record.len() % 3 != 0 {
                    return Err(Error::Image);
                }
                chip.cmd_with(eop, ECMD_SET_PRAM_ADR, &[(addr >> 16) as u16, addr as u16])?;
                for start in (0..record.len()).step_by(PRAM_CHUNK) {
                    data.clear();
                    let end = (start + PRAM_CHUNK).min(record.len());
                    data.extend((start..end).map(|k| record.word(k)));
                    chip.cmd_with(eop, ECMD_PRAM, &data)?;
                    yield_now().await;
                }
            }
            Ram::Dram => {
                for start in (0..record.len()).step_by(DRAM_CHUNK) {
                    data.clear();
                    let end = (start + DRAM_CHUNK).min(record.len());
                    data.extend((start..end).map(|k| record.word(k)));
                    chip.cmd_with(eop, ECMD_SET_DRAM_ADR, &[(addr as usize + start) as u16])?;
                    chip.cmd_with(eop, ECMD_DRAM, &data)?;
                    yield_now().await;
                }
            }
        }
        chip.poll(BOX_CLEN, Duration::from_millis(200), |v| {
            v >> 8 == INBOX_BIG
        })?;
        let skip = image::crc_skip(ram, &record, next.as_ref());
        let Some(count) = record.len().checked_sub(skip).filter(|c| *c > 0) else {
            continue;
        };
        host.update(record.words().take(count));
        let range = match ram {
            Ram::Pram => {
                let stop = addr + (count as u32 / 3 - 1) * 2;
                [
                    (addr >> 16) as u16,
                    addr as u16,
                    (stop >> 16) as u16,
                    stop as u16,
                ]
            }
            Ram::Dram => {
                let stop = addr + count as u32 - 1;
                [addr as u16, stop as u16, 0, 0]
            }
        };
        let (set, len) = match ram {
            Ram::Pram => (ECMD_SET_PRAM_ADR, 4),
            Ram::Dram => (ECMD_SET_DRAM_ADR, 2),
        };
        chip.cmd_with(eop, set, &range[..len])?;
        let mut answer = [0];
        chip.read_cmd(eop, crc_cmd, &mut answer)?;
        chip_crc = Some(answer[0]);
    }
    let host = host.value();
    match chip_crc {
        Some(c) if c == host => Ok(()),
        c => Err(Error::Crc {
            ram: kind,
            chip: c.unwrap_or(0),
            host,
        }),
    }
}

/// Writes the blocks of `bbd` to both lines in the reference driver's
/// order: AC, CRAM, SLIC type, ring configuration, and DC thresholds.
fn write_bbd<P: VineticPort>(chip: &mut Chip<P>, bbd: &Bbd) -> Result<(), Error> {
    const AC_START: [usize; 2] = [0x1000, 0x2000];
    const PIECE: usize = 29;
    for block in bbd.tagged(bbd::TAG_AC) {
        for base in AC_START {
            let mut words = block.coefficients();
            let mut at = base + usize::from(block.offset());
            loop {
                let piece: Vec<u16, PIECE> = words.by_ref().take(PIECE).collect();
                if piece.is_empty() {
                    break;
                }
                chip.cmd_with(
                    CMD1_AOPW | (at >> 8) as u16,
                    (at as u16 & 0xFF) << 8,
                    &piece,
                )?;
                at += piece.len();
            }
        }
    }
    let mut cram = false;
    for block in bbd.tagged(bbd::TAG_CRAM) {
        cram = true;
        for ch in 0..u16::from(LINES) {
            let mut words = block.coefficients();
            let mut at = usize::from(block.offset());
            loop {
                let piece: Vec<u16, PIECE> = words.by_ref().take(PIECE).collect();
                if piece.is_empty() {
                    break;
                }
                let offset = u8::try_from(at).map_err(|_| Error::Bbd)?;
                chip.cmd_with(CMD1_COP | ch, u16::from(offset) << 8, &piece)?;
                at += piece.len();
            }
        }
    }
    if cram {
        let slic = bbd.slic().ok_or(Error::Bbd)?;
        for ch in 0..u16::from(LINES) {
            let mut word = [0];
            chip.sop_read(ch, SOP_BASIC_CONFIG, &mut word)?;
            chip.sop(
                ch,
                SOP_BASIC_CONFIG,
                &[bbd::basic_config_slic(word[0], slic)],
            )?;
        }
    }
    let ring = bbd.ring_cfg()?;
    // DC control versions 0x60 and 0x61 lack the DC offset word.
    let len = if matches!(chip.r16(REVISION) & 0xFF, 0x60 | 0x61) {
        9
    } else {
        10
    };
    for ch in 0..u16::from(LINES) {
        let mut words = [0u16; 10];
        chip.sop_read(ch, SOP_RING_CONFIG, &mut words[..len])?;
        bbd::ring_config(&mut words[..len], &ring);
        chip.sop(ch, SOP_RING_CONFIG, &words[..len])?;
    }
    let dc = bbd.dc_thresholds();
    for ch in 0..u16::from(LINES) {
        let mut word = [0];
        chip.sop_read(ch, SOP_BASIC_CONFIG, &mut word)?;
        chip.sop(
            ch,
            SOP_BASIC_CONFIG,
            &[bbd::basic_config_thresholds(word[0], &dc)],
        )?;
    }
    Ok(())
}

/// Interrupt masks, module enables, and the signal paths of both lines;
/// the lines end in standby.
fn bring_up<P: VineticPort>(chip: &mut Chip<P>) -> Result<(), Error> {
    // Near-end LEC: the reference driver's NLP.
    const NLP: [u16; 9] = [
        0x1502, 0x4540, 0x0C40, 0x41FE, 0x1106, 0x5050, 0x0D10, 0x6480, 0x0810,
    ];
    // A 16 ms window, adaptation above -42 dBFS while the line's signal
    // stays 6 dB below the reference, a 6 dB margin to take the adapted
    // filter after an echo path change, and 0 dB gains.  Levels are in
    // eighths of 6 dB.
    const LEC_16MS: [u16; 4] = [0x1048, 0x0808, 0x6060, 0x0060];
    // DTMF receiver: -30 dB, twist 9.1 dB, 0 dB gain.
    const DTMF_COEF: [u16; 2] = [0xE21C, 0x0060];
    for n in 0..LINES {
        chip.w16(LINE_INTR + 2 * n, LINE_ONHOOK | LINE_OFFHOOK | LINE_OTEMP);
        chip.w16(LINE_INTF + 2 * n, 0);
        chip.r16(LINE_INT + 2 * n);
    }
    chip.eop(0, ECMD_IDLE_MODE, &[EN])?;
    for ecmd in [ECMD_COD_CTL, ECMD_ALM_CTL, ECMD_SIG_CTL, ECMD_PCM_CTL] {
        chip.eop(0, ecmd, &[EN])?;
    }
    for ch in 0..u16::from(LINES) {
        chip.eop(ch, ECMD_ALM_CH, &[EN, 0x6060, 0, 0])?;
        chip.sop(ch, SOP_OPMOD, &[0])?;
        chip.eop(ch, ECMD_SIG_CH, &[EN | alm_out(ch) << 8 | cod_out(ch)])?;
        chip.eop(ch, ECMD_ALM_CH, &[EN | sig_out_b(ch), 0x6060, 0, 0])?;
        chip.eop(ch, ECMD_DTMF_REC_COEF, &DTMF_COEF)?;
        chip.eop(ch, ECMD_DTMF_REC, &[EN | DTMF_REC_AS | ch])?;
        chip.eop(ch, ECMD_NELEC_NLP, &NLP)?;
        chip.eop(ch, ECMD_NELEC_COEFS, &LEC_16MS)?;
        chip.eop(ch, ECMD_ALM_NEARLEC, &[NEARLEC_VOICE | ch])?;
        let r = |reg: u8| reg + 4 * ch as u8;
        chip.w16(
            r(EDSP_INTR1),
            STAT1_DTMFR_DT | STAT1_CIS_BUF | STAT1_CIS_REQ,
        );
        chip.w16(r(EDSP_INTF1), STAT1_CIS_ACT);
        chip.w16(r(EDSP_INTR2), STAT2_MFTD1 | STAT2_MFTD2);
        chip.w16(r(EDSP_INTF2), STAT2_MFTD1 | STAT2_MFTD2);
        chip.r16(r(EDSP_INT1));
        chip.r16(r(EDSP_INT2));
    }
    chip.eop(0, ECMD_COD_RTP, &[0, 0])?;
    chip.w16(IO_OUT, 0);
    chip.w16(
        ERR_IEN,
        ERR_HW | ERR_WD_FAIL | ERR_MIPS_OL | ERR_CMD | ERR_VI_OV | ERR_CI_OV,
    );
    chip.w16(STAT_IEN, STAT_INT_VO_DATA | STAT_INT_ERR | STAT_INT_CH);
    for ch in 0..u16::from(LINES) {
        set_feed(chip, ch, Feed::Standby)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Feed {
    Standby,
    Ring,
    /// Active between ring bursts, with the polarity as found.
    RingPause,
}

fn set_feed<P: VineticPort>(chip: &mut Chip<P>, n: u16, feed: Feed) -> Result<(), Error> {
    let mut current = [0];
    chip.sop_read(n, SOP_OPMOD, &mut current)?;
    let keep = current[0] & !(OPMOD_MODE | OPMOD_REV_POL | OPMOD_HOWLER);
    let word = match feed {
        Feed::Standby => keep | 1,
        Feed::Ring => keep | current[0] & OPMOD_REV_POL | 3,
        Feed::RingPause => keep | current[0] & OPMOD_REV_POL | 2,
    };
    chip.sop(n, SOP_OPMOD, &[word])
}

/// The high-level path of line `n`, for the off-hook warning: signals
/// above +3.14 dBm on the line need it.  The DC control applies it while
/// the line is active and off-hook, and each other write of the operating
/// mode turns it off.
fn set_howler<P: VineticPort>(chip: &mut Chip<P>, n: u16, on: bool) -> Result<(), Error> {
    let mut current = [0];
    chip.sop_read(n, SOP_OPMOD, &mut current)?;
    let word = match on {
        true => current[0] | OPMOD_HOWLER,
        false => current[0] & !OPMOD_HOWLER,
    };
    if word == current[0] {
        return Ok(());
    }
    chip.sop(n, SOP_OPMOD, &[word])
}

/// Coder channel `n` as a decoder alone, for local playback: the channel
/// sends no packet.
fn start_decoder<P: VineticPort>(chip: &mut Chip<P>, n: u16) -> Result<(), Error> {
    let cfg = MediaConfig {
        codec: Codec::Pcmu,
        payload_type: 0,
        telephone_event_pt: None,
        coin_events: false,
        ptime_ms: 20,
        ssrc: PLAY_SSRC,
        mode: MediaMode::Voice,
    };
    configure_rtp(chip, n, &cfg)?;
    // The off-hook warning's recording.
    let mut rx = [0u16; 15];
    chip.eop_read(n, ECMD_COD_CHRTP_RX, &mut rx)?;
    set_payload_type(&mut rx, ENC_G729, G729_PT);
    chip.eop(n, ECMD_COD_CHRTP_RX, &rx)?;
    chip.eop(
        n,
        ECMD_COD_CH,
        &[EN | n << 8, COD_DEC | cod_pte(20) | ENC_NONE, 0x6060, 0, 0],
    )
}

fn stop_decoder<P: VineticPort>(chip: &mut Chip<P>, n: u16) -> Result<(), Error> {
    chip.eop(n, ECMD_COD_CH, &[n << 8, 0, 0x6060, 0, 0])
}

/// Plays `program` on the line's tone generator, or stops it.
fn utg<P: VineticPort>(
    chip: &mut Chip<P>,
    n: u16,
    program: Option<&Program>,
    adder: u16,
) -> Result<(), Error> {
    chip.eop(n, ECMD_UTG1, &[n])?;
    if let Some(program) = program {
        chip.eop(n, ECMD_UTG_COEF, &tone::coefficients(program))?;
        chip.eop(n, ECMD_UTG1, &[EN | adder << 4 | n])?;
    }
    Ok(())
}

fn cid_send_word(
    n: u16,
    enable: bool,
    standard: CallerIdStandard,
    auto_off: bool,
    mute: bool,
) -> u16 {
    let mut word = n | if mute { CID_A2_NOVOICE } else { CID_A2_VOICE };
    if enable {
        word |= CID_EN;
    }
    if auto_off {
        word |= CID_AD;
    }
    if standard == CallerIdStandard::EtsiV23 {
        word |= CID_V23;
    }
    word
}

fn stop_cid_sender<P: VineticPort>(chip: &mut Chip<P>, n: u16) -> Result<(), Error> {
    chip.eop(n, ECMD_CID_SEND, &[n])
}

/// The payload type of `codec` on the coder types of ECMD_COD_CHRTP_TX and
/// _RX: two types a word from type 2, the even type in the high byte.
fn set_payload_type(words: &mut [u16], coder: u16, pt: u8) {
    let at = usize::from(coder - 2);
    let shift = if at % 2 == 0 { 8 } else { 0 };
    let w = &mut words[at / 2];
    *w = *w & !(0x7F << shift) | u16::from(pt & 0x7F) << shift;
}

fn encoder(cfg: &MediaConfig) -> u16 {
    match (cfg.codec, cfg.mode) {
        (Codec::Pcmu, MediaMode::Voice) => ENC_G711_ULAW,
        (Codec::Pcma, MediaMode::Voice) => ENC_G711_ALAW,
        (Codec::Pcmu, MediaMode::Fax) => ENC_G711_ULAW_VBD,
        (Codec::Pcma, MediaMode::Fax) => ENC_G711_ALAW_VBD,
        (Codec::G723, _) => ENC_G723_63,
        (Codec::G726_16, _) => ENC_G726_16,
        (Codec::G726_24, _) => ENC_G726_24,
        (Codec::G726_32, _) => ENC_G726_32,
        (Codec::G726_40, _) => ENC_G726_40,
        (Codec::G729 | Codec::G729B, _) => ENC_G729,
        (Codec::Ilbc20, _) => ENC_ILBC_20,
        (Codec::Ilbc30, _) => ENC_ILBC_30,
    }
}

/// SSRC, sequence number, payload types, and jitter buffer of coder
/// channel `ch`.
fn configure_rtp<P: VineticPort>(
    chip: &mut Chip<P>,
    ch: u16,
    cfg: &MediaConfig,
) -> Result<(), Error> {
    // Adaptive from 60 ms between 20 and 200 ms; fax: fixed 100 ms.
    const JB_VOICE: [u16; 4] = [0x0841, 0x01E0, 0x00A0, 0x0640];
    const JB_FAX: [u16; 4] = [0x0840, 0x0320, 0x0320, 0x0640];
    let mut tx = [0u16; 18];
    chip.eop_read(ch, ECMD_COD_CHRTP_TX, &mut tx)?;
    let mut rx = [0u16; 15];
    chip.eop_read(ch, ECMD_COD_CHRTP_RX, &mut rx)?;
    tx[0] = (cfg.ssrc >> 16) as u16;
    tx[1] = cfg.ssrc as u16;
    tx[2] = (cfg.ssrc >> 8) as u16 ^ 0x5A5A;
    let coders: &[u16] = match cfg.codec {
        Codec::Pcmu => &[ENC_G711_ULAW, ENC_G711_ULAW_VBD],
        Codec::Pcma => &[ENC_G711_ALAW, ENC_G711_ALAW_VBD],
        // The decoder tells the modes apart by the payload size.
        Codec::Ilbc20 | Codec::Ilbc30 => &[ENC_ILBC_20, ENC_ILBC_30],
        _ => &[encoder(cfg)],
    };
    for &coder in coders {
        set_payload_type(&mut tx[3..], coder, cfg.payload_type);
        set_payload_type(&mut rx, coder, cfg.payload_type);
    }
    // The transmit record first: a stock write of it clears the received
    // types.
    chip.eop(ch, ECMD_COD_CHRTP_TX, &tx)?;
    chip.eop(ch, ECMD_COD_CHRTP_RX, &rx)?;
    let jb = match cfg.mode {
        MediaMode::Voice => &JB_VOICE,
        MediaMode::Fax => &JB_FAX,
    };
    chip.eop(ch, ECMD_COD_CHJB, jb)
}

/// RFC 4733 events and the fax tone detector of line `n` for the media of
/// leg 0; `muted` holds the DTMF events back.
fn configure_events<P: VineticPort>(
    chip: &mut Chip<P>,
    n: u16,
    cfg: &MediaConfig,
    muted: bool,
) -> Result<(), Error> {
    const EVENT_DTMF: u16 = 0x0001;
    const EVENT_TONES: u16 = 0x0700;
    let ssrc = [(cfg.ssrc >> 16) as u16, cfg.ssrc as u16, 0];
    let mut words = [ssrc[0], ssrc[1], ssrc[2], 0, EVENT_TONES | n << 4, 0];
    if let Some(pt) = cfg.telephone_event_pt {
        let pt = u16::from(pt & 0x7F);
        words[3] = EN | pt << 8 | pt;
        words[4] |= SIG_RTP_VBLOCK | ADD_VOICE;
        words[5] = EVENT_DTMF;
    }
    chip.eop(n, ECMD_SIG_CH_RTP, &words)?;
    dtmf_receiver(chip, n, cfg.telephone_event_pt.is_some() && !muted)?;
    // Every tone of both detectors.
    let coin = if cfg.coin_events { MFTD_COIN } else { 0 };
    chip.eop(n, ECMD_SIG_MFTD, &[EN | coin | n, 0x7EFF, 0x7EFF])?;
    let lec = match cfg.mode {
        MediaMode::Voice => NEARLEC_VOICE | n,
        MediaMode::Fax => n,
    };
    chip.eop(n, ECMD_ALM_NEARLEC, &[lec])
}

fn disable_events<P: VineticPort>(chip: &mut Chip<P>, n: u16) -> Result<(), Error> {
    chip.eop(n, ECMD_SIG_MFTD, &[n, 0, 0])?;
    dtmf_receiver(chip, n, false)?;
    chip.eop(n, ECMD_ALM_NEARLEC, &[NEARLEC_VOICE | n])
}

/// The DTMF receiver of line `n`, which sends RFC 4733 events with
/// `events`.
fn dtmf_receiver<P: VineticPort>(chip: &mut Chip<P>, n: u16, events: bool) -> Result<(), Error> {
    let et = if events { DTMF_REC_ET } else { 0 };
    chip.eop(n, ECMD_DTMF_REC, &[EN | DTMF_REC_AS | et | n])
}

/// The coder channels of line `n` and the line's input, for the legs that
/// run: leg 0 takes the line through the signaling channel; with leg 1,
/// each of the three hears the other two.  With `muted`, the legs hear
/// each other but not the line.
fn route<P: VineticPort>(
    chip: &mut Chip<P>,
    n: u16,
    media: &[Option<MediaConfig>; LEGS],
    muted: bool,
) -> Result<(), Error> {
    let (c0, c1) = (n, n + u16::from(LINES));
    let both = media[0].is_some() && media[1].is_some();
    let inputs = |a: u16, b: u16| [a << 8 | b, 0];
    let line = |signal: u16| if muted { 0 } else { signal };
    if let Some(cfg) = media[0] {
        let other = if both { cod_out(c1) } else { 0 };
        coder(chip, c0, &cfg, line(sig_out_a(n)), inputs(other, 0))?;
    }
    if let Some(cfg) = media[1] {
        let other = if media[0].is_some() { cod_out(c0) } else { 0 };
        coder(chip, c1, &cfg, line(alm_out(n)), inputs(other, 0))?;
    }
    let extra = if media[1].is_some() { cod_out(c1) } else { 0 };
    chip.eop(n, ECMD_ALM_CH, &[EN | sig_out_b(n), 0x6060, extra << 8, 0])
}

fn coder<P: VineticPort>(
    chip: &mut Chip<P>,
    ch: u16,
    cfg: &MediaConfig,
    input: u16,
    more: [u16; 2],
) -> Result<(), Error> {
    let filters = match (cfg.mode, cfg.codec) {
        (MediaMode::Voice, Codec::G729B) => COD_HP | COD_PF | COD_CNG | COD_BFI | COD_SC,
        (MediaMode::Voice, _) => COD_HP | COD_PF | COD_CNG | COD_BFI,
        (MediaMode::Fax, _) => 0,
    };
    chip.eop(
        ch,
        ECMD_COD_CH,
        &[
            EN | ch << 8 | input,
            filters | COD_DEC | cod_pte(cfg.ptime_ms) | encoder(cfg),
            0x6060,
            more[0],
            more[1],
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warning_parts_play_in_turn() {
        let mut s = Synth::new(ToneSet::Precise);
        let Part::Recording(clip) = s.parts[1] else {
            panic!("{:?}", s.parts[1]);
        };
        let lens = [500, clip.len().div_ceil(G729_PACKET), 3000];
        for _ in 0..2 {
            for (part, &len) in lens.iter().enumerate() {
                for _ in 0..len {
                    assert_eq!(s.part, part);
                    s.packet();
                }
            }
        }
        assert_eq!(s.part, 0);
    }
}
