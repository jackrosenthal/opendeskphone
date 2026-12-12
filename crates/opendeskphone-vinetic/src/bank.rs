//! The chips behind one reset line and one interrupt line, as one
//! [`Fxs`]: port `p` is line `p % 2` of chip `p / 2`.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_futures::select::{Either3, select, select3};
use embassy_futures::yield_now;
use embassy_sync::channel::Channel;
use embassy_sync::mutex::Mutex;
use embassy_sync::signal::Signal;
use embassy_time::{Instant, Timer};
use opendeskphone_fxs::{
    CallerId, Coin, FaxModulation, FaxPumpEvent, Fxs, FxsError, FxsEvent, Line, LineMedia,
    MediaConfig, MediaError, MediaMode, Tone, ToneSet,
};

use crate::bbd::Bbd;
use crate::{
    CallerIdStandard, Error, Events, Firmware, Health, LEGS, LINES, Raw, Version, Vinetic,
    VineticPins, VineticPort, image,
};

pub(crate) const EVENT_DEPTH: usize = 32;

/// All methods take `&self`; one task runs [`Bank::run`].
pub struct Bank<P: VineticPort, S: VineticPins> {
    chips: Box<[Vinetic<P>]>,
    /// The ports that are lines: the first ones.
    lines: u8,
    pins: Mutex<Raw, S>,
    events: Events,
    kick: Signal<Raw, ()>,
    /// The service loop may take the pins and serve the chips.
    running: AtomicBool,
    ready: Signal<Raw, ()>,
}

impl<P: VineticPort, S: VineticPins> Bank<P, S> {
    /// The chips in port order, behind `pins`.
    pub fn new(ports: impl IntoIterator<Item = P>, pins: S) -> Self {
        let chips = ports
            .into_iter()
            .enumerate()
            .map(|(i, port)| Vinetic::new(port, i as u8 * LINES))
            .collect::<Box<[_]>>();
        Bank {
            lines: chips.len() as u8 * LINES,
            chips,
            pins: Mutex::new(pins),
            events: Channel::new(),
            kick: Signal::new(),
            running: AtomicBool::new(false),
            ready: Signal::new(),
        }
    }

    /// Leaves the ports from `lines` on out of the lines, e.g., a channel
    /// that serves an FXO port.
    pub fn with_lines(mut self, lines: u8) -> Self {
        self.lines = lines.min(self.lines);
        self
    }

    /// The chip of `line`, and the line on the chip.
    fn at(&self, line: Line) -> Result<(&Vinetic<P>, Line), FxsError> {
        if line.0 >= self.lines {
            return Err(FxsError);
        }
        let chip = self
            .chips
            .get(usize::from(line.0 / LINES))
            .ok_or(FxsError)?;
        Ok((chip, Line(line.0 % LINES)))
    }

    pub fn set_caller_id_standard(&self, standard: CallerIdStandard) {
        for chip in &self.chips {
            chip.set_caller_id_standard(standard);
        }
    }

    /// Command errors the firmware flagged since the start, over all
    /// chips.
    pub fn command_errors(&self) -> u32 {
        self.chips.iter().map(Vinetic::command_errors).sum()
    }

    /// The line's operating mode word (`SOP_OPMOD`, mode in bits 3..0: 0
    /// power down, 1 standby, 2 active, 3 ringing) and its `LINE_STAT`
    /// register (0x0004 off-hook, 0x0008 on-hook, 0x0002 over
    /// temperature).
    pub async fn line_status(&self, line: Line) -> Result<(u16, u16), FxsError> {
        let (chip, line) = self.at(line)?;
        chip.line_status(line).await
    }

    /// Resets every chip, then per chip in port order: downloads `fw`,
    /// writes the line coefficients of `bbd`, and brings both lines up in
    /// standby.  Returns each chip's firmware version, or the reason the
    /// chip's ports are faulted.
    pub async fn start(&self, fw: Firmware<'_>, bbd: &[u8]) -> Vec<Result<Version, Error>> {
        self.running.store(false, Ordering::Relaxed);
        self.kick.signal(());
        for chip in &self.chips {
            chip.set_health(Health::Down);
        }
        let parsed = Bbd::parse(bbd).and_then(|bbd| {
            image::records(fw.pram)?;
            image::records(fw.dram)?;
            Ok(bbd)
        });
        let bbd = match parsed {
            Ok(bbd) => bbd,
            Err(e) => {
                for chip in &self.chips {
                    self.fault(chip);
                }
                return self.chips.iter().map(|_| Err(e)).collect();
            }
        };

        let mut guards = Vec::with_capacity(self.chips.len());
        for chip in &self.chips {
            guards.push(chip.chip.lock().await);
        }
        {
            let mut pins = self.pins.lock().await;
            pins.set_reset(true);
            Timer::after_millis(10).await;
            pins.set_reset(false);
        }
        Timer::after_millis(50).await;
        self.running.store(true, Ordering::Relaxed);
        self.ready.signal(());

        let mut results = Vec::with_capacity(self.chips.len());
        for (chip, mut guard) in self.chips.iter().zip(guards) {
            let result = chip.start(&mut guard, fw, &bbd).await;
            drop(guard);
            if result.is_err() {
                self.fault(chip);
            }
            results.push(result);
        }
        results
    }

    fn fault(&self, chip: &Vinetic<P>) {
        chip.set_health(Health::Faulted);
        for n in 0..u16::from(LINES) {
            chip.event(&self.events, FxsEvent::Fault(chip.port(n)));
        }
    }

    /// Serves the interrupts, cadences, timers, and packet outboxes of
    /// the chips that run.
    pub async fn run(&self) -> ! {
        // Cleared after an interrupt that no chip had pending, so a line
        // held by a chip out of service waits for the next deadline.
        let mut irq = true;
        loop {
            while !self.running.load(Ordering::Relaxed) {
                self.ready.wait().await;
            }
            let deadline = self
                .chips
                .iter()
                .filter(|c| c.health() == Health::Up)
                .map(Vinetic::deadline)
                .min()
                .unwrap_or_else(|| Instant::now() + crate::TICK);
            let by_irq = {
                let mut pins = self.pins.lock().await;
                if irq {
                    let wake = select3(pins.wait_irq(), Timer::at(deadline), self.kick.wait());
                    matches!(wake.await, Either3::First(()))
                } else {
                    select(Timer::at(deadline), self.kick.wait()).await;
                    false
                }
            };
            if !self.running.load(Ordering::Relaxed) {
                continue;
            }
            let mut pending = false;
            for chip in &self.chips {
                if chip.health() != Health::Up {
                    continue;
                }
                // A chip still starting holds its lock.
                if let Ok(mut guard) = chip.chip.try_lock() {
                    pending |= chip.service(&mut guard, &self.events);
                }
            }
            irq = pending || !by_irq;
            yield_now().await;
        }
    }

    fn up(&self, line: Line) -> Option<(&Vinetic<P>, Line)> {
        self.at(line).ok().filter(|(c, _)| c.health() == Health::Up)
    }
}

impl<P: VineticPort, S: VineticPins> Fxs for Bank<P, S> {
    fn lines(&self) -> u8 {
        self.lines
    }

    async fn next_event(&self) -> FxsEvent {
        loop {
            let event = self.events.receive().await;
            if event.line().0 < self.lines {
                return event;
            }
        }
    }

    fn off_hook(&self, line: Line) -> bool {
        self.up(line).is_some_and(|(c, l)| c.off_hook(l))
    }

    async fn set_tone(&self, line: Line, tone: Option<Tone>) -> Result<(), FxsError> {
        let (chip, line) = self.at(line)?;
        chip.set_tone(line, tone).await
    }

    async fn set_ringing(
        &self,
        line: Line,
        on: bool,
        caller_id: Option<CallerId<'_>>,
    ) -> Result<(), FxsError> {
        let (chip, line) = self.at(line)?;
        chip.set_ringing(line, on, caller_id).await
    }

    async fn send_caller_id(&self, line: Line, caller_id: CallerId<'_>) -> Result<(), FxsError> {
        let (chip, line) = self.at(line)?;
        chip.send_caller_id(line, caller_id).await
    }

    async fn play(&self, line: Line, ulaw: &[u8]) -> Result<(), FxsError> {
        let (chip, line) = self.at(line)?;
        chip.play(line, ulaw).await
    }

    fn set_tone_set(&self, set: ToneSet) {
        for chip in &self.chips {
            chip.set_tone_set(set);
        }
    }

    fn set_led(&self, line: Line, on: bool) {
        if let Ok((chip, line)) = self.at(line) {
            chip.set_led(line, on);
            self.kick.signal(());
        }
    }
}

impl<P: VineticPort, S: VineticPins> LineMedia for Bank<P, S> {
    async fn start_media(&self, line: Line, cfg: MediaConfig) -> Result<(), MediaError> {
        self.start_leg(line, 0, cfg).await
    }

    async fn stop_media(&self, line: Line) -> Result<(), MediaError> {
        self.stop_leg(line, 0).await
    }

    async fn set_media_mode(&self, line: Line, mode: MediaMode) -> Result<(), MediaError> {
        let (chip, line) = self.at(line)?;
        Ok(chip.set_media_mode(line, mode).await?)
    }

    async fn send_rtp(&self, line: Line, packet: &[u8]) -> Result<(), MediaError> {
        self.send_rtp_leg(line, 0, packet).await
    }

    async fn recv_rtp(&self, line: Line, buf: &mut [u8]) -> usize {
        self.recv_rtp_leg(line, 0, buf).await
    }

    /// Leg 1 runs on its own coder channel, and the line and both legs
    /// each hear the other two.
    fn legs(&self) -> u8 {
        LEGS as u8
    }

    async fn start_leg(&self, line: Line, leg: u8, cfg: MediaConfig) -> Result<(), MediaError> {
        let (chip, line) = self.at(line)?;
        Ok(chip.leg_start(line, leg, cfg).await?)
    }

    async fn stop_leg(&self, line: Line, leg: u8) -> Result<(), MediaError> {
        let (chip, line) = self.at(line)?;
        Ok(chip.leg_stop(line, leg).await?)
    }

    async fn send_rtp_leg(&self, line: Line, leg: u8, packet: &[u8]) -> Result<(), MediaError> {
        let (chip, line) = self.at(line)?;
        Ok(chip.leg_send(line, leg, packet).await?)
    }

    async fn recv_rtp_leg(&self, line: Line, leg: u8, buf: &mut [u8]) -> usize {
        match self.at(line) {
            Ok((chip, line)) => chip.leg_recv(line, leg, buf).await,
            Err(_) => core::future::pending().await,
        }
    }

    async fn send_event(&self, line: Line, leg: u8, event: u8, ms: u16) -> Result<(), MediaError> {
        let (chip, line) = self.at(line)?;
        Ok(chip.leg_event(line, leg, event, ms).await?)
    }

    async fn coin_deposit(&self, line: Line) -> Coin {
        match self.at(line) {
            Ok((chip, line)) => chip.coin(line).await,
            Err(_) => core::future::pending().await,
        }
    }

    fn fax_pump(&self) -> Option<FaxModulation> {
        Some(FaxModulation::V17_14400)
    }

    async fn fax_receive(
        &self,
        line: Line,
        primary: FaxModulation,
        alternative: Option<FaxModulation>,
        short_training: bool,
    ) -> Result<(), MediaError> {
        let (chip, line) = self.at(line)?;
        Ok(chip
            .pump_receive(line, primary, alternative, short_training)
            .await?)
    }

    async fn fax_send(
        &self,
        line: Line,
        modulation: FaxModulation,
        long_training: bool,
    ) -> Result<(), MediaError> {
        let (chip, line) = self.at(line)?;
        Ok(chip.pump_send(line, modulation, long_training).await?)
    }

    async fn fax_write(&self, line: Line, data: &[u8], last: bool) -> Result<(), MediaError> {
        let (chip, line) = self.at(line)?;
        Ok(chip.pump_write(line, data, last).await?)
    }

    async fn fax_event(&self, line: Line, buf: &mut [u8]) -> FaxPumpEvent {
        match self.at(line) {
            Ok((chip, line)) => chip.pump_event(line, buf).await,
            Err(_) => core::future::pending().await,
        }
    }

    async fn fax_stop(&self, line: Line) -> Result<(), MediaError> {
        let (chip, line) = self.at(line)?;
        Ok(chip.pump_stop(line).await?)
    }
}
