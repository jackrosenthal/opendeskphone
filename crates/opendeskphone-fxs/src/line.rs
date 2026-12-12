//! Call control of one FXS line: dial tone and digits, outgoing and
//! incoming calls, and the hook-flash features (hold, call waiting,
//! transfer, three-way calling).
//!
//! [`LineFsm::handle`] takes one input at a time and drives the line's
//! [`Fxs`], the user agent (through [`Sip`]), and the line's RTP pump
//! (through [`PumpCtl`]).  The line task feeds it and waits for
//! [`LineFsm::deadline`].

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};

use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant};
use opendeskphone_dialplan::DialPlan;
use opendeskphone_sip_core::AccountId;
use opendeskphone_sip_core::call::{
    CallEvent, CallId, CallerInfo, EndCause, Media, MediaOffer, SipError, T38Media,
};

use crate::{CallerId, Codec, Fxs, FxsEvent, Line, MediaConfig, MediaMode, Tone, media_codec};

/// Dial tone, with no digit dialed, before the off-hook warning.
const FIRST_DIGIT: Duration = Duration::from_secs(30);
/// Between digits of a number the dial plan knows is unfinished: the
/// partial-dial timing of an electromechanical office.
const PARTIAL_DIAL: Duration = Duration::from_secs(20);
/// Reorder or busy before the off-hook warning, which plays until hang-up.
const REORDER: Duration = Duration::from_secs(60);

/// The dialed number as text: HAL digit codes 0-9, 10 `*`, 11 `#`, and
/// 12-15 `A`-`D`.
fn number(digits: &[u8]) -> String {
    digits
        .iter()
        .map(|&d| match d {
            0..=9 => char::from(b'0' + d),
            10 => '*',
            11 => '#',
            _ => char::from(b'A' + d - 12),
        })
        .collect()
}

/// What the line state machine asks of the user agent.
pub trait Sip {
    fn call(&self, account: AccountId, target: &str, offer: MediaOffer)
    -> Result<CallId, SipError>;
    fn ring(&self, id: CallId) -> Result<(), SipError>;
    /// The media, when the INVITE carried an offer.
    fn answer(&self, id: CallId, offer: MediaOffer) -> Result<Option<Media>, SipError>;
    fn reject(&self, id: CallId, status: u16) -> Result<(), SipError>;
    fn hangup(&self, id: CallId) -> Result<(), SipError>;
    fn hold(&self, id: CallId) -> Result<(), SipError>;
    fn resume(&self, id: CallId) -> Result<(), SipError>;
    fn transfer(&self, id: CallId, target: &str) -> Result<(), SipError>;
    fn transfer_attended(&self, id: CallId, consult: CallId) -> Result<(), SipError>;
    fn request_t38(&self, id: CallId) -> Result<(), SipError>;
    /// Places the call a [`CallEvent::Referred`] of `from` asks for, and
    /// reports its progress to the transferor.
    fn follow_refer(
        &self,
        from: CallId,
        target: &str,
        replaces: Option<String>,
        referred_by: Option<String>,
        offer: MediaOffer,
    ) -> Result<CallId, SipError>;
}

/// The local RTP port of a line's call slot (two per line).
pub fn rtp_port(line: Line, slot: u8) -> u16 {
    16384 + 4 * u16::from(line.0) + 2 * u16::from(slot)
}

/// The media of one leg, as the RTP pump runs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegMedia {
    /// The call slot whose socket carries the leg.
    pub slot: u8,
    pub media: Media,
}

/// A T.38 stream in place of leg 0, between the fax data pump and the
/// slot's socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaxRelay {
    pub slot: u8,
    pub media: T38Media,
}

/// The legs the RTP pump of one line forwards, or its fax relay.
#[derive(Default)]
pub struct PumpCtl {
    pub legs: RefCell<[Option<LegMedia>; 2]>,
    pub fax: RefCell<Option<FaxRelay>>,
    pub changed: Signal<NoopRawMutex, ()>,
}

impl PumpCtl {
    fn set(&self, leg: usize, m: Option<LegMedia>) {
        let mut legs = self.legs.borrow_mut();
        if legs[leg] != m {
            legs[leg] = m;
            self.changed.signal(());
        }
    }

    fn set_fax(&self, relay: Option<FaxRelay>) {
        let mut fax = self.fax.borrow_mut();
        if *fax != relay {
            *fax = relay;
            self.changed.signal(());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Features {
    pub call_waiting: bool,
    pub call_waiting_caller_id: bool,
    pub hold: bool,
    pub transfer: bool,
    pub three_way: bool,
    pub caller_id: bool,
}

impl Default for Features {
    fn default() -> Self {
        Features {
            call_waiting: true,
            call_waiting_caller_id: true,
            hold: true,
            transfer: true,
            three_way: true,
            caller_id: true,
        }
    }
}

/// The line's account and settings, as the application last set them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineConfig {
    /// The line has a SIP account.
    pub provisioned: bool,
    /// The account is registered, or does not register.
    pub ready: bool,
    /// `None`: no plan, so no digits are dialed.
    pub dial_plan: Option<DialPlan>,
    pub codecs: Vec<opendeskphone_sip_core::Codec>,
    pub features: Features,
    /// Our address; `None` before the network has one.
    pub local_ip: Option<Ipv4Addr>,
}

pub enum Input {
    Fxs(FxsEvent),
    Incoming {
        call: CallId,
        caller: CallerInfo,
        replaces: Option<CallId>,
    },
    Call(CallId, CallEvent),
    Timeout,
    Config(LineConfig),
}

/// Services the line state machine uses besides the lines and the UA.
pub struct Ctx<'a, F, S> {
    pub fxs: &'a F,
    pub sip: &'a S,
    pub pump: &'a PumpCtl,
    pub random: fn(&mut [u8]),
    /// Month, day, hour, and minute in local time, for caller ID.
    pub clock: &'a dyn Fn() -> Option<(u8, u8, u8, u8)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Outgoing,
    Incoming,
    Up,
}

#[derive(Clone, Debug)]
struct Call {
    id: CallId,
    state: State,
    /// The number dialed, or the caller.
    target: String,
    caller: CallerInfo,
    media: Option<Media>,
    /// T.38 replaced the audio.
    t38: Option<T38Media>,
    /// We hold it.
    held: bool,
    /// Placed while another call was held.
    consult: bool,
    /// A transfer of it, or to it, is under way.
    transferring: bool,
    /// The far end alerts without early media, so we play ringback.
    ringback: bool,
    slot: u8,
}

/// What the telephone is connected to.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Mode {
    OnHook,
    /// Speaking our address, while the line has no account.
    Announce,
    /// Dial tone (stutter dial tone while a call is held) and digits.
    Dialing(Vec<u8>),
    Talk(CallId),
    Three(CallId, CallId),
    /// A call ended or failed: busy or reorder tone, then the off-hook
    /// warning.  Or no digit was dialed: the off-hook warning.
    Dead,
}

/// What the status page, the LEDs, and `/metrics` show of a line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineView {
    pub off_hook: bool,
    pub ringing: bool,
    /// The other party of the call the telephone is on.
    pub call: Option<String>,
    /// The phase of each of its calls.
    pub calls: Vec<CallPhase>,
}

/// Where a call of a line stands: `Setup` until the far end alerts or
/// answers an outgoing call, `Ringing` for an incoming call not yet answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallPhase {
    Setup,
    Ringing,
    Active,
    Held,
}

pub struct LineFsm {
    line: Line,
    account: AccountId,
    legs: u8,
    cfg: LineConfig,
    mode: Mode,
    calls: Vec<Call>,
    /// The call the bell rings for while on hook.
    ringing: Option<CallId>,
    deadline: Option<Instant>,
    /// The call, and the DSP side of its media, on each leg.
    connected: [Option<(CallId, MediaConfig)>; 2],
    /// Leg 0 passes fax in G.711.
    fax: bool,
    /// The board relays T.38 through a fax data pump.
    t38: bool,
    /// We asked for T.38 on leg 0's call.
    t38_asked: bool,
    /// The call whose T.38 the pump relays.
    relay: Option<CallId>,
}

fn same_stream(a: &MediaConfig, b: &MediaConfig) -> bool {
    a.codec == b.codec
        && a.payload_type == b.payload_type
        && a.telephone_event_pt == b.telephone_event_pt
        && a.coin_events == b.coin_events
        && a.ptime_ms == b.ptime_ms
}

impl LineFsm {
    /// `legs`: `Fxs::legs`, the media legs the line mixes; `t38`: the
    /// board has a fax data pump (`LineMedia::fax_pump`).
    pub fn new(line: Line, legs: u8, t38: bool) -> Self {
        LineFsm {
            line,
            account: AccountId(line.0),
            legs,
            cfg: LineConfig::default(),
            mode: Mode::OnHook,
            calls: Vec::new(),
            ringing: None,
            deadline: None,
            connected: [None, None],
            fax: false,
            t38,
            t38_asked: false,
            relay: None,
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// The address to speak while the line is in announce mode.
    pub fn announcing(&self) -> Option<Ipv4Addr> {
        (self.mode == Mode::Announce)
            .then_some(self.cfg.local_ip)
            .flatten()
    }

    pub fn idle(&self) -> bool {
        self.mode == Mode::OnHook && self.calls.is_empty()
    }

    pub fn view(&self) -> LineView {
        let active = match self.mode {
            Mode::Talk(id) | Mode::Three(id, _) => self.call(id),
            _ => None,
        };
        LineView {
            off_hook: self.mode != Mode::OnHook,
            ringing: self.ringing.is_some(),
            call: active.map(|c| c.target.clone()),
            calls: self
                .calls
                .iter()
                .map(|c| match c.state {
                    State::Outgoing => CallPhase::Setup,
                    State::Incoming => CallPhase::Ringing,
                    State::Up if c.held => CallPhase::Held,
                    State::Up => CallPhase::Active,
                })
                .collect(),
        }
    }

    fn call(&self, id: CallId) -> Option<&Call> {
        self.calls.iter().find(|c| c.id == id)
    }

    fn call_mut(&mut self, id: CallId) -> Option<&mut Call> {
        self.calls.iter_mut().find(|c| c.id == id)
    }

    fn other(&self, id: CallId) -> Option<&Call> {
        self.calls.iter().find(|c| c.id != id)
    }

    fn remove(&mut self, id: CallId) -> Option<Call> {
        let i = self.calls.iter().position(|c| c.id == id)?;
        Some(self.calls.remove(i))
    }

    /// Another call waits while the telephone is on `id`.
    fn waiting(&self, id: CallId) -> bool {
        self.other(id).is_some_and(|c| c.state == State::Incoming)
    }

    /// The tone of `id` while the telephone is on it.
    fn call_tone(&self, id: CallId) -> Option<Tone> {
        self.call(id)
            .is_some_and(|c| c.state == State::Outgoing && c.ringback)
            .then_some(Tone::Ringback)
    }

    fn free_slot(&self) -> Option<u8> {
        (0..2).find(|s| self.calls.iter().all(|c| c.slot != *s))
    }

    fn offer(&self, slot: u8) -> MediaOffer {
        MediaOffer {
            local_rtp: SocketAddr::new(
                IpAddr::V4(self.cfg.local_ip.unwrap_or(Ipv4Addr::UNSPECIFIED)),
                rtp_port(self.line, slot),
            ),
            codecs: self.cfg.codecs.clone(),
            ptime_ms: 20,
            t38: self.t38,
        }
    }

    fn after(&mut self, d: Duration) {
        self.deadline = Some(Instant::now() + d);
    }

    async fn tone<F: Fxs, S>(&self, cx: &Ctx<'_, F, S>, tone: Option<Tone>) {
        if cx.fxs.set_tone(self.line, tone).await.is_err() {
            log::warn!("line {}: tone {tone:?} failed", self.line.0);
        }
    }

    async fn dead<F: Fxs, S>(&mut self, cx: &Ctx<'_, F, S>, tone: Tone) {
        self.mode = Mode::Dead;
        self.tone(cx, Some(tone)).await;
        self.after(REORDER);
    }

    async fn ring<F: Fxs, S>(&mut self, cx: &Ctx<'_, F, S>, id: CallId) {
        self.ringing = Some(id);
        let Some(c) = self.call(id) else { return };
        let number = if c.caller.number.is_empty() {
            c.target.clone()
        } else {
            c.caller.number.clone()
        };
        let name = c.caller.name.clone();
        let cid = self.cfg.features.caller_id.then(|| CallerId {
            number: &number,
            name: &name,
            time: (cx.clock)(),
        });
        if cx.fxs.set_ringing(self.line, true, cid).await.is_err() {
            log::warn!("line {}: ringing failed", self.line.0);
        }
    }

    async fn stop_ringing<F: Fxs, S>(&mut self, cx: &Ctx<'_, F, S>) {
        if self.ringing.take().is_some() {
            let _ = cx.fxs.set_ringing(self.line, false, None).await;
        }
    }

    /// Connects the telephone to the call(s) of the mode.
    async fn route<F: Fxs, S>(&mut self, cx: &Ctx<'_, F, S>) {
        let want: [Option<CallId>; 2] = match self.mode {
            Mode::Talk(id) => [Some(id), None],
            Mode::Three(a, b) => [Some(a), Some(b)],
            _ => [None, None],
        };
        for (leg, want) in want.into_iter().enumerate() {
            let target = want.and_then(|id| {
                let c = self.call(id)?;
                let m = c.media.clone().filter(|_| !c.held)?;
                Some((id, c.slot, m, c.t38))
            });
            if leg == 0 {
                if let Some((id, slot, _, Some(t38))) = target {
                    if self.connected[0].take().is_some() {
                        let _ = cx.fxs.stop_leg(self.line, 0).await;
                    }
                    cx.pump.set(0, None);
                    cx.pump.set_fax(Some(FaxRelay { slot, media: t38 }));
                    self.relay = Some(id);
                    continue;
                }
                if self.relay.take().is_some() {
                    cx.pump.set_fax(None);
                    let _ = cx.fxs.fax_stop(self.line).await;
                }
            }
            let Some((id, slot, media, _)) = target else {
                cx.pump.set(leg, None);
                if self.connected[leg].take().is_some() {
                    let _ = cx.fxs.stop_leg(self.line, leg as u8).await;
                    if leg == 0 {
                        self.fax = false;
                        self.t38_asked = false;
                    }
                }
                continue;
            };
            let Some(codec) = media_codec(&media) else {
                log::warn!("line {}: no DSP codec for {:?}", self.line.0, media.codec);
                continue;
            };
            let mut cfg = MediaConfig {
                codec,
                payload_type: media.tx_pt,
                telephone_event_pt: media.telephone_event_tx_pt,
                coin_events: media.coin_events && media.telephone_event_tx_pt.is_some(),
                // A packet holds whole frames.
                ptime_ms: match codec {
                    Codec::G723 | Codec::Ilbc30 => media.ptime_ms.next_multiple_of(30),
                    Codec::Ilbc20 => media.ptime_ms.next_multiple_of(20),
                    _ => media.ptime_ms,
                },
                ssrc: 0,
                mode: MediaMode::Voice,
            };
            let keep = matches!(&self.connected[leg], Some((c, old)) if *c == id && same_stream(old, &cfg));
            if !keep {
                if self.connected[leg].take().is_some() {
                    let _ = cx.fxs.stop_leg(self.line, leg as u8).await;
                }
                let mut ssrc = [0; 4];
                (cx.random)(&mut ssrc);
                cfg.ssrc = u32::from_le_bytes(ssrc);
                if cx.fxs.start_leg(self.line, leg as u8, cfg).await.is_err() {
                    log::warn!("line {}: leg {leg} media failed", self.line.0);
                    cx.pump.set(leg, None);
                    continue;
                }
                self.connected[leg] = Some((id, cfg));
                if leg == 0 {
                    self.fax = false;
                    self.t38_asked = false;
                }
            }
            cx.pump.set(leg, Some(LegMedia { slot, media }));
        }
    }

    pub async fn handle<F: Fxs, S: Sip>(&mut self, cx: &Ctx<'_, F, S>, input: Input) {
        match input {
            Input::Config(cfg) => self.cfg = cfg,
            Input::Timeout => {
                self.deadline = None;
                self.timeout(cx).await;
            }
            Input::Fxs(ev) => self.fxs_event(cx, ev).await,
            Input::Incoming {
                call,
                caller,
                replaces,
            } => self.incoming(cx, call, caller, replaces).await,
            Input::Call(id, ev) => self.call_event(cx, id, ev).await,
        }
        self.route(cx).await;
    }

    async fn timeout<F: Fxs, S: Sip>(&mut self, cx: &Ctx<'_, F, S>) {
        match &self.mode {
            Mode::Dialing(d) if d.is_empty() => {
                self.mode = Mode::Dead;
                self.tone(cx, Some(Tone::OffHookWarning)).await;
            }
            // The deadline is the plan's dial time, or the partial-dial
            // timeout when the plan waits for another digit.
            Mode::Dialing(d) => match self.dial_after(d) {
                Some(_) => self.dial(cx).await,
                None => self.dead(cx, Tone::Reorder).await,
            },
            Mode::Dead => self.tone(cx, Some(Tone::OffHookWarning)).await,
            _ => {}
        }
    }

    async fn fxs_event<F: Fxs, S: Sip>(&mut self, cx: &Ctx<'_, F, S>, ev: FxsEvent) {
        match ev {
            FxsEvent::OffHook(_) => self.off_hook(cx).await,
            FxsEvent::OnHook(_) => self.on_hook(cx).await,
            FxsEvent::Flash(_) => self.flash(cx).await,
            FxsEvent::Digit(_, d) => self.digit(cx, d).await,
            FxsEvent::Fax(_, signal) => {
                let Some((id, _)) = self.connected[0] else {
                    return;
                };
                if !self.fax {
                    log::info!("line {}: fax ({signal:?})", self.line.0);
                    self.fax = true;
                    let _ = cx.fxs.set_media_mode(self.line, MediaMode::Fax).await;
                }
                // G.711 carries the fax until the peer takes T.38.
                if self.t38 && !self.t38_asked {
                    self.t38_asked = true;
                    if let Err(e) = cx.sip.request_t38(id) {
                        log::warn!("line {}: T.38 request failed: {e:?}", self.line.0);
                    }
                }
            }
            FxsEvent::Fault(_) => log::warn!("line {}: line fault", self.line.0),
        }
    }

    async fn off_hook<F: Fxs, S: Sip>(&mut self, cx: &Ctx<'_, F, S>) {
        if self.mode != Mode::OnHook {
            return;
        }
        self.deadline = None;
        if let Some(id) = self.ringing {
            self.stop_ringing(cx).await;
            self.take(cx, id).await;
            return;
        }
        if !self.calls.is_empty() {
            // Calls in transfer; they end by themselves.
            return self.dead(cx, Tone::Reorder).await;
        }
        if !self.cfg.provisioned {
            if self.cfg.local_ip.is_some() {
                self.mode = Mode::Announce;
            } else {
                self.dead(cx, Tone::Reorder).await;
            }
            return;
        }
        if !self.cfg.ready {
            return self.dead(cx, Tone::Reorder).await;
        }
        self.dial_tone(cx, Tone::Dial).await;
    }

    async fn dial_tone<F: Fxs, S>(&mut self, cx: &Ctx<'_, F, S>, tone: Tone) {
        self.mode = Mode::Dialing(Vec::new());
        self.tone(cx, Some(tone)).await;
        self.after(FIRST_DIGIT);
    }

    /// Puts the telephone on `id`: answers it, or resumes it.
    async fn take<F: Fxs, S: Sip>(&mut self, cx: &Ctx<'_, F, S>, id: CallId) {
        let Some(c) = self.call(id) else {
            return self.dead(cx, Tone::Reorder).await;
        };
        let (state, held, slot) = (c.state, c.held, c.slot);
        self.tone(cx, None).await;
        if state == State::Incoming {
            match cx.sip.answer(id, self.offer(slot)) {
                Ok(media) => self.answered(id, media),
                Err(e) => {
                    log::warn!("line {}: answer: {e:?}", self.line.0);
                    self.remove(id);
                    return self.dead(cx, Tone::Reorder).await;
                }
            }
        } else if held {
            let _ = cx.sip.resume(id);
            if let Some(c) = self.call_mut(id) {
                c.held = false;
            }
        }
        self.mode = Mode::Talk(id);
    }

    async fn hold<F: Fxs, S: Sip>(&mut self, cx: &Ctx<'_, F, S>, id: CallId) {
        if let Some(c) = self.call_mut(id)
            && c.state == State::Up
            && !c.held
        {
            c.held = true;
            if let Err(e) = cx.sip.hold(id) {
                log::warn!("line {}: hold: {e:?}", self.line.0);
            }
        }
    }

    async fn on_hook<F: Fxs, S: Sip>(&mut self, cx: &Ctx<'_, F, S>) {
        self.deadline = None;
        let mode = core::mem::replace(&mut self.mode, Mode::OnHook);
        self.tone(cx, None).await;
        match mode {
            Mode::OnHook => {}
            Mode::Talk(id) => {
                let other = self.other(id).map(|c| (c.id, c.state));
                let active = self.call(id).cloned();
                match (active, other) {
                    (Some(a), Some((o, _)))
                        if a.consult && self.cfg.features.transfer && !a.transferring =>
                    {
                        self.transfer(cx, o, a).await;
                    }
                    _ => {
                        let _ = cx.sip.hangup(id);
                        self.remove(id);
                        if let Some((o, _)) = other {
                            self.ring(cx, o).await;
                        }
                    }
                }
            }
            Mode::Three(a, b) => {
                let _ = cx.sip.hangup(a);
                let _ = cx.sip.hangup(b);
                self.remove(a);
                self.remove(b);
            }
            Mode::Announce | Mode::Dialing(_) | Mode::Dead => {
                if let Some(o) = self.calls.iter().find(|c| !c.transferring).map(|c| c.id) {
                    self.ring(cx, o).await;
                }
            }
        }
    }

    /// Hangs up during a consultation: transfers the held call `held` to
    /// the consulted party.
    async fn transfer<F: Fxs, S: Sip>(&mut self, cx: &Ctx<'_, F, S>, held: CallId, consult: Call) {
        let result = if consult.state == State::Up {
            cx.sip.transfer_attended(held, consult.id)
        } else {
            let r = cx.sip.transfer(held, &consult.target);
            let _ = cx.sip.hangup(consult.id);
            self.remove(consult.id);
            r
        };
        match result {
            Ok(()) => {
                for c in &mut self.calls {
                    c.transferring = true;
                }
            }
            Err(e) => {
                log::warn!("line {}: transfer: {e:?}", self.line.0);
                if self.call(consult.id).is_some() {
                    let _ = cx.sip.hangup(consult.id);
                    self.remove(consult.id);
                }
                self.ring(cx, held).await;
            }
        }
    }

    async fn flash<F: Fxs, S: Sip>(&mut self, cx: &Ctx<'_, F, S>) {
        match self.mode.clone() {
            Mode::Talk(id) => {
                let Some(active) = self.call(id).cloned() else {
                    return;
                };
                if let Some(o) = self.other(id).cloned() {
                    if o.state == State::Incoming {
                        // Call waiting: answer the new call, hold this one.
                        self.hold(cx, id).await;
                        self.take(cx, o.id).await;
                    } else if active.consult && active.state != State::Up {
                        let _ = cx.sip.hangup(id);
                        self.remove(id);
                        self.take(cx, o.id).await;
                    } else if active.consult && self.legs >= 2 && self.cfg.features.three_way {
                        let _ = cx.sip.resume(o.id);
                        if let Some(c) = self.call_mut(o.id) {
                            c.held = false;
                        }
                        self.mode = Mode::Three(o.id, id);
                    } else {
                        self.hold(cx, id).await;
                        self.take(cx, o.id).await;
                    }
                } else if active.state == State::Up && self.cfg.features.hold {
                    self.hold(cx, id).await;
                    self.dial_tone(cx, Tone::RecallDial).await;
                }
            }
            Mode::Three(a, b) => {
                let _ = cx.sip.hangup(b);
                self.remove(b);
                self.mode = Mode::Talk(a);
            }
            Mode::Dialing(_) | Mode::Dead => {
                if let Some(o) = self.calls.iter().find(|c| !c.transferring).map(|c| c.id) {
                    self.deadline = None;
                    self.take(cx, o).await;
                } else if matches!(self.mode, Mode::Dead) && self.cfg.ready {
                    self.dial_tone(cx, Tone::Dial).await;
                }
            }
            Mode::OnHook | Mode::Announce => {}
        }
    }

    async fn digit<F: Fxs, S: Sip>(&mut self, cx: &Ctx<'_, F, S>, d: u8) {
        let Mode::Dialing(digits) = &mut self.mode else {
            return;
        };
        let first = digits.is_empty();
        digits.push(d);
        let number = number(digits);
        if first {
            self.tone(cx, None).await;
        }
        let Some(plan) = self.cfg.dial_plan.as_ref() else {
            return self.after(PARTIAL_DIAL);
        };
        if plan.dial_now(&number, 0) {
            self.dial(cx).await;
        } else {
            match plan.dial_after(&number, 0) {
                Some(secs) => self.after(Duration::from_secs(secs.into())),
                None => self.after(PARTIAL_DIAL),
            }
        }
    }

    /// When the plan dials `digits` with no further digit, in seconds
    /// after the last one.
    fn dial_after(&self, digits: &[u8]) -> Option<u32> {
        self.cfg.dial_plan.as_ref()?.dial_after(&number(digits), 0)
    }

    async fn dial<F: Fxs, S: Sip>(&mut self, cx: &Ctx<'_, F, S>) {
        self.deadline = None;
        let Mode::Dialing(digits) = &self.mode else {
            return;
        };
        let target = number(digits);
        let consult = !self.calls.is_empty();
        let Some(slot) = self.free_slot() else {
            return self.dead(cx, Tone::Reorder).await;
        };
        match cx.sip.call(self.account, &target, self.offer(slot)) {
            Ok(id) => {
                self.calls.push(Call {
                    id,
                    state: State::Outgoing,
                    target,
                    caller: CallerInfo::default(),
                    media: None,
                    t38: None,
                    held: false,
                    consult,
                    transferring: false,
                    ringback: false,
                    slot,
                });
                self.mode = Mode::Talk(id);
            }
            Err(e) => {
                log::warn!("line {}: call {target}: {e:?}", self.line.0);
                self.dead(cx, Tone::Reorder).await;
            }
        }
    }

    async fn incoming<F: Fxs, S: Sip>(
        &mut self,
        cx: &Ctx<'_, F, S>,
        id: CallId,
        caller: CallerInfo,
        replaces: Option<CallId>,
    ) {
        let target = if caller.number.is_empty() {
            caller.uri.clone()
        } else {
            caller.number.clone()
        };
        // An attended transfer the peer completed: the new call takes the
        // old one's place without ringing.
        if let Some(old) = replaces
            && let Some(i) = self.calls.iter().position(|c| c.id == old)
        {
            let slot = self.calls[i].slot;
            if let Ok(media) = cx.sip.answer(id, self.offer(slot)) {
                let c = &mut self.calls[i];
                c.id = id;
                c.state = State::Up;
                c.target = target;
                c.caller = caller;
                c.media = media;
                c.held = false;
                for mode_id in match &mut self.mode {
                    Mode::Talk(a) => [Some(a), None],
                    Mode::Three(a, b) => [Some(a), Some(b)],
                    _ => [None, None],
                }
                .into_iter()
                .flatten()
                {
                    if *mode_id == old {
                        *mode_id = id;
                    }
                }
                return;
            }
        }
        let waiting = matches!(self.mode, Mode::Talk(_))
            && self.calls.len() == 1
            && self.cfg.features.call_waiting;
        let free = self.mode == Mode::OnHook && self.calls.is_empty();
        let Some(slot) = self.free_slot().filter(|_| free || waiting) else {
            let _ = cx.sip.reject(id, 486);
            return;
        };
        if let Err(e) = cx.sip.ring(id) {
            log::warn!("line {}: ring: {e:?}", self.line.0);
        }
        self.calls.push(Call {
            id,
            state: State::Incoming,
            target,
            caller,
            media: None,
            t38: None,
            held: false,
            consult: false,
            transferring: false,
            ringback: false,
            slot,
        });
        if free {
            self.ring(cx, id).await;
        } else {
            let f = self.cfg.features;
            if f.caller_id && f.call_waiting_caller_id {
                let c = self.call(id).cloned().unwrap();
                let cid = CallerId {
                    number: &c.caller.number,
                    name: &c.caller.name,
                    time: (cx.clock)(),
                };
                let _ = cx.fxs.send_caller_id(self.line, cid).await;
            } else {
                self.tone(cx, Some(Tone::CallWaiting)).await;
            }
        }
    }

    async fn call_event<F: Fxs, S: Sip>(&mut self, cx: &Ctx<'_, F, S>, id: CallId, ev: CallEvent) {
        if self.call(id).is_none() {
            return;
        }
        let active = matches!(self.mode, Mode::Talk(a) if a == id);
        match ev {
            CallEvent::Progress {
                media, early_media, ..
            } => {
                let c = self.call_mut(id).unwrap();
                if let Some(m) = media {
                    c.media = Some(m);
                }
                c.ringback = !early_media;
                // The call-waiting alert keeps the line until the waiting
                // call is taken or ends.
                if active && !self.waiting(id) {
                    self.tone(cx, self.call_tone(id)).await;
                }
            }
            CallEvent::Answered { media, .. } => {
                self.answered(id, Some(media));
                if active && !self.waiting(id) {
                    self.tone(cx, None).await;
                }
            }
            CallEvent::Media(m) => {
                let c = self.call_mut(id).unwrap();
                c.media = Some(m);
                c.t38 = None;
            }
            CallEvent::T38(m) => {
                log::info!("line {}: T.38 to {}", self.line.0, m.remote);
                self.call_mut(id).unwrap().t38 = Some(m);
            }
            CallEvent::T38Refused(status) => {
                log::info!(
                    "line {}: T.38 refused ({status}); fax stays in G.711",
                    self.line.0
                );
            }
            CallEvent::Ended(cause) => {
                self.ended(cx, id).await;
                if active {
                    match cause {
                        EndCause::Transferred => {}
                        EndCause::Busy => self.dead(cx, Tone::Busy).await,
                        _ => self.dead(cx, Tone::Reorder).await,
                    }
                }
            }
            CallEvent::Referred {
                target,
                replaces,
                referred_by,
            } => {
                let slot = self.call(id).unwrap().slot;
                let offer = self.offer(slot);
                match cx
                    .sip
                    .follow_refer(id, &target, replaces, referred_by, offer)
                {
                    Ok(new) => {
                        self.calls.push(Call {
                            id: new,
                            state: State::Outgoing,
                            target: "transfer".to_string(),
                            caller: CallerInfo::default(),
                            media: None,
                            t38: None,
                            held: false,
                            consult: false,
                            transferring: false,
                            ringback: false,
                            slot,
                        });
                        if active {
                            self.mode = Mode::Talk(new);
                        }
                    }
                    Err(e) => log::warn!("line {}: cannot follow REFER: {e:?}", self.line.0),
                }
            }
            CallEvent::TransferFailed(status) => {
                log::warn!("line {}: transfer failed: {status}", self.line.0);
                let on_hook = self.mode == Mode::OnHook;
                for c in &mut self.calls {
                    c.transferring = false;
                }
                if on_hook {
                    if let Some(consult) = self.other(id).map(|c| c.id) {
                        let _ = cx.sip.hangup(consult);
                        self.remove(consult);
                    }
                    self.ring(cx, id).await;
                }
            }
            CallEvent::Proceeding
            | CallEvent::Hold { .. }
            | CallEvent::Redirected { .. }
            | CallEvent::Dtmf(_)
            | CallEvent::Event(_) => {}
        }
    }

    fn answered(&mut self, id: CallId, media: Option<Media>) {
        if let Some(c) = self.call_mut(id) {
            c.state = State::Up;
            if media.is_some() {
                c.media = media;
            }
        }
    }

    /// Forgets a call that ended, and leaves a three-way call.
    async fn ended<F: Fxs, S: Sip>(&mut self, cx: &Ctx<'_, F, S>, id: CallId) {
        let waited = self.remove(id).is_some_and(|c| c.state == State::Incoming);
        if self.ringing == Some(id) {
            self.stop_ringing(cx).await;
            // The bell rings again for a call still held, if any.
            if let Some(o) = self.calls.iter().find(|c| !c.transferring).map(|c| c.id) {
                self.ring(cx, o).await;
            }
        }
        match self.mode {
            Mode::Three(a, b) if a == id => self.mode = Mode::Talk(b),
            Mode::Three(a, b) if b == id => self.mode = Mode::Talk(a),
            // A call waiting gave up: back to the tone of the call.
            Mode::Talk(a) if a != id && waited => self.tone(cx, self.call_tone(a)).await,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FxsError, LineMedia, MediaError};
    use alloc::format;
    use core::cell::Cell;
    use embassy_futures::block_on;
    use opendeskphone_sip_core::Codec;

    #[derive(Debug, PartialEq)]
    enum Act {
        Tone(Option<Tone>),
        Ringing(bool, Option<String>),
        Cid(String),
        StartLeg(u8),
        StopLeg(u8),
        Mode(MediaMode),
        Call(String),
        Ring(u32),
        Answer(u32),
        Reject(u32, u16),
        Hangup(u32),
        Hold(u32),
        Resume(u32),
        Transfer(u32, String),
        Attended(u32, u32),
        T38(u32),
        Follow(u32, String),
        FaxStop,
    }

    #[derive(Default)]
    struct Mock {
        acts: RefCell<Vec<Act>>,
        next: Cell<u32>,
        legs: u8,
    }

    impl Mock {
        fn log(&self, a: Act) {
            self.acts.borrow_mut().push(a);
        }
        fn take(&self) -> Vec<Act> {
            core::mem::take(&mut self.acts.borrow_mut())
        }
    }

    impl Fxs for Mock {
        fn lines(&self) -> u8 {
            1
        }
        async fn next_event(&self) -> FxsEvent {
            core::future::pending().await
        }
        fn off_hook(&self, _: Line) -> bool {
            false
        }
        async fn set_tone(&self, _: Line, tone: Option<Tone>) -> Result<(), FxsError> {
            self.log(Act::Tone(tone));
            Ok(())
        }
        async fn set_ringing(
            &self,
            _: Line,
            on: bool,
            cid: Option<CallerId<'_>>,
        ) -> Result<(), FxsError> {
            self.log(Act::Ringing(
                on,
                cid.map(|c| format!("{} {}", c.name, c.number)),
            ));
            Ok(())
        }
        async fn send_caller_id(&self, _: Line, cid: CallerId<'_>) -> Result<(), FxsError> {
            self.log(Act::Cid(cid.number.into()));
            Ok(())
        }
        async fn play(&self, _: Line, _: &[u8]) -> Result<(), FxsError> {
            Ok(())
        }
        fn set_led(&self, _: Line, _: bool) {}
    }

    impl LineMedia for Mock {
        async fn start_media(&self, line: Line, cfg: MediaConfig) -> Result<(), MediaError> {
            self.start_leg(line, 0, cfg).await
        }
        async fn stop_media(&self, line: Line) -> Result<(), MediaError> {
            self.stop_leg(line, 0).await
        }
        async fn set_media_mode(&self, _: Line, mode: MediaMode) -> Result<(), MediaError> {
            self.log(Act::Mode(mode));
            Ok(())
        }
        async fn send_rtp(&self, _: Line, _: &[u8]) -> Result<(), MediaError> {
            Ok(())
        }
        async fn recv_rtp(&self, _: Line, _: &mut [u8]) -> usize {
            core::future::pending().await
        }
        fn legs(&self) -> u8 {
            self.legs
        }
        async fn start_leg(&self, _: Line, leg: u8, _: MediaConfig) -> Result<(), MediaError> {
            self.log(Act::StartLeg(leg));
            Ok(())
        }
        async fn stop_leg(&self, _: Line, leg: u8) -> Result<(), MediaError> {
            self.log(Act::StopLeg(leg));
            Ok(())
        }
        async fn fax_stop(&self, _: Line) -> Result<(), MediaError> {
            self.log(Act::FaxStop);
            Ok(())
        }
    }

    impl Sip for Mock {
        fn call(&self, _: AccountId, target: &str, _: MediaOffer) -> Result<CallId, SipError> {
            self.log(Act::Call(target.into()));
            self.next.set(self.next.get() + 1);
            Ok(CallId(100 + self.next.get()))
        }
        fn ring(&self, id: CallId) -> Result<(), SipError> {
            self.log(Act::Ring(id.0));
            Ok(())
        }
        fn answer(&self, id: CallId, _: MediaOffer) -> Result<Option<Media>, SipError> {
            self.log(Act::Answer(id.0));
            Ok(Some(media()))
        }
        fn reject(&self, id: CallId, status: u16) -> Result<(), SipError> {
            self.log(Act::Reject(id.0, status));
            Ok(())
        }
        fn hangup(&self, id: CallId) -> Result<(), SipError> {
            self.log(Act::Hangup(id.0));
            Ok(())
        }
        fn hold(&self, id: CallId) -> Result<(), SipError> {
            self.log(Act::Hold(id.0));
            Ok(())
        }
        fn resume(&self, id: CallId) -> Result<(), SipError> {
            self.log(Act::Resume(id.0));
            Ok(())
        }
        fn transfer(&self, id: CallId, target: &str) -> Result<(), SipError> {
            self.log(Act::Transfer(id.0, target.into()));
            Ok(())
        }
        fn transfer_attended(&self, id: CallId, consult: CallId) -> Result<(), SipError> {
            self.log(Act::Attended(id.0, consult.0));
            Ok(())
        }
        fn request_t38(&self, id: CallId) -> Result<(), SipError> {
            self.log(Act::T38(id.0));
            Ok(())
        }
        fn follow_refer(
            &self,
            from: CallId,
            target: &str,
            _: Option<String>,
            _: Option<String>,
            _: MediaOffer,
        ) -> Result<CallId, SipError> {
            self.log(Act::Follow(from.0, target.into()));
            self.next.set(self.next.get() + 1);
            Ok(CallId(100 + self.next.get()))
        }
    }

    const L: Line = Line(0);

    fn answer() -> CallEvent {
        CallEvent::Answered {
            media: media(),
            name: String::new(),
        }
    }

    fn ringing() -> CallEvent {
        CallEvent::Progress {
            media: None,
            early_media: false,
            name: String::new(),
        }
    }

    fn media() -> Media {
        Media {
            remote_rtp: "192.0.2.9:4000".parse().unwrap(),
            codec: Codec::Pcmu,
            tx_pt: 0,
            rx_pt: 0,
            telephone_event_tx_pt: Some(101),
            telephone_event_rx_pt: Some(101),
            coin_events: false,
            ptime_ms: 20,
            annexb: false,
            ilbc_30ms: false,
            send: true,
            recv: true,
            srtp: None,
        }
    }

    struct T {
        mock: Mock,
        pump: PumpCtl,
        fsm: LineFsm,
    }

    impl T {
        fn new(legs: u8) -> T {
            let mut t = T {
                mock: Mock {
                    legs,
                    ..Default::default()
                },
                pump: PumpCtl::default(),
                fsm: LineFsm::new(L, legs, true),
            };
            t.go(Input::Config(LineConfig {
                provisioned: true,
                ready: true,
                dial_plan: DialPlan::compile("2xx").ok(),
                codecs: alloc::vec![Codec::Pcmu],
                features: Features::default(),
                local_ip: Some(Ipv4Addr::new(192, 0, 2, 1)),
            }));
            t
        }

        fn go(&mut self, input: Input) -> Vec<Act> {
            let clock = || Some((7, 4, 12, 30));
            let cx = Ctx {
                fxs: &self.mock,
                sip: &self.mock,
                pump: &self.pump,
                random: |b| b.fill(7),
                clock: &clock,
            };
            block_on(self.fsm.handle(&cx, input));
            self.mock.take()
        }

        fn fxs(&mut self, ev: FxsEvent) -> Vec<Act> {
            self.go(Input::Fxs(ev))
        }

        fn ev(&mut self, id: u32, ev: CallEvent) -> Vec<Act> {
            self.go(Input::Call(CallId(id), ev))
        }

        fn dial(&mut self, digits: &[u8]) -> Vec<Act> {
            let mut out = Vec::new();
            for &d in digits {
                out.extend(self.fxs(FxsEvent::Digit(L, d)));
            }
            out
        }

        fn incoming(&mut self, id: u32, number: &str) -> Vec<Act> {
            self.go(Input::Incoming {
                call: CallId(id),
                caller: CallerInfo {
                    name: "Alice".into(),
                    number: number.into(),
                    uri: String::new(),
                },
                replaces: None,
            })
        }

        /// An answered outgoing call to 2xx: returns its id.
        fn talking(&mut self) -> u32 {
            self.fxs(FxsEvent::OffHook(L));
            self.dial(&[2, 0, 0]);
            self.ev(101, answer());
            101
        }

        fn leg(&self, leg: usize) -> bool {
            self.pump.legs.borrow()[leg].is_some()
        }
    }

    #[test]
    fn outgoing_call() {
        let mut t = T::new(1);
        assert_eq!(t.fxs(FxsEvent::OffHook(L)), [Act::Tone(Some(Tone::Dial))]);
        // `2xx` is complete after three digits.
        assert_eq!(
            t.dial(&[2, 0, 0]),
            [Act::Tone(None), Act::Call("200".into())]
        );
        assert_eq!(t.ev(101, ringing()), [Act::Tone(Some(Tone::Ringback))]);
        assert_eq!(t.ev(101, answer()), [Act::Tone(None), Act::StartLeg(0)]);
        assert!(t.leg(0));
        assert_eq!(
            t.fxs(FxsEvent::OnHook(L)),
            [Act::Tone(None), Act::Hangup(101), Act::StopLeg(0)]
        );
        assert!(!t.leg(0));
        assert!(t.fsm.idle());
    }

    #[test]
    fn unmatched_digits_and_timeouts() {
        let mut t = T::new(1);
        t.fxs(FxsEvent::OffHook(L));
        assert_eq!(t.dial(&[9]), [Act::Tone(None), Act::Call("9".into())]);
        t.fxs(FxsEvent::OnHook(L));

        t.fxs(FxsEvent::OffHook(L));
        t.dial(&[2, 0]);
        assert_eq!(t.go(Input::Timeout), [Act::Tone(Some(Tone::Reorder))]);
        t.fxs(FxsEvent::OnHook(L));

        t.fxs(FxsEvent::OffHook(L));
        assert_eq!(
            t.go(Input::Timeout),
            [Act::Tone(Some(Tone::OffHookWarning))]
        );
        assert_eq!(t.fsm.deadline(), None);
    }

    #[test]
    fn no_dial_plan_never_dials() {
        let mut t = T::new(1);
        let mut cfg = t.fsm.cfg.clone();
        cfg.dial_plan = None;
        t.go(Input::Config(cfg));
        t.fxs(FxsEvent::OffHook(L));
        assert_eq!(t.dial(&[2, 0, 0]), [Act::Tone(None)]);
        assert_eq!(t.dial(&[2, 11]), []);
        assert_eq!(t.go(Input::Timeout), [Act::Tone(Some(Tone::Reorder))]);
    }

    #[test]
    fn busy_tone() {
        let mut t = T::new(1);
        t.fxs(FxsEvent::OffHook(L));
        t.dial(&[2, 1, 1]);
        assert_eq!(
            t.ev(101, CallEvent::Ended(EndCause::Busy)),
            [Act::Tone(Some(Tone::Busy))]
        );
    }

    #[test]
    fn unprovisioned_and_unregistered() {
        let mut t = T::new(1);
        let mut cfg = t.fsm.cfg.clone();
        cfg.provisioned = false;
        t.go(Input::Config(cfg.clone()));
        assert_eq!(t.fxs(FxsEvent::OffHook(L)), []);
        assert_eq!(t.fsm.announcing(), Some(Ipv4Addr::new(192, 0, 2, 1)));
        t.fxs(FxsEvent::OnHook(L));
        assert_eq!(t.fsm.announcing(), None);

        cfg.provisioned = true;
        cfg.ready = false;
        t.go(Input::Config(cfg));
        assert_eq!(
            t.fxs(FxsEvent::OffHook(L)),
            [Act::Tone(Some(Tone::Reorder))]
        );
    }

    #[test]
    fn incoming_call() {
        let mut t = T::new(1);
        assert_eq!(
            t.incoming(7, "1001"),
            [Act::Ring(7), Act::Ringing(true, Some("Alice 1001".into()))]
        );
        assert_eq!(
            t.fxs(FxsEvent::OffHook(L)),
            [
                Act::Ringing(false, None),
                Act::Tone(None),
                Act::Answer(7),
                Act::StartLeg(0)
            ]
        );
        assert_eq!(
            t.fxs(FxsEvent::Fax(L, crate::FaxSignal::Ced)),
            [Act::Mode(MediaMode::Fax), Act::T38(7)]
        );
        assert_eq!(
            t.ev(7, CallEvent::Ended(EndCause::RemoteHangup)),
            [Act::Tone(Some(Tone::Reorder)), Act::StopLeg(0)]
        );
        // Busy while off hook.
        assert_eq!(t.incoming(8, "1002"), [Act::Reject(8, 486)]);
    }

    #[test]
    fn fax_switches_to_t38() {
        let mut t = T::new(1);
        t.incoming(7, "1001");
        t.fxs(FxsEvent::OffHook(L));
        let cng = FxsEvent::Fax(L, crate::FaxSignal::Cng);
        assert_eq!(t.fxs(cng), [Act::Mode(MediaMode::Fax), Act::T38(7)]);
        // Refused: G.711 carries the fax, and we ask only once.
        assert_eq!(t.ev(7, CallEvent::T38Refused(488)), []);
        assert_eq!(t.fxs(cng), []);

        let relay = opendeskphone_sip_core::call::T38Media {
            remote: "192.0.2.9:4002".parse().unwrap(),
            version: 0,
            max_bit_rate: 14400,
            max_datagram: 400,
            redundancy: opendeskphone_sip_core::call::T38Redundancy::Redundancy,
            transferred_tcf: true,
        };
        assert_eq!(t.ev(7, CallEvent::T38(relay)), [Act::StopLeg(0)]);
        assert_eq!(
            *t.pump.fax.borrow(),
            Some(FaxRelay {
                slot: 0,
                media: relay
            })
        );
        assert!(t.pump.legs.borrow()[0].is_none());
        // Back to audio after the fax.
        assert_eq!(
            t.ev(7, CallEvent::Media(media())),
            [Act::FaxStop, Act::StartLeg(0)]
        );
        assert!(t.pump.fax.borrow().is_none());
        assert!(t.pump.legs.borrow()[0].is_some());
    }

    #[test]
    fn caller_gives_up() {
        let mut t = T::new(1);
        t.incoming(7, "1001");
        assert_eq!(
            t.ev(
                7,
                CallEvent::Ended(EndCause::Canceled {
                    answered_elsewhere: false
                })
            ),
            [Act::Ringing(false, None)]
        );
        assert!(t.fsm.idle());
    }

    #[test]
    fn call_waiting() {
        let mut t = T::new(1);
        let a = t.talking();
        // A waiting caller gives up: the alert stops.
        assert_eq!(
            t.incoming(9, "1003"),
            [Act::Ring(9), Act::Cid("1003".into())]
        );
        assert_eq!(
            t.ev(
                9,
                CallEvent::Ended(EndCause::Canceled {
                    answered_elsewhere: false
                })
            ),
            [Act::Tone(None)]
        );
        assert_eq!(
            t.incoming(8, "1002"),
            [Act::Ring(8), Act::Cid("1002".into())]
        );
        // Answer the waiting call; the first is held.
        assert_eq!(
            t.fxs(FxsEvent::Flash(L)),
            [
                Act::Hold(a),
                Act::Tone(None),
                Act::Answer(8),
                Act::StopLeg(0),
                Act::StartLeg(0)
            ]
        );
        // Back to the first.
        assert_eq!(
            t.fxs(FxsEvent::Flash(L)),
            [
                Act::Hold(8),
                Act::Tone(None),
                Act::Resume(a),
                Act::StopLeg(0),
                Act::StartLeg(0)
            ]
        );
        // Hang up on the first: the bell rings for the held one.
        assert_eq!(
            t.fxs(FxsEvent::OnHook(L)),
            [
                Act::Tone(None),
                Act::Hangup(a),
                Act::Ringing(true, Some("Alice 1002".into())),
                Act::StopLeg(0)
            ]
        );
        assert_eq!(
            t.fxs(FxsEvent::OffHook(L)),
            [
                Act::Ringing(false, None),
                Act::Tone(None),
                Act::Resume(8),
                Act::StartLeg(0)
            ]
        );
    }

    #[test]
    fn call_waiting_while_ringing_out() {
        let mut t = T::new(1);
        t.fxs(FxsEvent::OffHook(L));
        t.dial(&[2, 0, 0]);
        t.incoming(9, "1003");
        // The alert keeps the line over ringback.
        assert_eq!(t.ev(101, ringing()), []);
        let gone = CallEvent::Ended(EndCause::Canceled {
            answered_elsewhere: false,
        });
        assert_eq!(t.ev(9, gone.clone()), [Act::Tone(Some(Tone::Ringback))]);
        t.incoming(8, "1002");
        assert_eq!(t.ev(101, answer()), [Act::StartLeg(0)]);
        assert_eq!(t.ev(8, gone), [Act::Tone(None)]);
    }

    #[test]
    fn held_call_ends_during_consultation() {
        let mut t = T::new(1);
        let a = t.talking();
        t.fxs(FxsEvent::Flash(L));
        t.dial(&[2, 5, 0]);
        t.ev(102, ringing());
        // Ringback goes on.
        assert_eq!(t.ev(a, CallEvent::Ended(EndCause::RemoteHangup)), []);

        t.ev(102, answer());
        t.fxs(FxsEvent::Flash(L));
        t.dial(&[2, 6, 0]);
        // The consultation itself ends.
        assert_eq!(
            t.ev(103, CallEvent::Ended(EndCause::Busy)),
            [Act::Tone(Some(Tone::Busy))]
        );
    }

    #[test]
    fn hold_and_resume() {
        let mut t = T::new(1);
        let a = t.talking();
        assert_eq!(
            t.fxs(FxsEvent::Flash(L)),
            [
                Act::Hold(a),
                Act::Tone(Some(Tone::RecallDial)),
                Act::StopLeg(0)
            ]
        );
        assert_eq!(
            t.fxs(FxsEvent::Flash(L)),
            [Act::Tone(None), Act::Resume(a), Act::StartLeg(0)]
        );
    }

    #[test]
    fn blind_transfer() {
        let mut t = T::new(1);
        let a = t.talking();
        t.fxs(FxsEvent::Flash(L));
        assert_eq!(
            t.dial(&[2, 5, 0]),
            [Act::Tone(None), Act::Call("250".into())]
        );
        t.ev(102, ringing());
        assert_eq!(
            t.fxs(FxsEvent::OnHook(L)),
            [
                Act::Tone(None),
                Act::Transfer(a, "250".into()),
                Act::Hangup(102)
            ]
        );
        // The transferred call ends without ringing the phone.
        assert_eq!(t.ev(a, CallEvent::Ended(EndCause::Transferred)), []);
        assert!(t.fsm.idle());
    }

    #[test]
    fn attended_transfer_and_failure() {
        let mut t = T::new(1);
        let a = t.talking();
        t.fxs(FxsEvent::Flash(L));
        t.dial(&[2, 5, 0]);
        t.ev(102, answer());
        assert_eq!(
            t.fxs(FxsEvent::OnHook(L)),
            [Act::Tone(None), Act::Attended(a, 102), Act::StopLeg(0)]
        );
        // The transfer fails: drop the consultation, ring for the held call.
        assert_eq!(
            t.ev(a, CallEvent::TransferFailed(603)),
            [Act::Hangup(102), Act::Ringing(true, Some(" 200".into()))]
        );
    }

    #[test]
    fn consult_and_swap_without_mixing() {
        let mut t = T::new(1);
        let a = t.talking();
        t.fxs(FxsEvent::Flash(L));
        t.dial(&[2, 5, 0]);
        // Flash while the consultation rings: drop it, back to the first.
        assert_eq!(
            t.fxs(FxsEvent::Flash(L)),
            [
                Act::Hangup(102),
                Act::Tone(None),
                Act::Resume(a),
                Act::StartLeg(0)
            ]
        );
        t.fxs(FxsEvent::Flash(L));
        t.dial(&[2, 6, 0]);
        t.ev(103, answer());
        // One leg only: flash swaps.
        assert_eq!(
            t.fxs(FxsEvent::Flash(L)),
            [
                Act::Hold(103),
                Act::Tone(None),
                Act::Resume(a),
                Act::StopLeg(0),
                Act::StartLeg(0)
            ]
        );
    }

    #[test]
    fn three_way() {
        let mut t = T::new(2);
        let a = t.talking();
        t.fxs(FxsEvent::Flash(L));
        t.dial(&[2, 5, 0]);
        t.ev(102, answer());
        assert_eq!(
            t.fxs(FxsEvent::Flash(L)),
            [
                Act::Resume(a),
                Act::StopLeg(0),
                Act::StartLeg(0),
                Act::StartLeg(1)
            ]
        );
        assert!(t.leg(0) && t.leg(1));
        // Flash drops the last party.
        assert_eq!(
            t.fxs(FxsEvent::Flash(L)),
            [Act::Hangup(102), Act::StopLeg(1)]
        );
        assert!(t.leg(0) && !t.leg(1));
    }

    #[test]
    fn three_way_party_leaves() {
        let mut t = T::new(2);
        let a = t.talking();
        t.fxs(FxsEvent::Flash(L));
        t.dial(&[2, 5, 0]);
        t.ev(102, answer());
        t.fxs(FxsEvent::Flash(L));
        assert_eq!(
            t.ev(a, CallEvent::Ended(EndCause::RemoteHangup)),
            [Act::StopLeg(0), Act::StartLeg(0), Act::StopLeg(1)]
        );
        assert_eq!(t.fsm.view().call.as_deref(), Some("250"));
    }

    #[test]
    fn referred_away() {
        let mut t = T::new(1);
        let a = t.talking();
        let refer = CallEvent::Referred {
            target: "sip:300@pbx".into(),
            replaces: None,
            referred_by: None,
        };
        assert_eq!(
            t.ev(a, refer),
            [Act::Follow(a, "sip:300@pbx".into()), Act::StopLeg(0)]
        );
        // The new call takes the line.
        assert_eq!(t.ev(102, answer()), [Act::Tone(None), Act::StartLeg(0)]);
    }
}
