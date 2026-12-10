//! Calls on top of the stack's INVITE dialogs: offer and answer, hold,
//! T.38, transfer, session timers, and what the peer asks of a call.
//!
//! The dialog layer owns the signaling mechanics (transactions, CANCEL
//! races, ACK, authentication, target refresh, glare back-off); this file
//! reacts to its [`DialogState`] events and calls its dialog methods.

use crate::core::{CallRt, Core, Ev, Timer};
use crate::sdp::{self, Crypto, Direction as SdpDir, Sdp, SrtpPolicy, SrtpSuite};
use crate::t38::{self, T38Offer};
use crate::timer;
use crate::ua::Dial;
use crate::util::{self, NameAddr, SipUri};
use crate::{
    AccountId, CallEvent, CallId, Incoming, Media, MediaOffer, SrtpMode, T38Media, UaEvent,
};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::net::SocketAddr;
use core::time::Duration;
use opendeskphone_sip_core::call::{EndCause, InviteFailure, SipError};
use rsipstack::dialog::dialog::{Dialog, DialogState, TerminatedReason, TransactionHandle};
use rsipstack::dialog::invitation::InviteOption;
use rsipstack::dialog::invite_dialog::InviteDialog;
use rsipstack::sip::{Header, Method, Request, Response, StatusCode};
use rsipstack::transaction::transaction::{Transaction, TransactionEvent};

fn sdp_type() -> Header {
    Header::ContentType("application/sdp".to_string().into())
}

fn flatten<T>(r: rsipstack::Result<T>) -> Result<T, String> {
    r.map_err(|e| e.to_string())
}

fn stack(e: impl ToString) -> SipError {
    SipError::Stack(e.to_string())
}

/// The SRTP of the offers we make under `mode`.
fn offer_srtp(mode: SrtpMode) -> SrtpPolicy {
    match mode {
        SrtpMode::Off => SrtpPolicy::Off,
        SrtpMode::Optional | SrtpMode::Required => SrtpPolicy::Sdes,
    }
}

/// The SRTP of our answer to an offer under `mode`, if `mode` allows the
/// offer at all.
fn answer_srtp(mode: SrtpMode, secure: bool) -> Result<SrtpPolicy, String> {
    match (secure, mode) {
        (true, SrtpMode::Off) => Err("SRTP is off for this account".into()),
        (false, SrtpMode::Required) => Err("SRTP is required for this account".into()),
        (true, _) => Ok(SrtpPolicy::Sdes),
        (false, _) => Ok(SrtpPolicy::Off),
    }
}

/// Our direction while we hold, or not.
fn direction(hold: bool) -> SdpDir {
    if hold {
        SdpDir::SendOnly
    } else {
        SdpDir::SendRecv
    }
}

impl Core {
    // ---------------------------------------------------------- helpers

    /// Where `media` receives: its own address, else ours.
    fn rtp_addr(&self, media: &MediaOffer) -> SocketAddr {
        let mut addr = media.local_rtp;
        if addr.ip().is_unspecified() {
            addr.set_ip(self.cfg.local_ip);
        }
        addr
    }

    fn sdp_local(
        &self,
        media: &MediaOffer,
        srtp: SrtpPolicy,
        direction: SdpDir,
        session_id: u64,
        version: u64,
    ) -> sdp::Local {
        let addr = self.rtp_addr(media);
        sdp::Local {
            addr: addr.ip(),
            port: addr.port(),
            codecs: media.codecs.clone(),
            ptime: media.ptime_ms.into(),
            srtp,
            direction,
            session_id,
            version,
        }
    }

    fn local_media(&self, c: &CallRt, srtp: SrtpPolicy, direction: SdpDir) -> sdp::Local {
        self.sdp_local(&c.media, srtp, direction, c.session_id, c.sdp_version)
    }

    /// The agreed media as it should run now: nothing flows while we hold.
    fn media_of(&self, id: CallId) -> Option<Media> {
        let c = self.call(id)?;
        let mut n = c.neg.clone()?;
        n.send &= !c.local_hold;
        n.recv &= !c.local_hold;
        Some(n)
    }

    fn emit_call(&self, id: CallId, ev: CallEvent) {
        self.emit(UaEvent::Call(id, ev));
    }

    /// Reports the hold state and media after an offer and answer.
    fn emit_media(&self, id: CallId) {
        let Some(c) = self.call(id) else { return };
        self.emit_call(
            id,
            CallEvent::Hold {
                local: c.local_hold,
                remote: c.remote_hold,
            },
        );
        if let Some(n) = self.media_of(id) {
            self.emit_call(id, CallEvent::Media(n));
        }
    }

    fn new_key() -> Option<Crypto> {
        Crypto::generate(1, SrtpSuite::AesCm128HmacSha1_80, util::fill).ok()
    }

    /// Our SRTP key for a call, made on first use when `srtp` needs one.
    fn ensure_key(&mut self, id: CallId, srtp: SrtpPolicy) {
        if let Some(c) = self.call_mut(id) {
            if srtp == SrtpPolicy::Sdes && c.key_material.is_none() {
                c.key_material = Self::new_key();
            }
        }
    }

    /// The SRTP of a new offer of ours inside the dialog: what the media
    /// agreed, else what the call offers.
    fn srtp_now(c: &CallRt) -> SrtpPolicy {
        match &c.neg {
            Some(n) if n.srtp.is_some() => SrtpPolicy::Sdes,
            Some(_) => SrtpPolicy::Off,
            None => c.srtp,
        }
    }

    /// Hangs the dialog up in the background: CANCEL or BYE, as the layer
    /// decides from its state.
    fn hangup_dialog(&self, id: CallId) {
        if let Some(dialog) = self.call(id).map(|c| c.dialog.clone()) {
            self.mail.spawn(async move {
                if let Err(e) = dialog.hangup().await {
                    log::debug!("sip: hangup: {e}");
                }
            });
        }
    }

    /// Marks a call ended, and reports it when the application did not
    /// end it itself.
    pub(crate) fn end(&mut self, id: CallId, cause: EndCause, report: bool) {
        let Some(c) = self.call_mut(id) else { return };
        if c.ended {
            return;
        }
        c.ended = true;
        c.server = None;
        c.transferring = false;
        if let (Some(r), false) = (c.refer_from, c.answered) {
            let code = match &cause {
                EndCause::Failed { code, .. } => *code,
                EndCause::Busy => 486,
                _ => 487,
            };
            self.notify_refer(r, code, true);
        }
        self.linger(id);
        if report {
            self.emit_call(id, CallEvent::Ended(cause));
        }
    }

    // --------------------------------------------------------- outgoing

    /// The URI a dial string means on an account.
    pub fn dial_uri(&self, acct: AccountId, target: &str) -> Result<String, SipError> {
        let target = target.trim();
        if target.is_empty() {
            return Err(SipError::BadUri("nothing to dial".into()));
        }
        if target.starts_with("sip:") || target.starts_with("sips:") {
            return SipUri::parse(target)
                .map(|_| target.to_string())
                .ok_or_else(|| SipError::BadUri("bad SIP URI".into()));
        }
        let a = self.acct(acct).ok_or(SipError::NoSuchAccount)?;
        let digits: String = target.chars().filter(|c| !c.is_whitespace()).collect();
        let user = util::percent_encode(&digits)
            .replace("%2A", "*")
            .replace("%2B", "+");
        Ok(format!("sip:{user}@{}", a.cfg.host(a.alt).server))
    }

    pub(crate) fn dial(&mut self, id: CallId, d: Dial) -> Result<String, SipError> {
        let uri = self.dial_uri(d.account, &d.target)?;
        let a = self.acct(d.account).ok_or(SipError::NoSuchAccount)?;
        let (alt, srtp_mode) = (a.alt, a.cfg.host(a.alt).srtp);
        let srtp = offer_srtp(srtp_mode);
        let key_material = (srtp == SrtpPolicy::Sdes).then(Self::new_key).flatten();
        // The layer creates the dialog from the INVITE, and the INVITE
        // carries the offer, so the offer is built before the call record.
        let session_id = util::random_u32().into();
        let probe = self.sdp_local(&d.media, srtp, SdpDir::SendRecv, session_id, 1);
        let offer = sdp::offer(&probe, key_material.as_ref());
        let pending = PendingCall {
            acct: d.account,
            session_secs: self.cfg.session_expires_secs,
            replaces: d.replaces.clone(),
            referred_by: d.referred_by.clone(),
            headers: d.headers.clone(),
        };
        let dialog = self
            .invite_for(id, &pending, &uri, &offer)
            .map_err(SipError::Stack)?;
        let did = dialog.id();
        self.calls.push(CallRt {
            id,
            acct: d.account,
            alt,
            key: (did.call_id.clone(), did.local_tag),
            dialog,
            outgoing: true,
            server: None,
            media: d.media,
            session_id,
            sdp_version: 1,
            offer: Some(offer),
            remote_offer: None,
            srtp_mode,
            srtp,
            key_material,
            neg: None,
            t38: None,
            t38_wanted: false,
            local_hold: false,
            remote_hold: false,
            reinvite_busy: false,
            reoffer: false,
            hold_wanted: None,
            answered: false,
            ended: false,
            transferring: false,
            consult: None,
            replaced: None,
            refer_from: d.refer_from,
            replaces: d.replaces,
            referred_by: d.referred_by,
            extra_headers: d.headers,
            retried: false,
            session: None,
            session_gen: 0,
            session_secs: self.cfg.session_expires_secs,
            session_answer: None,
            peer_update: false,
            peer: uri,
        });
        Ok(did.call_id)
    }

    /// Starts an INVITE through the dialog layer; its end is reported as
    /// [`Ev::InviteDone`].
    fn invite_for(
        &mut self,
        id: CallId,
        p: &PendingCall,
        uri: &str,
        offer: &Sdp,
    ) -> Result<InviteDialog, String> {
        let a = self.acct(p.acct).ok_or("no such account")?;
        let (dest, transport) = self.request_dest(a, uri)?;
        let mut headers = vec![Core::allow(), self.supported()];
        if self.cfg.session_timers {
            headers.push(Header::SessionExpires(p.session_secs.to_string().into()));
            headers.push(Header::MinSE(self.cfg.min_se_secs.to_string().into()));
        }
        if let Some(r) = &p.replaces {
            headers.push(Header::Replaces(r.clone().into()));
        }
        if let Some(r) = &p.referred_by {
            headers.push(Header::ReferredBy(r.clone().into()));
        }
        for (name, value) in &p.headers {
            headers.push(Header::Other(name.clone(), value.clone()));
        }
        let opt = InviteOption {
            caller_display_name: Some(display_name(&a.cfg.display_name)).filter(|n| !n.is_empty()),
            caller: crate::core::uri(&format!("sip:{}@{}", a.cfg.user, a.cfg.host(a.alt).server))?,
            callee: crate::core::uri(uri)?,
            destination: Some(dest),
            offer: Some(offer.render().into_bytes()),
            contact: self.contact_uri(&a.cfg.user, a.public.clone(), transport),
            credential: Some(Core::credential(a)),
            headers: Some(headers),
            ..Default::default()
        };
        let (dialog, done) = flatten(self.layer.do_invite_future(opt, self.dialog_tx.clone()))?;
        let post = self.mail.clone();
        self.mail.spawn(async move {
            let result = match done.await {
                Ok((_, resp)) => Ok(resp),
                Err(e) => Err(e.to_string()),
            };
            post.post(Ev::InviteDone { call: id, result });
        });
        Ok(dialog)
    }

    fn on_early(&mut self, id: CallId, resp: &Response) {
        let Some(c) = self.call_mut(id) else { return };
        if c.ended || c.answered || !c.outgoing {
            return;
        }
        let mut early = false;
        if !resp.body.is_empty() {
            if let (Some(offer), Ok(remote)) = (
                c.offer.clone(),
                Sdp::parse(&String::from_utf8_lossy(&resp.body)),
            ) {
                if let Ok(n) = sdp::accept(&offer, &remote) {
                    c.neg = Some(n);
                    early = true;
                }
            }
        }
        let (early_media, refer) = (c.neg.is_some(), c.refer_from);
        let name = NameAddr::parse(util::header(&resp.headers, "To").unwrap_or("")).display;
        let media = if early { self.media_of(id) } else { None };
        self.emit_call(
            id,
            CallEvent::Progress {
                media,
                early_media,
                name,
            },
        );
        if let Some(r) = refer {
            self.notify_refer(r, 180, false);
        }
    }

    /// The 2xx to our INVITE: the answer to our offer.
    fn on_answered(&mut self, id: CallId, resp: &Response) {
        let timers = self.cfg.session_timers;
        let Some(c) = self.call_mut(id) else { return };
        if c.ended || c.answered || !c.outgoing {
            return;
        }
        let negotiated = match (&c.offer, Sdp::parse(&String::from_utf8_lossy(&resp.body))) {
            (Some(offer), Ok(remote)) => sdp::accept(offer, &remote),
            // No SDP in the 200 after an early answer: keep that one.
            (_, Err(_)) if c.neg.is_some() => Ok(c.neg.clone().expect("checked")),
            (_, Err(e)) => Err(e),
            (None, _) => Err("no offer outstanding".into()),
        };
        match negotiated {
            Ok(n) => {
                c.neg = Some(n);
                c.offer = None;
                c.answered = true;
            }
            Err(e) => {
                log::warn!("sip: call {}: unusable answer: {e}", id.0);
                self.hangup_dialog(id);
                self.end(id, EndCause::Error(e), true);
                return;
            }
        }
        let refer = c.refer_from;
        c.peer_update = allows_update(resp);
        c.session = timers
            .then(|| timer::from_response(util::header(&resp.headers, "Session-Expires")))
            .flatten();
        self.arm_session(id);
        let name = NameAddr::parse(util::header(&resp.headers, "To").unwrap_or("")).display;
        if let Some(media) = self.media_of(id) {
            self.emit_call(id, CallEvent::Answered { media, name });
        }
        if let Some(r) = refer {
            self.notify_refer(r, 200, true);
        }
    }

    /// The INVITE transaction finished: failures and redirects are ours to
    /// interpret (success also arrives as `DialogState::Confirmed`).
    pub fn on_invite_done(&mut self, id: CallId, result: Result<Option<Response>, String>) {
        let Some(c) = self.call_mut(id) else { return };
        if c.ended {
            return;
        }
        let resp = match result {
            Ok(Some(r)) => r,
            Ok(None) => return self.end(id, EndCause::NoAnswer, true),
            Err(e) => return self.end(id, EndCause::Error(e), true),
        };
        let code = resp.status_code.code();
        if (200..300).contains(&code) {
            return self.on_answered(id, &resp);
        }
        // Three answers are followed once: a redirect (to its first
        // Contact), 422 Session Interval Too Small (same target, their
        // Min-SE), and 488 to an optional SRTP offer (same target, RTP).
        let retry = match code {
            300..=399 => util::header(&resp.headers, "Contact")
                .map(|c| NameAddr::parse(c).uri)
                .filter(|c| SipUri::parse(c).is_some()),
            422 => util::header(&resp.headers, "Min-SE")
                .and_then(|m| m.split(';').next()?.trim().parse::<u32>().ok())
                .map(|min| {
                    c.session_secs = min.max(c.session_secs);
                    c.peer.clone()
                }),
            488 if !c.retried
                && c.srtp == SrtpPolicy::Sdes
                && c.srtp_mode == SrtpMode::Optional =>
            {
                c.srtp = SrtpPolicy::Off;
                c.key_material = None;
                c.sdp_version += 1;
                Some(c.peer.clone())
            }
            _ => None,
        };
        if retry.is_some()
            && c.srtp == SrtpPolicy::Off
            && c.offer.as_ref().is_some_and(|o| o.secure)
        {
            let c = self.call(id).expect("exists");
            let offer = sdp::offer(
                &self.local_media(c, SrtpPolicy::Off, SdpDir::SendRecv),
                None,
            );
            if let Some(c) = self.call_mut(id) {
                c.offer = Some(offer);
            }
        }
        let Some(c) = self.call_mut(id) else { return };
        if let (Some(target), Some(offer), false) = (retry, c.offer.clone(), c.retried) {
            c.retried = true;
            let old = c.dialog.id();
            let p = PendingCall {
                acct: c.acct,
                session_secs: c.session_secs,
                replaces: c.replaces.clone(),
                referred_by: c.referred_by.clone(),
                headers: c.extra_headers.clone(),
            };
            if let Ok(dialog) = self.invite_for(id, &p, &target, &offer) {
                self.layer.remove_dialog(&old);
                let did = dialog.id();
                if let Some(c) = self.call_mut(id) {
                    c.key = (did.call_id.clone(), did.local_tag);
                    c.dialog = dialog;
                }
                self.emit_call(
                    id,
                    CallEvent::Redirected {
                        sip_call_id: did.call_id,
                    },
                );
                return;
            }
        }
        let reason = resp
            .reason_phrase()
            .map(str::to_string)
            .unwrap_or_else(|| resp.status_code.to_string());
        let cause = match InviteFailure::of(code) {
            InviteFailure::Busy => EndCause::Busy,
            InviteFailure::Canceled => EndCause::LocalHangup,
            InviteFailure::NoAnswer => EndCause::NoAnswer,
            InviteFailure::Other => EndCause::Failed { code, reason },
        };
        self.end(id, cause, true);
    }

    // --------------------------------------------------------- incoming

    /// An INVITE that matches no dialog: a new call (or a replacement).
    /// What cannot become a call is answered on the transaction; the rest
    /// becomes a server dialog of the layer, for the application to ring,
    /// answer, or refuse.
    pub fn on_invite(&mut self, tx: Transaction) {
        let req = tx.original.clone();
        let from = NameAddr::parse(util::header(&req.headers, "From").unwrap_or(""));
        if NameAddr::parse(util::header(&req.headers, "To").unwrap_or(""))
            .tag()
            .is_some()
        {
            return self.reply(tx, 481, Vec::new());
        }
        if !self.takes_call(&req) {
            log::info!(
                "sip: refused a call from {}: not from an account's server",
                from.uri
            );
            return self.reply(tx, 403, Vec::new());
        }
        let Some(acct) = self.account_for(&req) else {
            return self.reply(tx, 404, Vec::new());
        };
        let session_answer = match self.session_answer(&req) {
            timer::Answer::TooSmall { min_se } => {
                return self.reply(tx, 422, vec![Header::MinSE(min_se.to_string().into())]);
            }
            timer::Answer::Use {
                header,
                require,
                agreed,
            } => Some((header, require, agreed)),
            timer::Answer::None => None,
        };
        let replaces = match util::header(&req.headers, "Replaces") {
            Some(r) => match self.replaced(r) {
                Some(id) => Some(id),
                None => return self.reply(tx, 481, Vec::new()),
            },
            None => None,
        };
        let remote_offer = if req.body.is_empty() {
            None
        } else {
            match Sdp::parse(&String::from_utf8_lossy(&req.body)) {
                Ok(s) => Some(s),
                Err(e) => {
                    log::warn!("sip: bad offer: {e}");
                    return self.reply(tx, 488, Vec::new());
                }
            }
        };
        let a = self.acct(acct).expect("account_for returned it");
        let (alt, srtp_mode) = (a.alt, a.cfg.host(a.alt).srtp);
        let srtp = match &remote_offer {
            Some(o) => match answer_srtp(srtp_mode, o.secure) {
                Ok(s) => s,
                Err(e) => {
                    log::info!("sip: refused an offer: {e}");
                    return self.reply(tx, 488, Vec::new());
                }
            },
            None => offer_srtp(srtp_mode),
        };
        let contact = self.account_contact(a);
        let dialog = match self.layer.get_or_create_server_invite(
            &tx,
            self.dialog_tx.clone(),
            Some(Core::credential(a)),
            Some(contact),
        ) {
            Ok(d) => d,
            Err(e) => {
                log::warn!("sip: cannot create a dialog: {e}");
                return self.reply(tx, 400, Vec::new());
            }
        };
        let id = self.new_call_id();
        let server = Some((tx.tu_sender.clone(), req.clone()));
        self.dispatch(Dialog::Invite(dialog.clone()), tx);
        let did = dialog.id();
        let pairs: Vec<(&str, &str)> = req.headers.iter().map(|h| (h.name(), h.value())).collect();
        let caller = crate::caller::caller_info(pairs.iter().copied());
        self.calls.push(CallRt {
            id,
            acct,
            alt,
            key: (did.call_id.clone(), did.local_tag),
            dialog,
            outgoing: false,
            server,
            media: MediaOffer {
                local_rtp: SocketAddr::new(self.cfg.local_ip, 0),
                codecs: Vec::new(),
                ptime_ms: 20,
                t38: false,
            },
            session_id: util::random_u32().into(),
            sdp_version: 1,
            offer: None,
            remote_offer,
            srtp_mode,
            srtp,
            key_material: (srtp == SrtpPolicy::Sdes).then(Self::new_key).flatten(),
            neg: None,
            t38: None,
            t38_wanted: false,
            local_hold: false,
            remote_hold: false,
            reinvite_busy: false,
            reoffer: false,
            hold_wanted: None,
            answered: false,
            ended: false,
            transferring: false,
            consult: None,
            replaced: replaces,
            refer_from: None,
            replaces: None,
            referred_by: None,
            extra_headers: Vec::new(),
            retried: false,
            session: None,
            session_gen: 0,
            session_secs: self.cfg.session_expires_secs,
            session_answer,
            peer_update: allows_update(&req),
            peer: from.uri.clone(),
        });
        self.emit(UaEvent::Incoming(Box::new(Incoming {
            call: id,
            account: acct,
            sip_call_id: did.call_id,
            caller,
            peer: from.uri,
            alert_info: util::header(&req.headers, "Alert-Info")
                .unwrap_or("")
                .to_string(),
            call_info: util::header(&req.headers, "Call-Info")
                .unwrap_or("")
                .to_string(),
            replaces,
            headers: util::header_pairs(&req.headers),
            event: Core::server_event(&req, "INVITE"),
        })));
    }

    /// The live call a `Replaces` value names (RFC 3891).
    fn replaced(&self, value: &str) -> Option<CallId> {
        let mut parts = value.split(';');
        let call_id = parts.next()?.trim();
        let (mut to_tag, mut from_tag) = (None, None);
        for p in parts {
            match p.trim().split_once('=') {
                Some((k, v)) if k.trim().eq_ignore_ascii_case("to-tag") => to_tag = Some(v.trim()),
                Some((k, v)) if k.trim().eq_ignore_ascii_case("from-tag") => {
                    from_tag = Some(v.trim())
                }
                _ => {}
            }
        }
        let (to_tag, from_tag) = (to_tag?, from_tag?);
        self.calls
            .iter()
            .find(|c| {
                let d = c.dialog.id();
                !c.ended
                    && d.call_id == call_id
                    && d.local_tag == to_tag
                    && d.remote_tag == from_tag
            })
            .map(|c| c.id)
    }

    fn ringing_call(&self, id: CallId) -> Result<&CallRt, SipError> {
        let c = self.call(id).ok_or(SipError::NoSuchCall)?;
        if c.answered || c.ended || c.outgoing {
            return Err(SipError::BadState);
        }
        Ok(c)
    }

    pub(crate) fn offer_acceptable(&self, id: CallId, media: &MediaOffer) -> Result<(), SipError> {
        let c = self.ringing_call(id)?;
        let Some(offer) = &c.remote_offer else {
            return Ok(());
        };
        let probe = self.sdp_local(media, c.srtp, SdpDir::SendRecv, 0, 0);
        sdp::answer(offer, &probe, c.key_material.as_ref())
            .map(|_| ())
            .map_err(SipError::Media)
    }

    pub(crate) fn ring(&self, id: CallId) -> Result<(), SipError> {
        self.ringing_call(id)?
            .dialog
            .ringing(None, None)
            .map_err(stack)
    }

    /// Answers a ringing call with a 302.  The layer's `reject` cannot
    /// carry a Contact, so the response is built here and sent on the
    /// INVITE transaction; `reject` then only retires the dialog (its own
    /// response finds the transaction already completed).
    pub(crate) fn redirect(&mut self, id: CallId, target: &str) -> Result<(), SipError> {
        let c = self.call_mut(id).ok_or(SipError::NoSuchCall)?;
        let (tu, req) = c.server.take().ok_or(SipError::BadState)?;
        let dialog = c.dialog.clone();
        let acct = c.acct;
        let host = self
            .acct(acct)
            .map(|a| a.cfg.host(a.alt).server.clone())
            .unwrap_or_default();
        let uri = if target.starts_with("sip:") {
            target.to_string()
        } else {
            format!("sip:{target}@{host}")
        };
        let mut resp = self
            .inner
            .make_response(&req, StatusCode::MovedTemporarily, None);
        let tag = dialog.id().local_tag;
        for h in resp.headers.iter_mut() {
            if let Header::To(to) = h {
                let v = to.value().to_string();
                if NameAddr::parse(&v).tag().is_none() {
                    *h = Header::To(format!("{v};tag={tag}").into());
                }
                break;
            }
        }
        resp.headers
            .push(Header::Contact(format!("<{uri}>").into()));
        let _ = tu.send(TransactionEvent::Respond(resp));
        let _ = dialog.reject(None, None);
        self.end(id, EndCause::Rejected, false);
        Ok(())
    }

    pub(crate) fn reject(&mut self, id: CallId, code: u16) -> Result<(), SipError> {
        flatten(
            self.ringing_call(id)?
                .dialog
                .reject(Some(StatusCode::from(code)), None),
        )
        .map_err(SipError::Stack)?;
        self.end(id, EndCause::Rejected, false);
        Ok(())
    }

    pub(crate) fn hangup(&mut self, id: CallId) -> Result<(), SipError> {
        let c = self.call(id).ok_or(SipError::NoSuchCall)?;
        if !c.ended {
            self.hangup_dialog(id);
            self.end(id, EndCause::LocalHangup, false);
        }
        Ok(())
    }

    pub(crate) fn answer(
        &mut self,
        id: CallId,
        media: MediaOffer,
    ) -> Result<Option<Media>, SipError> {
        self.ringing_call(id)?;
        let c = self.call_mut(id).expect("checked above");
        c.media = media;
        let c = self.call(id).expect("checked above");
        let local = self.local_media(c, c.srtp, SdpDir::SendRecv);
        let (body, neg, offer) = match &c.remote_offer {
            Some(remote) => {
                let (ans, neg) = sdp::answer(remote, &local, c.key_material.as_ref())
                    .map_err(SipError::Media)?;
                (ans.render(), Some(neg), None)
            }
            // An INVITE without SDP: we offer, the ACK answers.
            None => {
                let offer = sdp::offer(&local, c.key_material.as_ref());
                (offer.render(), None, Some(offer))
            }
        };
        let mut headers = vec![Core::allow(), self.supported(), sdp_type()];
        let session = c.session_answer;
        if let Some((header, require, _)) = &session {
            headers.extend(session_reply_headers(header, *require));
        }
        flatten(c.dialog.accept(Some(headers), Some(body.into_bytes())))
            .map_err(SipError::Stack)?;
        let c = self.call_mut(id).expect("checked above");
        c.session = session.map(|(_, _, agreed)| agreed);
        c.answered = true;
        c.server = None;
        c.neg = neg;
        c.offer = offer;
        c.remote_offer = None;
        let replaced = c.replaced.take();
        self.arm_session(id);
        if let Some(old) = replaced {
            self.hangup_dialog(old);
            self.end(old, EndCause::Transferred, true);
        }
        Ok(self.media_of(id))
    }

    /// The answer to an offer of ours that traveled in a 200.
    pub fn on_ack_body(&mut self, id: CallId, body: &[u8]) {
        let Some(c) = self.call_mut(id) else { return };
        let Some(offer) = c.offer.take() else { return };
        match Sdp::parse(&String::from_utf8_lossy(body)).and_then(|r| sdp::accept(&offer, &r)) {
            Ok(n) => {
                c.neg = Some(n);
                if let Some(n) = self.media_of(id) {
                    self.emit_call(id, CallEvent::Media(n));
                }
            }
            Err(e) => {
                log::warn!("sip: call {}: bad answer in ACK: {e}", id.0);
                self.hangup_dialog(id);
                self.end(id, EndCause::Error(e), true);
            }
        }
    }

    // ------------------------------------------------- dialog events

    /// Everything the dialog layer reports.
    pub fn on_dialog(&mut self, state: DialogState) {
        let did = state.id().clone();
        let Some(id) = self
            .calls
            .iter()
            .find(|c| c.key.0 == did.call_id && c.key.1 == did.local_tag)
            .map(|c| c.id)
        else {
            return self.on_stray_dialog(state);
        };
        match state {
            DialogState::Calling(_) | DialogState::WaitAck(..) => {}
            DialogState::Trying(_) => self.emit_call(id, CallEvent::Proceeding),
            DialogState::Early(_, resp) => self.on_early(id, &resp),
            DialogState::Confirmed(_, resp) => {
                let Some(c) = self.call(id) else { return };
                if c.outgoing && !c.answered {
                    self.on_answered(id, &resp);
                } else if !c.outgoing && c.offer.is_some() && c.neg.is_none() {
                    // Our 200 carried the offer; the ACK has the answer.
                    if let Some(ack) = c.dialog.last_remote_ack().filter(|a| !a.body.is_empty()) {
                        self.on_ack_body(id, &ack.body);
                    }
                }
            }
            DialogState::Updated(_, req, handle) => self.on_reoffer(id, req, handle),
            DialogState::Info(_, req, handle) => {
                let body = String::from_utf8_lossy(&req.body);
                let ctype = util::header(&req.headers, "Content-Type")
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if ctype.contains("dtmf") {
                    let digit = body
                        .lines()
                        .find_map(|l| {
                            l.trim()
                                .strip_prefix("Signal=")
                                .map(|s| s.trim().to_string())
                        })
                        .or_else(|| Some(body.trim().to_string()))
                        .and_then(|s| s.chars().next());
                    if let Some(d) = digit.filter(|d| "0123456789*#ABCDabcd".contains(*d)) {
                        self.emit_call(id, CallEvent::Dtmf(d.to_ascii_uppercase()));
                    }
                }
                if let Some(ev) = Core::server_event(&req, "INFO") {
                    self.emit_call(id, CallEvent::Event(ev));
                }
                self.respond(handle, 200, Vec::new(), None);
            }
            DialogState::Options(_, _, handle) => {
                self.respond(handle, 200, vec![Core::allow()], None)
            }
            DialogState::Message(_, req, handle) => {
                self.deliver_message(&req);
                self.respond(handle, 200, Vec::new(), None);
            }
            DialogState::Publish(_, _, handle) => self.respond(handle, 405, Vec::new(), None),
            DialogState::Refer(_, req, handle) => self.on_refer(id, req, handle),
            DialogState::Notify(_, req, handle) => {
                self.respond(handle, 200, Vec::new(), None);
                self.on_call_notify(id, &req);
            }
            DialogState::Terminated(_, reason) => {
                let Some(c) = self.call(id) else { return };
                // A failed outgoing INVITE is reported, with its response,
                // by `on_invite_done`.
                if c.ended || (c.outgoing && !c.answered) {
                    return;
                }
                let cause = match reason {
                    TerminatedReason::UacBye | TerminatedReason::UasBye => EndCause::RemoteHangup,
                    TerminatedReason::UacCancel => {
                        let answered_elsewhere = self.elsewhere.lock(|seen| {
                            let mut seen = seen.borrow_mut();
                            let before = seen.len();
                            seen.retain(|id| *id != did.call_id);
                            seen.len() != before
                        });
                        EndCause::Canceled { answered_elsewhere }
                    }
                    TerminatedReason::Timeout => {
                        EndCause::Error("the far end stopped answering".into())
                    }
                    other => EndCause::Error(format!("{other:?}")),
                };
                self.end(id, cause, true);
            }
        }
    }

    /// Dialog events that belong to no call or subscription: in-dialog
    /// requests are refused, and ended dialogs forgotten.
    fn on_stray_dialog(&mut self, state: DialogState) {
        #[cfg(feature = "subscriptions")]
        let Some(state) = self.on_sub_dialog(state) else {
            return;
        };
        match state {
            DialogState::Terminated(did, _) => self.layer.remove_dialog(&did),
            DialogState::Updated(_, _, h)
            | DialogState::Notify(_, _, h)
            | DialogState::Refer(_, _, h)
            | DialogState::Info(_, _, h)
            | DialogState::Message(_, _, h)
            | DialogState::Options(_, _, h)
            | DialogState::Publish(_, _, h) => self.respond(h, 481, Vec::new(), None),
            _ => {}
        }
    }

    /// Applies an audio offer of theirs inside the dialog; returns our
    /// answer.
    fn answer_reoffer(&mut self, id: CallId, body: &[u8]) -> Result<String, String> {
        let remote = Sdp::parse(&String::from_utf8_lossy(body))?;
        let c = self.call(id).ok_or("no such call")?;
        let srtp = answer_srtp(c.srtp_mode, remote.secure)?;
        self.ensure_key(id, srtp);
        let c = self.call_mut(id).ok_or("no such call")?;
        c.sdp_version += 1;
        let c = self.call(id).ok_or("no such call")?;
        let local = self.local_media(c, srtp, direction(c.local_hold));
        let (ans, neg) = sdp::answer(&remote, &local, c.key_material.as_ref())?;
        let remote_hold = !remote.direction.receives();
        let c = self.call_mut(id).ok_or("no such call")?;
        // A session refresh repeats the offer.
        let changed =
            c.neg.as_ref() != Some(&neg) || c.remote_hold != remote_hold || c.t38.is_some();
        c.neg = Some(neg);
        c.t38 = None;
        c.remote_hold = remote_hold;
        if changed {
            self.emit_media(id);
        }
        Ok(ans.render())
    }

    /// Answers an offer of theirs that disables every stream.  The call
    /// stays up with the audio inactive, and T.38 ended, until a new offer.
    fn answer_disabled(&mut self, id: CallId, body: &str) -> Option<String> {
        let c = self.call(id)?;
        let ip = self.rtp_addr(&c.media).ip();
        let ans = sdp::answer_disabled(body, ip, c.session_id, c.sdp_version + 1)?;
        let c = self.call_mut(id)?;
        c.sdp_version += 1;
        let changed = c.t38.take().is_some() || c.neg.as_ref().is_some_and(|n| n.send || n.recv);
        if let Some(n) = c.neg.as_mut() {
            n.send = false;
            n.recv = false;
        }
        if changed {
            self.emit_media(id);
        }
        Some(ans)
    }

    /// A re-INVITE or UPDATE of theirs.  Either may also be a session
    /// refresh, so the 2xx carries the session timer and restarts it.
    fn on_reoffer(&mut self, id: CallId, req: Request, handle: TransactionHandle) {
        let mut extra = Vec::new();
        if self.call(id).is_some_and(|c| c.answered) {
            match self.session_answer(&req) {
                timer::Answer::TooSmall { min_se } => {
                    return self.respond(
                        handle,
                        422,
                        vec![Header::MinSE(min_se.to_string().into())],
                        None,
                    );
                }
                timer::Answer::Use {
                    header,
                    require,
                    agreed,
                } => {
                    extra = session_reply_headers(&header, require);
                    if let Some(c) = self.call_mut(id) {
                        c.session = Some(agreed);
                    }
                }
                timer::Answer::None => {
                    if let Some(c) = self.call_mut(id) {
                        c.session = None;
                    }
                }
            }
            self.arm_session(id);
        }
        if !req.body.is_empty() {
            let body = String::from_utf8_lossy(&req.body);
            if let Some(t38) = T38Offer::parse(&body) {
                return self.on_t38_offer(id, &t38, handle, extra);
            }
            if let Some(ans) = self.answer_disabled(id, &body) {
                extra.push(sdp_type());
                return self.respond(handle, 200, extra, Some(ans.into_bytes()));
            }
            return match self.answer_reoffer(id, &req.body) {
                Ok(ans) => {
                    extra.push(sdp_type());
                    self.respond(handle, 200, extra, Some(ans.into_bytes()))
                }
                Err(e) => {
                    log::warn!("sip: call {}: refused a new offer: {e}", id.0);
                    self.respond(handle, 488, Vec::new(), None)
                }
            };
        }
        if req.method != Method::Invite {
            return self.respond(handle, 200, extra, None);
        }
        // Offerless re-INVITE: offer what we have now; the ACK answers.
        let Some(c) = self.call_mut(id) else { return };
        c.sdp_version += 1;
        let srtp = Self::srtp_now(c);
        self.ensure_key(id, srtp);
        let c = self.call(id).expect("exists");
        let local = self.local_media(c, srtp, direction(c.local_hold));
        let offer = sdp::offer(&local, c.key_material.as_ref());
        let body = offer.render().into_bytes();
        if let Some(c) = self.call_mut(id) {
            c.offer = Some(offer);
        }
        let post = self.mail.clone();
        self.mail.spawn(async move {
            extra.push(sdp_type());
            if handle
                .respond(StatusCode::OK, Some(extra), Some(body))
                .await
                .is_ok()
            {
                if let Ok(ack) = handle.wait_ack().await {
                    post.post(Ev::AckBody {
                        call: id,
                        body: ack.body,
                    });
                }
            }
        });
    }

    /// Their offer of a switch to T.38: taken when the call's media
    /// allows it and the peer relays the training (`transferredTCF`).
    fn on_t38_offer(
        &mut self,
        id: CallId,
        offer: &T38Offer,
        handle: TransactionHandle,
        mut extra: Vec<Header>,
    ) {
        let Some(c) = self
            .call(id)
            .filter(|c| c.media.t38 && offer.media.transferred_tcf)
        else {
            return self.respond(handle, 488, Vec::new(), None);
        };
        let local = self.rtp_addr(&c.media);
        let c = self.call_mut(id).expect("checked above");
        c.sdp_version += 1;
        let (body, media) = offer.answer(local, c.session_id, c.sdp_version);
        let new = c.t38.replace(media) != Some(media);
        extra.push(sdp_type());
        self.respond(handle, 200, extra, Some(body.into_bytes()));
        if new {
            self.emit_call(id, CallEvent::T38(media));
        }
    }

    /// Asks the peer to switch the call to T.38.
    pub(crate) fn request_t38(&mut self, id: CallId) -> Result<(), SipError> {
        let c = self.call_mut(id).ok_or(SipError::NoSuchCall)?;
        if !c.answered || c.ended || !c.media.t38 {
            return Err(SipError::BadState);
        }
        if c.t38.is_some() {
            return Ok(());
        }
        c.t38_wanted = true;
        if c.reinvite_busy {
            return Ok(());
        }
        let hold = c.local_hold;
        self.send_reinvite(id, hold)
    }

    /// We are asked to call someone else (we are the transferee).
    fn on_refer(&mut self, id: CallId, req: Request, handle: TransactionHandle) {
        let Some(refer_to) = util::header(&req.headers, "Refer-To").map(NameAddr::parse) else {
            return self.respond(handle, 400, Vec::new(), None);
        };
        let Some(uri) = SipUri::parse(&refer_to.uri) else {
            return self.respond(handle, 400, Vec::new(), None);
        };
        let replaces = uri
            .headers
            .split('&')
            .find_map(|h| {
                h.strip_prefix("Replaces=")
                    .or_else(|| h.strip_prefix("replaces="))
            })
            .map(util::percent_decode);
        let target = refer_to
            .uri
            .split('?')
            .next()
            .unwrap_or(&refer_to.uri)
            .to_string();
        let referred_by = util::header(&req.headers, "Referred-By").map(str::to_string);
        self.respond(handle, 202, Vec::new(), None);
        self.notify_refer(id, 100, false);
        self.emit_call(
            id,
            CallEvent::Referred {
                target,
                replaces,
                referred_by,
            },
        );
    }

    /// Reports the progress of a REFER we are following.
    pub(crate) fn notify_refer(&self, id: CallId, code: u16, last: bool) {
        let Some(c) = self.call(id).filter(|c| !c.ended) else {
            return;
        };
        let dialog = c.dialog.clone();
        let state = if last {
            "terminated;reason=noresource"
        } else {
            "active;expires=60"
        };
        self.mail.spawn(async move {
            if let Err(e) = dialog.notify_refer(StatusCode::from(code), state).await {
                log::debug!("sip: NOTIFY: {e}");
            }
        });
    }

    /// Progress of a transfer we asked for.  A completed attended transfer
    /// ends the consultation call too.
    fn on_call_notify(&mut self, id: CallId, req: &Request) {
        let event = util::header(&req.headers, "Event")
            .unwrap_or("")
            .to_ascii_lowercase();
        if !event.starts_with("refer") {
            return;
        }
        let Some(code) = sipfrag_status(&String::from_utf8_lossy(&req.body)) else {
            return;
        };
        if !self.call(id).is_some_and(|c| c.transferring) || code < 200 {
            return;
        }
        if code < 300 {
            let consult = self.call(id).and_then(|c| c.consult);
            self.hangup_dialog(id);
            self.end(id, EndCause::Transferred, true);
            if let Some(k) = consult.filter(|k| self.call(*k).is_some_and(|c| !c.ended)) {
                self.hangup_dialog(k);
                self.end(k, EndCause::Transferred, true);
            }
        } else {
            log::info!("sip: transfer of call {} failed: {code}", id.0);
            self.transfer_failed(id, code);
        }
    }

    fn transfer_failed(&mut self, id: CallId, code: u16) {
        if let Some(c) = self.call_mut(id).filter(|c| c.transferring) {
            c.transferring = false;
            c.consult = None;
            self.emit_call(id, CallEvent::TransferFailed(code));
        }
    }

    // ----------------------------------------------------- hold, resume

    pub(crate) fn send_reinvite(&mut self, id: CallId, hold: bool) -> Result<(), SipError> {
        let c = self.call_mut(id).ok_or(SipError::NoSuchCall)?;
        if !c.answered || c.ended {
            return Err(SipError::BadState);
        }
        if c.reinvite_busy {
            c.hold_wanted = Some(hold);
            return Ok(());
        }
        c.sdp_version += 1;
        // A refresh while in T.38 offers T.38 again.
        let t38 = c.t38_wanted || c.t38.is_some();
        c.t38_wanted = false;
        let srtp = Self::srtp_now(c);
        self.ensure_key(id, srtp);
        let c = self.call(id).expect("exists");
        let (offer, body) = if t38 {
            let local = self.rtp_addr(&c.media);
            let body = t38::offer(local, c.session_id, c.sdp_version).into_bytes();
            (None, body)
        } else {
            let local = self.local_media(c, srtp, direction(hold));
            let offer = sdp::offer(&local, c.key_material.as_ref());
            let body = offer.render().into_bytes();
            (Some(offer), body)
        };
        let (dialog, post) = (c.dialog.clone(), self.mail.clone());
        let mut headers = vec![Core::allow(), sdp_type()];
        headers.extend(self.session_request_headers(c));
        self.mail.spawn(async move {
            // The layer retries glare (491) with the RFC 3261 back-off.  A
            // local RequestPending means an INVITE of theirs is still in
            // progress: that retries like a dialog that is not ready.
            let result = match dialog
                .reinvite_with_glare_retry(Some(headers), Some(body), 3)
                .await
            {
                Err(rsipstack::Error::DialogError(_, _, StatusCode::RequestPending)) => Ok(None),
                r => r.map_err(|e| e.to_string()),
            };
            post.post(Ev::ReinviteDone {
                call: id,
                hold,
                t38,
                result,
            });
        });
        let c = self.call_mut(id).expect("exists");
        c.offer = offer;
        c.reinvite_busy = true;
        c.hold_wanted = None;
        Ok(())
    }

    pub fn on_reinvite_done(
        &mut self,
        id: CallId,
        hold: bool,
        t38: bool,
        result: Result<Option<Response>, String>,
    ) {
        let (timers, ip) = (self.cfg.session_timers, self.cfg.local_ip);
        let Some(c) = self.call_mut(id) else { return };
        c.reinvite_busy = false;
        if c.ended {
            return;
        }
        let offer = c.offer.take();
        // The peer was offered the address in use (`Ok(None)`: the request
        // never left).
        if !matches!(result, Ok(None)) && (t38 || offer.as_ref().is_some_and(|o| o.addr == ip)) {
            c.reoffer = false;
        }
        match result {
            Ok(Some(resp)) if t38 && (200..300).contains(&resp.status_code.code()) => {
                c.session = timers
                    .then(|| timer::from_response(util::header(&resp.headers, "Session-Expires")))
                    .flatten();
                let answer = core::str::from_utf8(&resp.body)
                    .ok()
                    .and_then(T38Offer::parse)
                    .filter(|a| a.media.transferred_tcf);
                let event = match answer {
                    Some(a) => {
                        let media = T38Media {
                            max_bit_rate: a.media.max_bit_rate.min(14400),
                            ..a.media
                        };
                        (c.t38.replace(media) != Some(media)).then_some(CallEvent::T38(media))
                    }
                    None => {
                        // A 2xx without T.38 leaves no stream: back to
                        // audio.
                        log::warn!("sip: call {}: the T.38 answer has no T.38", id.0);
                        c.t38 = None;
                        Some(CallEvent::T38Refused(resp.status_code.code()))
                    }
                };
                let audio = c.t38.is_none();
                self.arm_session(id);
                if let Some(ev) = event {
                    self.emit_call(id, ev);
                }
                if audio {
                    let _ = self.send_reinvite(id, hold);
                    return;
                }
            }
            Ok(Some(resp)) if (200..300).contains(&resp.status_code.code()) => {
                let neg = match (offer, Sdp::parse(&String::from_utf8_lossy(&resp.body))) {
                    (Some(o), Ok(remote)) => sdp::accept(&o, &remote).ok(),
                    _ => None,
                };
                if let Some(n) = neg {
                    c.neg = Some(n);
                    c.t38 = None;
                }
                c.local_hold = hold;
                c.session = timers
                    .then(|| timer::from_response(util::header(&resp.headers, "Session-Expires")))
                    .flatten();
                self.arm_session(id);
                self.emit_media(id);
            }
            Ok(Some(resp)) if matches!(resp.status_code.code(), 408 | 481) => {
                self.hangup_dialog(id);
                return self.end(
                    id,
                    EndCause::Error("the far end stopped answering".into()),
                    true,
                );
            }
            Ok(Some(resp)) => {
                log::warn!(
                    "sip: call {}: re-INVITE refused with {}",
                    id.0,
                    resp.status_code
                );
                if t38 && c.t38.is_none() {
                    self.emit_call(id, CallEvent::T38Refused(resp.status_code.code()));
                }
            }
            // The dialog was not ready for a re-INVITE (our 200 not yet
            // acknowledged, or an INVITE of theirs in progress): try again
            // shortly.
            Ok(None) => {
                if t38 && c.t38.is_none() {
                    c.t38_wanted = true;
                } else {
                    c.hold_wanted.get_or_insert(hold);
                }
                return self.after(Duration::from_millis(500), Timer::HoldRetry { call: id });
            }
            Err(e) => {
                log::warn!("sip: call {}: re-INVITE failed: {e}", id.0);
                if t38 && c.t38.is_none() {
                    self.emit_call(id, CallEvent::T38Refused(0));
                }
            }
        }
        self.on_hold_retry(id);
    }

    /// Sends a hold change, a switch to T.38, or a new address, that was
    /// waiting for a re-INVITE to finish.
    pub fn on_hold_retry(&mut self, id: CallId) {
        let Some(c) = self.call_mut(id) else { return };
        let want = c.hold_wanted.take().unwrap_or(c.local_hold);
        if (want != c.local_hold || c.reoffer || c.t38_wanted) && !c.reinvite_busy {
            let _ = self.send_reinvite(id, want);
        }
    }

    /// The local address changed: connected calls offer the new one, and
    /// their requests and responses name it in Contact from now on.
    pub(crate) fn follow_calls(&mut self) {
        let mut moved = Vec::new();
        for c in self.calls.iter_mut().filter(|c| !c.ended && c.answered) {
            c.reoffer = true;
            moved.push((c.id, c.key.0.clone(), c.acct, c.alt));
        }
        for (id, call_id, acct, alt) in moved {
            let t = self
                .acct(acct)
                .map_or(crate::Transport::Udp, |a| a.cfg.host(alt).transport);
            let host = rsipstack::transport::SipAddr::from(core::net::SocketAddr::new(
                self.cfg.local_ip,
                self.port_for(t),
            ))
            .addr;
            self.moved.lock(|m| m.borrow_mut().insert(call_id, host));
            self.on_hold_retry(id);
        }
    }

    // ---------------------------------------------------- session timer

    fn supported(&self) -> Header {
        Header::Supported(
            if self.cfg.session_timers {
                "replaces, timer"
            } else {
                "replaces"
            }
            .to_string()
            .into(),
        )
    }

    /// What the 2xx to a request of theirs says about the session timer.
    fn session_answer(&self, req: &Request) -> timer::Answer {
        if !self.cfg.session_timers {
            return timer::Answer::None;
        }
        let peer_supports = util::headers_all(&req.headers, "Supported")
            .into_iter()
            .chain(util::headers_all(&req.headers, "Require"))
            .any(timer::lists_timer);
        timer::answer(
            util::header(&req.headers, "Session-Expires"),
            util::header(&req.headers, "Min-SE"),
            peer_supports,
            self.cfg.session_expires_secs,
            self.cfg.min_se_secs,
        )
    }

    /// The session-timer headers of a request of ours inside the dialog.
    /// With a timer in force we keep our role: as the sender of this
    /// request, "we refresh" is `refresher=uac`.
    fn session_request_headers(&self, c: &CallRt) -> Vec<Header> {
        if !self.cfg.session_timers {
            return Vec::new();
        }
        let header = match c.session {
            Some(a) => timer::SessionExpires {
                secs: a.secs.max(c.session_secs.min(a.secs)),
                refresher: Some(if a.we_refresh {
                    timer::Refresher::Uac
                } else {
                    timer::Refresher::Uas
                }),
            },
            None => timer::SessionExpires {
                secs: c.session_secs,
                refresher: None,
            },
        };
        vec![
            self.supported(),
            Header::SessionExpires(header.render().into()),
            Header::MinSE(self.cfg.min_se_secs.to_string().into()),
        ]
    }

    /// (Re)starts the session timer of a call from its agreed state.
    fn arm_session(&mut self, id: CallId) {
        let Some(c) = self.call_mut(id) else { return };
        c.session_gen += 1;
        let generation = c.session_gen;
        match c.session {
            Some(a) if a.we_refresh => self.after(
                a.refresh_after(),
                Timer::SessionRefresh {
                    call: id,
                    generation,
                },
            ),
            Some(a) => self.after(
                a.expire_after(),
                Timer::SessionExpire {
                    call: id,
                    generation,
                },
            ),
            None => {}
        }
    }

    /// Our turn to refresh: UPDATE without a body when the peer allows it,
    /// else a re-INVITE with the current description.
    pub fn on_session_refresh(&mut self, id: CallId, generation: u64) {
        let Some(c) = self.call(id) else { return };
        if c.session_gen != generation || c.ended || !c.answered {
            return;
        }
        if c.reinvite_busy {
            // A re-INVITE of ours is in flight; its answer refreshes too.
            return self.after(
                Duration::from_secs(5),
                Timer::SessionRefresh {
                    call: id,
                    generation,
                },
            );
        }
        if !c.peer_update {
            let hold = c.local_hold;
            let _ = self.send_reinvite(id, hold);
            return;
        }
        let headers = self.session_request_headers(c);
        let (dialog, post) = (c.dialog.clone(), self.mail.clone());
        self.mail.spawn(async move {
            let result = dialog
                .update(Some(headers), None)
                .await
                .map_err(|e| e.to_string());
            post.post(Ev::RefreshDone {
                call: id,
                generation,
                result,
            });
        });
    }

    pub fn on_refresh_done(
        &mut self,
        id: CallId,
        generation: u64,
        result: Result<Option<Response>, String>,
    ) {
        let enabled = self.cfg.session_timers;
        let Some(c) = self.call_mut(id) else { return };
        if c.session_gen != generation || c.ended {
            return;
        }
        match result {
            Ok(Some(resp)) if (200..300).contains(&resp.status_code.code()) => {
                c.session = enabled
                    .then(|| timer::from_response(util::header(&resp.headers, "Session-Expires")))
                    .flatten();
                self.arm_session(id);
            }
            Ok(Some(resp)) if resp.status_code.code() == 422 => {
                let min = util::header(&resp.headers, "Min-SE")
                    .and_then(|m| m.split(';').next()?.trim().parse::<u32>().ok());
                match (min, c.session.as_mut()) {
                    (Some(min), Some(a)) if min > a.secs => {
                        a.secs = min;
                        c.session_secs = min;
                        self.on_session_refresh(id, generation);
                    }
                    _ => log::warn!("sip: call {}: session refresh refused with 422", id.0),
                }
            }
            Ok(Some(resp)) if matches!(resp.status_code.code(), 405 | 501) => {
                // UPDATE is not accepted after all: refresh by re-INVITE.
                c.peer_update = false;
                self.on_session_refresh(id, generation);
            }
            Ok(Some(resp)) if !matches!(resp.status_code.code(), 408 | 481) => {
                log::warn!(
                    "sip: call {}: session refresh answered {}",
                    id.0,
                    resp.status_code
                );
            }
            _ => {
                self.hangup_dialog(id);
                self.end(
                    id,
                    EndCause::Error("the far end stopped answering".into()),
                    true,
                );
            }
        }
    }

    /// The other side was to refresh and did not: the session is over.
    pub fn on_session_expire(&mut self, id: CallId, generation: u64) {
        let Some(c) = self.call(id) else { return };
        if c.session_gen != generation || c.ended || c.session.is_none_or(|a| a.we_refresh) {
            return;
        }
        log::warn!("sip: call {}: the session timer ran out; hanging up", id.0);
        let dialog = c.dialog.clone();
        self.mail.spawn(async move {
            let _ = dialog
                .bye_with_reason("SIP;cause=408;text=\"Session expired\"".to_string())
                .await;
        });
        self.end(
            id,
            EndCause::Error("the session was not refreshed".into()),
            true,
        );
    }

    // ---------------------------------------------------------- transfer

    fn established(&self, id: CallId) -> Result<&CallRt, SipError> {
        match self.call(id) {
            Some(c) if c.answered && !c.ended => Ok(c),
            Some(_) => Err(SipError::BadState),
            None => Err(SipError::NoSuchCall),
        }
    }

    fn refer(
        &mut self,
        id: CallId,
        refer_to: String,
        consult: Option<CallId>,
    ) -> Result<(), SipError> {
        let c = self.established(id)?;
        if c.transferring {
            return Err(SipError::BadState);
        }
        let a = self.acct(c.acct).ok_or(SipError::NoSuchAccount)?;
        let me = format!("<sip:{}@{}>", a.cfg.user, a.cfg.host(c.alt).server);
        let (dialog, post) = (c.dialog.clone(), self.mail.clone());
        self.mail.spawn(async move {
            let headers = vec![Header::ReferredBy(me.into())];
            let result = dialog
                .refer(rsipstack::sip::ReferTo::from(refer_to), Some(headers), None)
                .await
                .map_err(|e| e.to_string());
            post.post(Ev::ReferDone { call: id, result });
        });
        if let Some(c) = self.call_mut(id) {
            c.transferring = true;
            c.consult = consult;
        }
        Ok(())
    }

    pub(crate) fn transfer(&mut self, id: CallId, target: &str) -> Result<(), SipError> {
        let acct = self.established(id)?.acct;
        let uri = self.dial_uri(acct, target)?;
        self.refer(id, format!("<{uri}>"), None)
    }

    pub(crate) fn transfer_attended(
        &mut self,
        id: CallId,
        consult: CallId,
    ) -> Result<(), SipError> {
        let k = self.established(consult)?;
        let d = k.dialog.id();
        let replaces = util::percent_encode(&format!(
            "{};to-tag={};from-tag={}",
            d.call_id, d.remote_tag, d.local_tag
        ));
        let base = k.peer.split('?').next().unwrap_or(&k.peer).to_string();
        self.established(id)?;
        self.refer(id, format!("<{base}?Replaces={replaces}>"), Some(consult))
    }

    pub fn on_refer_done(&mut self, id: CallId, result: Result<Option<Response>, String>) {
        let ok = matches!(&result, Ok(Some(r)) if (200..300).contains(&r.status_code.code()));
        if !ok {
            log::info!("sip: call {}: REFER was not accepted", id.0);
            let code = result.ok().flatten().map_or(0, |r| r.status_code.code());
            self.transfer_failed(id, code);
        }
        // Accepted: the NOTIFYs carry the outcome.
    }

    pub(crate) fn info_dtmf(&self, id: CallId, digit: char) -> Result<(), SipError> {
        let dialog = self.established(id)?.dialog.clone();
        let body = format!("Signal={digit}\r\nDuration=100\r\n").into_bytes();
        self.mail.spawn(async move {
            let headers = vec![Header::ContentType(
                "application/dtmf-relay".to_string().into(),
            )];
            let _ = dialog.info(Some(headers), Some(body)).await;
        });
        Ok(())
    }
}

/// What `invite_for` needs before the call record exists.
struct PendingCall {
    acct: AccountId,
    /// `Session-Expires` to ask for.
    session_secs: u32,
    replaces: Option<String>,
    referred_by: Option<String>,
    /// Extra headers from the caller of `dial` (an app).
    headers: Vec<(String, String)>,
}

/// Whether a message's `Allow` lists UPDATE.
fn allows_update(msg: &impl rsipstack::sip::HasHeaders) -> bool {
    util::headers_all(msg.headers(), "Allow")
        .into_iter()
        .any(|a| {
            a.split(',')
                .any(|m| m.trim().eq_ignore_ascii_case("UPDATE"))
        })
}

/// The session-timer headers of a 2xx.
fn session_reply_headers(header: &timer::SessionExpires, require: bool) -> Vec<Header> {
    let mut out = vec![Header::SessionExpires(header.render().into())];
    if require {
        out.push(Header::Require("timer".to_string().into()));
    }
    out
}

/// The status code of a `message/sipfrag` body (`SIP/2.0 200 OK`).
fn sipfrag_status(text: &str) -> Option<u16> {
    let line = text.lines().next()?;
    let mut f = line.split_whitespace();
    if !f.next()?.starts_with("SIP/") {
        return None;
    }
    f.next()?.parse().ok()
}

/// The display name alone.  The configured caller ID can be a whole
/// name-addr (`"Jack's Desk" <020>`, as the PBX provisions it); only the
/// name belongs in From.
fn display_name(configured: &str) -> String {
    let name = configured.split('<').next().unwrap_or(configured);
    name.trim().trim_matches('"').trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::{display_name, sipfrag_status};

    #[test]
    fn display_name_forms() {
        assert_eq!(display_name("\"Jack's Desk\" <020>"), "Jack's Desk");
        assert_eq!(display_name("Front Desk"), "Front Desk");
        assert_eq!(display_name("<020>"), "");
        assert_eq!(display_name(""), "");
    }

    #[test]
    fn sipfrag() {
        assert_eq!(sipfrag_status("SIP/2.0 200 OK\r\n"), Some(200));
        assert_eq!(sipfrag_status("SIP/2.0 100 Trying"), Some(100));
        assert_eq!(sipfrag_status("garbage"), None);
    }
}
