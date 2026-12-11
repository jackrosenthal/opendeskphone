//! Simulated FXS lines: events come from stdin commands, and what the DSP
//! would do to the telephone is printed, one `line N: ...` per action
//! (lines numbered from 1).  Media makes one RTP packet of a 1 kHz tone per
//! packet time and counts the packets that arrive.

use std::cell::RefCell;

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Instant, Timer};
use opendeskphone_fxs::{
    CallerId, Fxs, FxsError, FxsEvent, Line, LineMedia, MediaConfig, MediaError, MediaMode, Tone,
};

/// One µ-law period of 1 kHz at 8 kHz.
const TONE: [u8; 8] = [0xFF, 0xA7, 0x9F, 0xA7, 0xFF, 0x27, 0x1F, 0x27];

#[derive(Default)]
struct Leg {
    cfg: Option<MediaConfig>,
    seq: u16,
    ts: u32,
    next: Option<Instant>,
    sent: u32,
    received: u32,
}

#[derive(Default)]
struct LineState {
    off_hook: bool,
    led: Option<bool>,
    legs: [Leg; 2],
}

pub struct SimFxs {
    events: Channel<CriticalSectionRawMutex, FxsEvent, 32>,
    lines: RefCell<Vec<LineState>>,
}

fn n(line: Line) -> u8 {
    line.0 + 1
}

impl SimFxs {
    pub fn new(lines: u8) -> Self {
        SimFxs {
            events: Channel::new(),
            lines: RefCell::new((0..lines).map(|_| LineState::default()).collect()),
        }
    }

    pub async fn inject(&self, ev: FxsEvent) {
        if let Some(l) = self.lines.borrow_mut().get_mut(usize::from(ev.line().0)) {
            match ev {
                FxsEvent::OffHook(_) => l.off_hook = true,
                FxsEvent::OnHook(_) => l.off_hook = false,
                _ => {}
            }
        }
        self.events.send(ev).await;
    }

    fn check(&self, line: Line) -> Result<(), FxsError> {
        if usize::from(line.0) < self.lines.borrow().len() {
            Ok(())
        } else {
            Err(FxsError)
        }
    }
}

fn cid(c: &CallerId<'_>) -> String {
    format!("{} \"{}\"", c.number, c.name)
}

impl Fxs for SimFxs {
    fn lines(&self) -> u8 {
        self.lines.borrow().len() as u8
    }

    async fn next_event(&self) -> FxsEvent {
        self.events.receive().await
    }

    fn off_hook(&self, line: Line) -> bool {
        self.lines
            .borrow()
            .get(usize::from(line.0))
            .is_some_and(|l| l.off_hook)
    }

    async fn set_tone(&self, line: Line, tone: Option<Tone>) -> Result<(), FxsError> {
        self.check(line)?;
        match tone {
            Some(t) => println!("line {}: tone {t:?}", n(line)),
            None => println!("line {}: tone off", n(line)),
        }
        Ok(())
    }

    async fn set_ringing(
        &self,
        line: Line,
        on: bool,
        caller_id: Option<CallerId<'_>>,
    ) -> Result<(), FxsError> {
        self.check(line)?;
        match (on, caller_id) {
            (true, Some(c)) => println!("line {}: ringing {}", n(line), cid(&c)),
            (true, None) => println!("line {}: ringing", n(line)),
            (false, _) => println!("line {}: ringing off", n(line)),
        }
        Ok(())
    }

    async fn send_caller_id(&self, line: Line, caller_id: CallerId<'_>) -> Result<(), FxsError> {
        self.check(line)?;
        println!("line {}: caller-id {}", n(line), cid(&caller_id));
        Ok(())
    }

    async fn play(&self, line: Line, ulaw: &[u8]) -> Result<(), FxsError> {
        self.check(line)?;
        let ms = ulaw.len() as u64 / 8;
        println!("line {}: play {ms} ms", n(line));
        Timer::after_millis(ms).await;
        Ok(())
    }

    fn set_led(&self, line: Line, on: bool) {
        let mut lines = self.lines.borrow_mut();
        if let Some(l) = lines.get_mut(usize::from(line.0))
            && l.led != Some(on)
        {
            l.led = Some(on);
            println!("line {}: led {}", n(line), if on { "on" } else { "off" });
        }
    }
}

impl LineMedia for SimFxs {
    async fn start_media(&self, line: Line, cfg: MediaConfig) -> Result<(), MediaError> {
        self.start_leg(line, 0, cfg).await
    }

    async fn stop_media(&self, line: Line) -> Result<(), MediaError> {
        self.stop_leg(line, 0).await
    }

    async fn set_media_mode(&self, line: Line, mode: MediaMode) -> Result<(), MediaError> {
        self.check(line)?;
        let mut lines = self.lines.borrow_mut();
        let cfg = lines[usize::from(line.0)].legs[0]
            .cfg
            .as_mut()
            .ok_or(MediaError)?;
        cfg.mode = mode;
        println!("line {}: media mode {mode:?}", n(line));
        Ok(())
    }

    async fn send_rtp(&self, line: Line, packet: &[u8]) -> Result<(), MediaError> {
        self.send_rtp_leg(line, 0, packet).await
    }

    async fn recv_rtp(&self, line: Line, buf: &mut [u8]) -> usize {
        self.recv_rtp_leg(line, 0, buf).await
    }

    fn legs(&self) -> u8 {
        2
    }

    async fn start_leg(&self, line: Line, leg: u8, cfg: MediaConfig) -> Result<(), MediaError> {
        self.check(line)?;
        let mut lines = self.lines.borrow_mut();
        let l = lines[usize::from(line.0)]
            .legs
            .get_mut(usize::from(leg))
            .ok_or(MediaError)?;
        *l = Leg {
            cfg: Some(cfg),
            ..Leg::default()
        };
        println!(
            "line {}: media start leg {leg} {:?} pt {} ptime {}",
            n(line),
            cfg.codec,
            cfg.payload_type,
            cfg.ptime_ms
        );
        Ok(())
    }

    async fn stop_leg(&self, line: Line, leg: u8) -> Result<(), MediaError> {
        self.check(line)?;
        let mut lines = self.lines.borrow_mut();
        let l = lines[usize::from(line.0)]
            .legs
            .get_mut(usize::from(leg))
            .ok_or(MediaError)?;
        if l.cfg.take().is_some() {
            println!(
                "line {}: media stop leg {leg} sent {} received {}",
                n(line),
                l.sent,
                l.received
            );
        }
        Ok(())
    }

    async fn send_rtp_leg(&self, line: Line, leg: u8, packet: &[u8]) -> Result<(), MediaError> {
        self.check(line)?;
        let mut lines = self.lines.borrow_mut();
        let l = lines[usize::from(line.0)]
            .legs
            .get_mut(usize::from(leg))
            .ok_or(MediaError)?;
        if l.cfg.is_none() || packet.len() < 12 {
            return Err(MediaError);
        }
        l.received += 1;
        Ok(())
    }

    async fn recv_rtp_leg(&self, line: Line, leg: u8, buf: &mut [u8]) -> usize {
        loop {
            let at = {
                let mut lines = self.lines.borrow_mut();
                match lines
                    .get_mut(usize::from(line.0))
                    .and_then(|l| l.legs.get_mut(usize::from(leg)))
                {
                    Some(l) if l.cfg.is_some() => *l.next.get_or_insert_with(Instant::now),
                    _ => Instant::now() + Duration::from_millis(20),
                }
            };
            Timer::at(at).await;
            let mut lines = self.lines.borrow_mut();
            let Some(l) = lines
                .get_mut(usize::from(line.0))
                .and_then(|l| l.legs.get_mut(usize::from(leg)))
            else {
                continue;
            };
            let Some(cfg) = l.cfg else { continue };
            let samples = usize::from(cfg.ptime_ms) * 8;
            let len = 12 + samples;
            if buf.len() < len {
                return 0;
            }
            buf[0] = 0x80;
            buf[1] = cfg.payload_type & 0x7F;
            buf[2..4].copy_from_slice(&l.seq.to_be_bytes());
            buf[4..8].copy_from_slice(&l.ts.to_be_bytes());
            buf[8..12].copy_from_slice(&cfg.ssrc.to_be_bytes());
            for (i, b) in buf[12..len].iter_mut().enumerate() {
                *b = TONE[i % TONE.len()];
            }
            l.seq = l.seq.wrapping_add(1);
            l.ts = l.ts.wrapping_add(samples as u32);
            l.next = Some(at + Duration::from_millis(u64::from(cfg.ptime_ms)));
            l.sent += 1;
            return len;
        }
    }
}
