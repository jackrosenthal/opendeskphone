//! Call policy: DND, forwarding, call waiting, auto-answer, hold,
//! transfer, and conference, and the commands of
//! [`opendeskphone_state::Domain::Calls`].

use super::config::EventAction;
use super::media::{MediaEvent, RingRequest};
use super::{Phone, Rec, Timer};
use crate::util::{self, SipUri};
use crate::{CallEvent, CallId, Dial, Incoming, Media, MediaOffer, ServerEvent, SipError};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;
use opendeskphone_state::{
    AccountId, AudioPath, Call, CallLog, CallLogEntry, CallLogKind, CallState, Calls, Command,
    CommandError, CommandResult, Direction, EndCause, Envelope, Event, Features, ForwardKind, Keys,
    Party, Presence, Reply, Tone, clock,
};

fn invalid(s: impl Into<String>) -> CommandError {
    CommandError::Invalid(s.into())
}

/// `state` says what a [`SipError::BadState`] means for the command.
fn failed(e: SipError, state: &str) -> CommandError {
    match e {
        SipError::NoSuchCall => invalid("no such call"),
        SipError::NoSuchAccount => invalid("no such account"),
        SipError::BadState => invalid(state),
        SipError::BadUri(m) => invalid(m),
        SipError::Media(m) | SipError::Stack(m) => CommandError::Failed(m),
        SipError::Timeout => CommandError::Failed("no response".into()),
    }
}

const NOT_RINGING: &str = "the call is not ringing";
const NOT_CONNECTED: &str = "the call is not connected";

fn held_state(local: bool, remote: bool) -> CallState {
    if local || remote {
        CallState::Held { local, remote }
    } else {
        CallState::Active
    }
}

impl Phone<'_> {
    // ---------------------------------------------------------- helpers

    fn set_call(&self, id: CallId, f: impl FnOnce(&mut Call)) {
        self.store.update::<Calls, _>(|c| {
            if let Some(call) = c.get_mut(id) {
                f(call);
            }
        });
    }

    fn focus(&self, id: Option<CallId>) {
        self.store.update::<Calls, _>(|c| c.focused = id);
    }

    fn live_calls(&self) -> usize {
        self.store.get::<Calls>().live().count()
    }

    fn local_media(&self, rtp_port: u16) -> MediaOffer {
        let available = self.media.codecs();
        let prefs: Vec<_> = self
            .cfg
            .codecs
            .iter()
            .filter(|p| available.contains(&p.codec))
            .collect();
        MediaOffer {
            local_rtp: core::net::SocketAddr::from(([0, 0, 0, 0], rtp_port)),
            codecs: prefs.iter().map(|p| p.codec).collect(),
            ptime_ms: prefs.first().map_or(20, |p| p.ptime.min(255) as u8),
            t38: false,
        }
    }

    /// Pushes a negotiated stream to the media engine and the store.
    fn apply_media(&self, id: CallId, n: &Media) {
        if let Err(e) = self.media.start(id, n) {
            log::warn!("sip: media start failed for call {}: {e}", id.0);
        }
        self.set_call(id, |call| {
            call.codec = Some(n.codec);
            call.srtp = n.srtp.is_some();
        });
        self.refresh_connect();
    }

    /// Tells the media engine which streams feed the audio path.
    fn refresh_connect(&self) {
        let live = |id: &CallId| {
            self.ua
                .status(*id)
                .is_some_and(|s| !s.ended && s.media && !s.local_hold)
        };
        let list: Vec<CallId> = if self.conference.len() >= 2 {
            self.conference.iter().copied().filter(live).collect()
        } else {
            self.store
                .get::<Calls>()
                .focused
                .filter(live)
                .into_iter()
                .collect()
        };
        self.media.connect(&list);
    }

    /// A server event carried on a call's INVITE or on an INFO in its
    /// dialog, passed on for apps.
    fn emit_push(&self, ev: ServerEvent, call: CallId) {
        log::info!(
            "sip: event {} on {} for call {}",
            ev.name,
            ev.method,
            call.0
        );
        self.store.emit(Event::CallPush {
            name: ev.name,
            kind: ev.kind,
            data: ev.data,
            method: ev.method,
            call,
        });
    }

    /// What the configuration says to do with an incoming call by the
    /// event name it carries.  Stock's phone side reads the name from
    /// `X-Event-Name`, `X-Digium-Event-Name`, or
    /// `X-Digium-AppServer-Event-Name` (not from `X-Event-Type`).
    fn event_action(&self, headers: &[(String, String)]) -> Option<EventAction> {
        [
            "X-Event-Name",
            "X-Digium-Event-Name",
            "X-Digium-AppServer-Event-Name",
        ]
        .iter()
        .filter_map(|n| Self::header(headers, n))
        .find_map(|name| {
            self.cfg
                .events
                .iter()
                .find(|(id, _)| id == name.trim())
                .map(|(_, a)| *a)
        })
    }

    /// Ends a call on the phone's side: media, state, call log, focus,
    /// and the ringer.
    fn end_call(&mut self, id: CallId, cause: EndCause) {
        let Some(call) = self.store.get::<Calls>().get(id).cloned() else {
            return;
        };
        if call.state.is_ended() {
            return;
        }
        let outgoing = call.direction == Direction::Outgoing;
        let answered = call.connected_mono_ms.is_some();
        self.media.close(id);
        self.media.ring(None);
        match cause {
            EndCause::Busy => self.media.tone(Some(Tone::Busy)),
            EndCause::Failed { .. } if outgoing && !answered => {
                self.media.tone(Some(Tone::Reorder))
            }
            _ => self.media.tone(None),
        }
        if self.conference.contains(&id) {
            let rest: Vec<CallId> = self.conference.drain(..).filter(|c| *c != id).collect();
            for r in rest {
                self.set_call(r, |c| c.in_conference = false);
            }
        }
        let mut snapshot = None;
        self.store.update::<Calls, _>(|calls| {
            if let Some(call) = calls.get_mut(id) {
                call.state = CallState::Ended(cause.clone());
                call.in_conference = false;
                snapshot = Some(call.clone());
            }
            if calls.focused == Some(id) {
                // Prefer a ringing or active call, else any live one.
                let next = calls
                    .live()
                    .find(|c| matches!(c.state, CallState::Active | CallState::Ringing))
                    .map(|c| c.id)
                    .or_else(|| calls.live().next().map(|c| c.id));
                calls.focused = next;
            }
        });
        // An app's hidden call is not logged.
        if let Some(call) = snapshot {
            if !call.hidden {
                let kind = match (outgoing, answered) {
                    (true, _) => CallLogKind::Placed,
                    (false, true) => CallLogKind::Received,
                    (false, false) => CallLogKind::Missed,
                };
                let duration = call
                    .connected_mono_ms
                    .map(|c| (clock::mono_ms().saturating_sub(c) / 1000) as u32)
                    .unwrap_or(0);
                self.store.update::<CallLog, _>(|log| {
                    log.push(CallLogEntry {
                        id: 0,
                        kind,
                        party: call.remote.clone(),
                        account: call.account,
                        start_unix: call.started_unix,
                        duration_secs: duration,
                    })
                });
            }
            self.store.emit(Event::CallEnded { call });
        }
        self.after(
            Duration::from_secs(self.cfg.ended_linger_secs as u64),
            Timer::Linger { call: id },
        );
        // If the user was left with other calls ringing, keep them ringing.
        let calls = self.store.get::<Calls>();
        if let Some(r) = calls.ringing().next().map(|c| c.id) {
            let busy = calls.live().any(|c| c.id != r && c.state.is_established());
            self.media.ring(Some(RingRequest {
                call: r,
                alert_info: self
                    .calls
                    .get(&r)
                    .map(|c| c.alert_info.clone())
                    .unwrap_or_default(),
                call_waiting: busy,
            }));
        }
        self.refresh_connect();
        self.sync_keys();
    }

    pub(super) fn on_linger(&mut self, id: CallId) {
        let calls = self.store.get::<Calls>();
        if calls.get(id).is_none_or(|c| !c.state.is_ended()) {
            return;
        }
        self.calls.remove(&id);
        let mut idle = false;
        self.store.update::<Calls, _>(|c| {
            c.calls.retain(|x| x.id != id);
            idle = c.is_idle();
        });
        if idle {
            self.media.tone(None);
        }
        self.sync_keys();
    }

    // --------------------------------------------------------- incoming

    pub(super) fn on_incoming(&mut self, inc: Incoming) {
        let id = inc.call;
        let features = self.store.get::<Features>();
        // A call that carries a server event the configuration names
        // (stock `<events>`): an app's call, an auto-answer, or a refusal.
        let action = self.event_action(&inc.headers);
        if action == Some(EventAction::Reject) {
            let _ = self.ua.reject(id, 603);
            return;
        }
        let hidden = action == Some(EventAction::App);
        // A replacement (attended transfer, pickup) bypasses DND and busy.
        if inc.replaces.is_none() && !hidden {
            if !features.forward.always.is_empty() {
                let _ = self.ua.redirect(id, &features.forward.always);
                return;
            }
            if features.dnd {
                let _ = self.ua.reject(id, 486);
                return;
            }
            let live = self.live_calls();
            if live > 0
                && (!self.cfg.call_waiting || !features.call_waiting || live >= self.cfg.max_calls)
            {
                let _ = if features.forward.busy.is_empty() {
                    self.ua.reject(id, 486)
                } else {
                    self.ua.redirect(id, &features.forward.busy)
                };
                return;
            }
        }
        let rtp_port = match self.media.open(id) {
            Ok(p) => p,
            Err(e) => {
                log::warn!("sip: no media for an incoming call: {e}");
                let _ = self.ua.reject(id, 480);
                return;
            }
        };
        // Refuse now what cannot be answered later.
        match self.ua.offer_acceptable(id, &self.local_media(rtp_port)) {
            Ok(()) => {}
            Err(SipError::Media(e)) => {
                log::info!("sip: refusing a call: {e}");
                self.media.close(id);
                let _ = self.ua.reject(id, 488);
                return;
            }
            // Gone already (a CANCEL).
            Err(_) => {
                self.media.close(id);
                return;
            }
        }
        if let Err(e) = self.ua.ring(id) {
            log::debug!("sip: ringing: {e:?}");
        }
        let call_info = inc.call_info.to_ascii_lowercase();
        let lower_alert = inc.alert_info.to_ascii_lowercase();
        let wants_auto = action == Some(EventAction::AutoAnswer)
            || call_info.contains("answer-after=0")
            || lower_alert.contains("auto answer")
            || lower_alert.contains("autoanswer")
            || lower_alert.contains("ring answer")
            || lower_alert.contains("intercom");
        let party = Party {
            name: inc.caller.name,
            number: inc.caller.number,
            uri: inc.caller.uri,
        };
        let mut call = Call::new(id, inc.account, Direction::Incoming, party);
        call.sip_call_id = inc.sip_call_id;
        call.auto_answer = wants_auto && self.cfg.allow_auto_answer;
        call.paging = lower_alert.contains("paging") || call_info.contains("paging");
        call.hidden = hidden;
        let auto = call.auto_answer;
        self.calls.insert(
            id,
            Rec {
                rtp_port,
                alert_info: inc.alert_info.clone(),
            },
        );
        let others = self.live_calls() > 0;
        self.store.update::<Calls, _>(|c| {
            c.calls.push(call);
            if !hidden && (c.focused.is_none() || c.focused().is_none_or(|f| f.state.is_ended())) {
                c.focused = Some(id);
            }
        });
        if hidden {
            // The app that observes the event answers or rejects it; the
            // user is not alerted.
            if let Some(ev) = inc.event {
                self.emit_push(ev, id);
            }
            self.sync_keys();
            return;
        }
        self.store.emit(Event::IncomingCall { call: id });
        // A server event that arrives as a call (e.g., voicemail
        // playback): apps that observe it get the call to answer.
        if let Some(ev) = inc.event {
            self.emit_push(ev, id);
        }
        self.sync_keys();
        if let Some(old) = inc.replaces {
            // The replacement takes over the old call's place at once.
            if self.answer(id, None).is_ok() {
                let _ = self.ua.hangup(old);
                self.end_call(old, EndCause::Transferred);
            }
            return;
        }
        if auto && !others {
            let _ = self.answer(id, Some(AudioPath::Speaker));
            return;
        }
        self.media.ring(Some(RingRequest {
            call: id,
            alert_info: inc.alert_info,
            call_waiting: others,
        }));
        if !features.forward.no_answer.is_empty() {
            let secs = if features.forward.no_answer_secs > 0 {
                features.forward.no_answer_secs
            } else {
                self.cfg.no_answer_secs
            };
            self.after(
                Duration::from_secs(secs as u64),
                Timer::NoAnswer { call: id },
            );
        }
    }

    pub(super) fn on_no_answer(&mut self, id: CallId) {
        let target = self.store.get::<Features>().forward.no_answer.clone();
        if target.is_empty() || self.ua.status(id).is_none_or(|s| s.answered || s.ended) {
            return;
        }
        if self.ua.redirect(id, &target).is_ok() {
            self.end_call(id, EndCause::NoAnswer);
        }
    }

    fn answer(&mut self, id: CallId, path: Option<AudioPath>) -> CommandResult {
        let port = self
            .calls
            .get(&id)
            .map(|c| c.rtp_port)
            .ok_or_else(|| invalid("no such call"))?;
        let negotiated = self
            .ua
            .answer(id, self.local_media(port))
            .map_err(|e| failed(e, NOT_RINGING))?;
        self.hold_others(Some(id));
        self.media.ring(None);
        self.media.tone(None);
        if let Some(p) = path {
            self.media.request_path(p);
        }
        self.set_call(id, |call| {
            call.state = CallState::Active;
            call.connected_mono_ms = Some(clock::mono_ms());
        });
        self.focus(Some(id));
        if let Some(n) = negotiated {
            self.apply_media(id, &n);
        }
        self.sync_keys();
        Ok(Reply::Done)
    }

    fn reject(&mut self, id: CallId, code: u16) -> CommandResult {
        self.ua
            .reject(id, code)
            .map_err(|e| failed(e, NOT_RINGING))?;
        self.end_call(id, EndCause::Rejected);
        Ok(Reply::Done)
    }

    fn hangup(&mut self, id: CallId) -> CommandResult {
        if self
            .store
            .get::<Calls>()
            .get(id)
            .is_some_and(|c| c.state.is_ended())
        {
            return Ok(Reply::Done);
        }
        let s = self.ua.status(id).ok_or_else(|| invalid("no such call"))?;
        if s.ended {
            return Ok(Reply::Done);
        }
        if !s.answered && !s.outgoing {
            return self.reject(id, 486);
        }
        let _ = self.ua.hangup(id);
        self.end_call(id, EndCause::LocalHangup);
        Ok(Reply::Done)
    }

    // --------------------------------------------------------- outgoing

    fn pick_account(&self, wanted: Option<AccountId>) -> Result<AccountId, CommandError> {
        let accounts = self.cfg.accounts();
        match wanted {
            Some(id) => accounts
                .iter()
                .find(|a| a.id == id)
                .map(|a| a.id)
                .ok_or_else(|| invalid("no such account")),
            None => accounts
                .iter()
                .find(|a| self.ua.account(a.id).is_some_and(|s| s.registered))
                .or(accounts.first())
                .map(|a| a.id)
                .ok_or_else(|| invalid("no account is configured")),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dial(
        &mut self,
        target: &str,
        account: Option<AccountId>,
        path: Option<AudioPath>,
        replaces: Option<String>,
        referred_by: Option<String>,
        refer_from: Option<CallId>,
        headers: Vec<(String, String)>,
    ) -> Result<CallId, CommandError> {
        let account = self.pick_account(account)?;
        let uri = self
            .ua
            .dial_uri(account, target)
            .map_err(|e| failed(e, NOT_CONNECTED))?;
        if self.live_calls() >= self.cfg.max_calls {
            return Err(invalid("too many calls"));
        }
        let id = self.ua.next_call_id();
        let rtp_port = self.media.open(id).map_err(CommandError::Failed)?;
        self.hold_others(None);
        let dial = Dial {
            replaces,
            referred_by,
            refer_from,
            headers,
            ..Dial::new(account, target, self.local_media(rtp_port))
        };
        let sip_call_id = match self.ua.call(id, dial) {
            Ok(s) => s,
            Err(e) => {
                self.media.close(id);
                return Err(failed(e, NOT_CONNECTED));
            }
        };
        let number = SipUri::parse(&uri)
            .map(|u| util::percent_decode(&u.user))
            .unwrap_or_default();
        let mut call = Call::new(
            id,
            account,
            Direction::Outgoing,
            Party {
                name: String::new(),
                number,
                uri,
            },
        );
        call.sip_call_id = sip_call_id;
        self.calls.insert(
            id,
            Rec {
                rtp_port,
                alert_info: String::new(),
            },
        );
        self.store.update::<Calls, _>(|c| {
            c.calls.push(call);
            c.focused = Some(id);
        });
        if let Some(p) = path {
            self.media.request_path(p);
        }
        self.media.tone(None);
        self.sync_keys();
        Ok(id)
    }

    // ------------------------------------------------------ call events

    pub(super) fn on_call(&mut self, id: CallId, ev: CallEvent) {
        match ev {
            CallEvent::Proceeding => self.set_call(id, |call| {
                if call.state == CallState::Dialing {
                    call.state = CallState::Proceeding;
                }
            }),
            CallEvent::Progress {
                media,
                early_media,
                name,
            } => {
                if let Some(n) = media {
                    self.media.tone(None);
                    self.apply_media(id, &n);
                } else if !early_media {
                    self.media.tone(Some(Tone::Ringback));
                }
                self.set_call(id, |call| {
                    call.state = CallState::Ringback { early_media };
                    if call.remote.name.is_empty() {
                        call.remote.name = name;
                    }
                });
                self.sync_keys();
            }
            CallEvent::Answered { media, name } => {
                self.media.tone(None);
                self.apply_media(id, &media);
                self.set_call(id, |call| {
                    call.state = CallState::Active;
                    call.connected_mono_ms = Some(clock::mono_ms());
                    if call.remote.name.is_empty() {
                        call.remote.name = name;
                    }
                });
                self.sync_keys();
            }
            CallEvent::Media(n) => self.apply_media(id, &n),
            CallEvent::Hold { local, remote } => {
                self.set_call(id, |call| {
                    if call.state.is_established() && call.state != CallState::Transferring {
                        call.state = held_state(local, remote);
                    }
                });
                self.sync_keys();
            }
            CallEvent::Redirected { sip_call_id } => {
                self.set_call(id, |call| call.sip_call_id = sip_call_id)
            }
            CallEvent::Dtmf(digit) => self.store.emit(Event::DtmfReceived { call: id, digit }),
            CallEvent::Event(ev) => self.emit_push(ev, id),
            CallEvent::Referred {
                target,
                replaces,
                referred_by,
            } => {
                let account = self.store.get::<Calls>().get(id).map(|c| c.account);
                if let Err(e) = self.dial(
                    &target,
                    account,
                    None,
                    replaces,
                    referred_by,
                    Some(id),
                    Vec::new(),
                ) {
                    log::warn!("sip: cannot follow REFER: {e}");
                    self.ua.refer_failed(id);
                }
            }
            CallEvent::TransferFailed(_) => self.transfer_failed(id),
            // The phone never offers T.38.
            CallEvent::T38(_) | CallEvent::T38Refused(_) => {}
            CallEvent::Ended(cause) => self.end_call(id, cause),
        }
    }

    fn transferring(&self, id: CallId, consult: Option<CallId>) {
        self.set_call(id, |call| call.state = CallState::Transferring);
        if let Some(k) = consult {
            self.set_call(k, |call| call.transfer_of = Some(id));
        }
        self.sync_keys();
    }

    fn transfer_failed(&self, id: CallId) {
        let Some(s) = self.ua.status(id) else { return };
        self.set_call(id, |call| {
            if call.state == CallState::Transferring {
                call.state = held_state(s.local_hold, s.remote_hold);
            }
        });
        self.store.update::<Calls, _>(|calls| {
            for c in calls.calls.iter_mut().filter(|c| c.transfer_of == Some(id)) {
                c.transfer_of = None;
            }
        });
        self.sync_keys();
    }

    /// Holds every connected call except `keep` and the members of its
    /// conference.
    fn hold_others(&self, keep: Option<CallId>) {
        let conf = keep.is_some_and(|k| self.conference.contains(&k));
        let ids: Vec<CallId> = self
            .store
            .get::<Calls>()
            .calls
            .iter()
            .map(|c| c.id)
            .filter(|id| Some(*id) != keep && !(conf && self.conference.contains(id)))
            .filter(|id| {
                self.ua
                    .status(*id)
                    .is_some_and(|s| s.answered && !s.ended && !s.local_hold)
            })
            .collect();
        for id in ids {
            let _ = self.ua.hold(id);
        }
    }

    // ---------------------------------------------------------- commands

    pub(super) fn on_command(&mut self, env: Envelope) {
        let (command, responder) = env.split();
        let result = self.command(command);
        responder.reply(result);
    }

    fn established(&self, id: CallId) -> Result<(), CommandError> {
        match self.ua.status(id) {
            Some(s) if s.answered && !s.ended => Ok(()),
            Some(_) => Err(invalid(NOT_CONNECTED)),
            None => Err(invalid("no such call")),
        }
    }

    fn account_of(&self, id: CallId) -> Result<AccountId, CommandError> {
        self.store
            .get::<Calls>()
            .get(id)
            .map(|c| c.account)
            .ok_or_else(|| invalid("no such call"))
    }

    fn voicemail(&self, account: AccountId) -> String {
        self.cfg
            .accounts()
            .iter()
            .find(|a| a.id == account)
            .map(|a| a.voicemail_number.clone())
            .unwrap_or_default()
    }

    fn command(&mut self, command: Command) -> CommandResult {
        match command {
            Command::Dial {
                target,
                account,
                path,
            } => {
                self.last_dialed = Some((target.clone(), account));
                self.dial(&target, account, path, None, None, None, Vec::new())
                    .map(Reply::Call)
            }
            Command::DialWith {
                target,
                account,
                headers,
            } => {
                check_extra_headers(&headers)?;
                self.dial(&target, account, None, None, None, None, headers)
                    .map(Reply::Call)
            }
            Command::Redial => {
                let (target, account) = self
                    .last_dialed
                    .clone()
                    .ok_or_else(|| invalid("nothing to redial"))?;
                self.dial(&target, account, None, None, None, None, Vec::new())
                    .map(Reply::Call)
            }
            Command::DialVoicemail { account } => {
                let account = self.pick_account(account)?;
                let vm = self.voicemail(account);
                if vm.is_empty() {
                    return Err(invalid("no voicemail number is configured"));
                }
                self.dial(&vm, Some(account), None, None, None, None, Vec::new())
                    .map(Reply::Call)
            }
            Command::Answer { call, path } => self.answer(call, path),
            Command::Hangup { call } => self.hangup(call),
            Command::Reject { call, busy } => self.reject(call, if busy { 486 } else { 603 }),
            Command::Silence { call } => {
                self.account_of(call)?;
                self.media.ring(None);
                Ok(Reply::Done)
            }
            Command::Hold { call } => {
                self.established(call)?;
                self.ua
                    .hold(call)
                    .map(|_| Reply::Done)
                    .map_err(|e| failed(e, NOT_CONNECTED))
            }
            Command::Resume { call } => {
                self.established(call)?;
                self.hold_others(Some(call));
                self.focus(Some(call));
                self.ua
                    .resume(call)
                    .map(|_| Reply::Done)
                    .map_err(|e| failed(e, NOT_CONNECTED))
            }
            Command::Focus { call } => {
                let s = self
                    .ua
                    .status(call)
                    .ok_or_else(|| invalid("no such call"))?;
                self.focus(Some(call));
                if s.answered && !s.ended && s.local_hold {
                    self.hold_others(Some(call));
                    self.ua.resume(call).map_err(|e| failed(e, NOT_CONNECTED))?;
                }
                self.refresh_connect();
                Ok(Reply::Done)
            }
            Command::TransferBlind { call, target } => {
                self.ua
                    .transfer(call, &target)
                    .map_err(|e| failed(e, NOT_CONNECTED))?;
                self.transferring(call, None);
                Ok(Reply::Done)
            }
            Command::TransferAttended { call, consult } => {
                // The transferee calls the consulted party, replacing our
                // consultation dialog.
                self.ua
                    .transfer_attended(call, consult)
                    .map_err(|e| failed(e, NOT_CONNECTED))?;
                self.transferring(call, Some(consult));
                Ok(Reply::Done)
            }
            Command::Park { call } => {
                self.established(call)?;
                let account = self.account_of(call)?;
                let lot = self.cfg.park_extension.clone();
                if lot.is_empty() {
                    return Err(invalid("no parking extension is configured"));
                }
                if self.cfg.park_blind_transfer {
                    self.ua
                        .transfer(call, &lot)
                        .map_err(|e| failed(e, NOT_CONNECTED))?;
                    self.transferring(call, None);
                    return Ok(Reply::Done);
                }
                // Stock's other parking mode: call the parking extension
                // (the call to park goes on hold) and complete it as an
                // attended transfer.
                let consult = self.dial(&lot, Some(account), None, None, None, None, Vec::new())?;
                self.set_call(consult, |c| c.transfer_of = Some(call));
                Ok(Reply::Call(consult))
            }
            Command::SendToVoicemail { call } => {
                let account = self.account_of(call)?;
                let s = self
                    .ua
                    .status(call)
                    .ok_or_else(|| invalid("no such call"))?;
                let vm = self.voicemail(account);
                if s.answered {
                    if vm.is_empty() {
                        return Err(invalid("no voicemail number is configured"));
                    }
                    self.ua
                        .transfer(call, &vm)
                        .map_err(|e| failed(e, NOT_CONNECTED))?;
                    self.transferring(call, None);
                    Ok(Reply::Done)
                } else if vm.is_empty() {
                    self.reject(call, 486)
                } else {
                    self.ua
                        .redirect(call, &vm)
                        .map_err(|e| failed(e, NOT_RINGING))?;
                    self.end_call(call, EndCause::Rejected);
                    Ok(Reply::Done)
                }
            }
            Command::Conference { a, b } => {
                self.established(a)?;
                self.established(b)?;
                self.conference = vec![a, b];
                for id in [a, b] {
                    self.set_call(id, |c| c.in_conference = true);
                    if self.ua.status(id).is_some_and(|s| s.holding) {
                        self.ua.resume(id).map_err(|e| failed(e, NOT_CONNECTED))?;
                    }
                }
                self.focus(Some(a));
                self.refresh_connect();
                Ok(Reply::Done)
            }
            Command::SplitConference { keep } => {
                if !self.conference.contains(&keep) {
                    return Err(invalid("the call is not in the conference"));
                }
                let members = core::mem::take(&mut self.conference);
                for id in members {
                    self.set_call(id, |c| c.in_conference = false);
                    if id != keep {
                        let _ = self.ua.hold(id);
                    }
                }
                self.focus(Some(keep));
                self.refresh_connect();
                Ok(Reply::Done)
            }
            Command::Dtmf { call, digit } => {
                let digit = digit.to_ascii_uppercase();
                if !"0123456789*#ABCD".contains(digit) {
                    return Err(invalid("not a DTMF digit"));
                }
                let s = self
                    .ua
                    .status(call)
                    .ok_or_else(|| invalid("no such call"))?;
                if !s.media {
                    return Err(invalid("the call has no media"));
                }
                if s.dtmf_events {
                    self.media.send_dtmf(call, digit, 100);
                } else {
                    // No telephone-event agreed: SIP INFO.
                    self.ua
                        .info_dtmf(call, digit)
                        .map_err(|e| failed(e, NOT_CONNECTED))?;
                }
                Ok(Reply::Done)
            }
            Command::Pickup { blf_entry } => {
                let b = self
                    .cfg
                    .blf
                    .iter()
                    .find(|b| b.id == blf_entry)
                    .cloned()
                    .ok_or_else(|| invalid("no such BLF entry"))?;
                // Stock's implicit pickup action: the contact's primary
                // dial action with one more header.  The PBX's dialplan
                // turns the marked call into a pickup.
                let headers = vec![(
                    "X-Digium-Call-Feature".to_string(),
                    "feature_pickup".to_string(),
                )];
                self.dial(&b.number, Some(b.account), None, None, None, None, headers)
                    .map(Reply::Call)
            }
            Command::SetDnd { on } => {
                self.store.update::<Features, _>(|f| f.dnd = on);
                Ok(Reply::Done)
            }
            Command::SetForward {
                kind,
                target,
                no_answer_secs,
            } => {
                self.store.update::<Features, _>(|f| {
                    match kind {
                        ForwardKind::Always => f.forward.always = target,
                        ForwardKind::Busy => f.forward.busy = target,
                        ForwardKind::NoAnswer => f.forward.no_answer = target,
                    }
                    if let Some(s) = no_answer_secs {
                        f.forward.no_answer_secs = s;
                    }
                });
                Ok(Reply::Done)
            }
            Command::SetPresence { status, text } => {
                self.store.update::<Presence, _>(|p| {
                    p.own_status = status;
                    p.own_status_text = text;
                });
                self.publish_presence();
                Ok(Reply::Done)
            }
            Command::Reregister { account } => {
                let ids: Vec<AccountId> = match account {
                    Some(id) => vec![self.pick_account(Some(id))?],
                    None => self.cfg.accounts().iter().map(|a| a.id).collect(),
                };
                for id in ids {
                    self.ua.reregister(id);
                }
                Ok(Reply::Done)
            }
            Command::ClearCallLog => {
                self.store.update::<CallLog, _>(|l| {
                    l.entries.clear();
                    l.missed_unseen = 0;
                });
                Ok(Reply::Done)
            }
            Command::MarkMissedSeen => {
                self.store.update::<CallLog, _>(|l| l.missed_unseen = 0);
                Ok(Reply::Done)
            }
            Command::SetRapidDialPage { page } => {
                let mut ok = false;
                self.store.update::<Keys, _>(|k| {
                    if page < k.rapid_pages.max(1) {
                        k.rapid_page = page;
                        ok = true;
                    }
                });
                if !ok {
                    return Err(invalid("no such page"));
                }
                // Line keys that page follow, and the first page comes
                // back after a while when that is asked for.
                self.sync_keys();
                self.page_changes += 1;
                if page != 0 && self.cfg.blf_page_return_secs > 0 {
                    let generation = self.page_changes;
                    self.after(
                        Duration::from_secs(self.cfg.blf_page_return_secs as u64),
                        Timer::PageReturn { generation },
                    );
                }
                Ok(Reply::Done)
            }
            other => Err(invalid(format!("not a call command: {other:?}"))),
        }
    }

    // ------------------------------------------------------------- media

    pub(super) fn on_media(&mut self, ev: MediaEvent) {
        match ev {
            MediaEvent::Dtmf { call, digit } => {
                self.store.emit(Event::DtmfReceived { call, digit })
            }
            MediaEvent::Stats { call, stats } => self.set_call(call, |c| c.stats = stats),
            MediaEvent::RtpTimeout { call } => {
                let dead = self
                    .ua
                    .status(call)
                    .is_some_and(|s| s.answered && !s.ended && !s.local_hold && !s.remote_hold);
                if dead {
                    log::warn!("sip: call {}: no media; hanging up", call.0);
                    let _ = self.ua.hangup(call);
                    self.end_call(call, EndCause::Error("no audio from the far end".into()));
                }
            }
        }
    }

    /// Ends calls and un-registers.
    pub(super) async fn shutdown(&mut self) {
        let live: Vec<CallId> = self.store.get::<Calls>().live().map(|c| c.id).collect();
        for id in live {
            let _ = self.hangup(id);
        }
        self.ua.unregister_all();
        self.publish_accounts(true);
        // Give the BYEs and un-REGISTERs a moment to leave.
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// Headers of the INVITE that the stack or call control writes; an app
/// may not add its own.
const RESERVED_HEADERS: [&str; 24] = [
    "via",
    "from",
    "to",
    "call-id",
    "cseq",
    "contact",
    "max-forwards",
    "content-type",
    "content-length",
    "route",
    "record-route",
    "authorization",
    "proxy-authorization",
    "session-expires",
    "min-se",
    "supported",
    "require",
    "allow",
    "replaces",
    "referred-by",
    "user-agent",
    "expires",
    "www-authenticate",
    "proxy-authenticate",
];

/// Checks the extra INVITE headers an app asked for: header names must be
/// tokens that are not the stack's, and values a single line.
fn check_extra_headers(headers: &[(String, String)]) -> Result<(), CommandError> {
    // Stock passes up to 30.
    if headers.len() > 30 {
        return Err(invalid("too many headers"));
    }
    for (name, value) in headers {
        let token = !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-.!%*_+`'~".contains(&b));
        // Compact forms (one letter) are the stack's headers under another name.
        if !token
            || name.len() == 1
            || RESERVED_HEADERS.contains(&name.to_ascii_lowercase().as_str())
        {
            return Err(invalid(format!("the header {name:?} cannot be set")));
        }
        if value.len() > 512 || value.chars().any(|c| c.is_control()) {
            return Err(invalid(format!(
                "the value of {name} is not a single line of at most 512 bytes"
            )));
        }
    }
    Ok(())
}
