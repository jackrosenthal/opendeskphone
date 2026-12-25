//! The user-agent core: the state of accounts, calls, and subscriptions.
//! Dialogs, registration, and subscriptions are `rsipstack`'s dialog
//! layer; helper jobs await its futures and post the outcomes back as
//! [`Ev`]s, and the core reports to the application as [`UaEvent`]s.

use crate::config::{AccountConfig, LocalCalls, UaConfig};
use crate::jobs::{Mail, Queue};
use crate::sdp::{Crypto, Sdp, SrtpPolicy};
use crate::ua::CallStatus;
use crate::util::{self, NameAddr, SipUri};
use crate::{
    AccountId, CallId, IncomingMessage, Media, MediaOffer, Resolver, ServerEvent, SrtpMode,
    T38Media, Transport, UaEvent,
};
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::time::Duration;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use rsipstack::dialog::authenticate::{Credential, handle_client_authenticate};
use rsipstack::dialog::dialog::{DialogStateSender, TransactionHandle};
use rsipstack::dialog::dialog_layer::DialogLayer;
use rsipstack::dialog::invite_dialog::InviteDialog;
use rsipstack::dialog::registration::Registration;
#[cfg(feature = "subscriptions")]
use rsipstack::dialog::subscription::ClientSubscriptionDialog;
use rsipstack::sip::prelude::HeadersExt;
use rsipstack::sip::{Header, Request, Response, StatusCode, Uri};
use rsipstack::transaction::endpoint::EndpointInnerRef;
use rsipstack::transaction::key::{TransactionKey, TransactionRole};
use rsipstack::transaction::transaction::{Transaction, TransactionEventSender};
use rsipstack::transport::SipAddr;

/// State the core shares with the stack's inspectors.
pub(crate) type Shared<T> = Arc<Mutex<CriticalSectionRawMutex, RefCell<T>>>;

pub(crate) fn shared<T>(v: T) -> Shared<T> {
    Arc::new(Mutex::new(RefCell::new(v)))
}

/// Where the core sends a result that someone outside waits for.
pub(crate) type Reply<T> = Box<dyn FnOnce(T) + Send>;

/// How long an ended call's dialog stays matched, for retransmissions.
const LINGER: Duration = Duration::from_secs(32);

/// The outcome of one REGISTER exchange.
pub(crate) struct RegOutcome {
    /// Final status, or 0 when there was no answer.
    pub code: u16,
    pub reason: String,
    pub granted: u32,
    pub min_expires: Option<u32>,
    /// Our address as the registrar saw it (Via `received`/`rport`).
    pub public: Option<rsipstack::sip::HostWithPort>,
    /// The far end of the TCP or TLS connection the exchange used.
    pub flow: Option<SipAddr>,
}

/// What the core's jobs report.
pub(crate) enum Ev {
    InviteDone {
        call: CallId,
        result: Result<Option<Response>, String>,
    },
    ReinviteDone {
        call: CallId,
        hold: bool,
        /// The offer was a switch to (or a refresh of) T.38.
        t38: bool,
        result: Result<Option<Response>, String>,
    },
    ReferDone {
        call: CallId,
        result: Result<Option<Response>, String>,
    },
    /// The answer to a session refresh sent as UPDATE.
    RefreshDone {
        call: CallId,
        generation: u64,
        result: Result<Option<Response>, String>,
    },
    /// The SDP answer in the ACK of an offerless (re-)INVITE.
    AckBody {
        call: CallId,
        body: Vec<u8>,
    },
    Registered {
        acct: AccountId,
        generation: u64,
        outcome: RegOutcome,
    },
    #[cfg(feature = "subscriptions")]
    Subscribed {
        sub: u32,
        generation: u64,
        result: Result<Option<Response>, String>,
    },
    Timer(Timer),
    /// A TCP or TLS connection to this address closed.
    FlowClosed(SipAddr),
}

#[derive(Clone, Debug)]
pub(crate) enum Timer {
    Register {
        acct: AccountId,
        generation: u64,
    },
    Keepalive {
        acct: AccountId,
        generation: u64,
    },
    StreamKeepalive {
        generation: u64,
    },
    #[cfg(feature = "subscriptions")]
    Subscribe {
        sub: u32,
        generation: u64,
    },
    /// Forget an ended call.
    Linger {
        call: CallId,
    },
    /// Retry a hold change that could not be sent yet.
    HoldRetry {
        call: CallId,
    },
    /// Time for us to refresh a session (RFC 4028).
    SessionRefresh {
        call: CallId,
        generation: u64,
    },
    /// The other side did not refresh the session in time.
    SessionExpire {
        call: CallId,
        generation: u64,
    },
}

/// Registration state of one account.  The REGISTER exchanges themselves
/// are `rsipstack`'s [`Registration`]; the failover between the primary
/// and alternate host is ours.
pub(crate) struct Acct {
    pub cfg: AccountConfig,
    /// Using the alternate host.
    pub alt: bool,
    pub generation: u64,
    pub fails: u32,
    pub registered: bool,
    pub reg: Arc<embassy_sync::mutex::Mutex<CriticalSectionRawMutex, Registration>>,
    /// The address the registrar sees us at, for NAT-aware Contacts.
    pub public: Option<rsipstack::sip::HostWithPort>,
    /// The far end of the registration's TCP or TLS connection.
    pub flow: Option<SipAddr>,
    /// The host of the last successful registration (`true`: the
    /// alternate), to notice a change of server.
    pub served_by_alt: Option<bool>,
}

pub(crate) struct CallRt {
    pub id: CallId,
    pub acct: AccountId,
    pub alt: bool,
    pub dialog: InviteDialog,
    /// Call-ID and our tag: what identifies the dialog in state events
    /// before and after the remote tag is known.
    pub key: (String, String),
    pub outgoing: bool,
    /// Incoming and unanswered: the transaction's response channel and
    /// request, for the one response the layer cannot build (a redirect).
    pub server: Option<(TransactionEventSender, Request)>,
    /// Ours; an incoming call has it once answered.
    pub media: MediaOffer,
    pub session_id: u64,
    pub sdp_version: u64,
    /// Our outstanding offer.
    pub offer: Option<Sdp>,
    /// Their offer, kept until we answer.
    pub remote_offer: Option<Sdp>,
    pub srtp_mode: SrtpMode,
    /// SRTP in the offers we make now.
    pub srtp: SrtpPolicy,
    pub key_material: Option<Crypto>,
    pub neg: Option<Media>,
    /// The T.38 stream that replaced the audio.
    pub t38: Option<T38Media>,
    /// A switch to T.38 waits for a re-INVITE to finish.
    pub t38_wanted: bool,
    pub local_hold: bool,
    pub remote_hold: bool,
    /// A re-INVITE of ours is in flight.
    pub reinvite_busy: bool,
    /// The local address changed since the peer last had our description:
    /// offer it again.
    pub reoffer: bool,
    /// The hold state to move to once the current re-INVITE finishes.
    pub hold_wanted: Option<bool>,
    pub answered: bool,
    pub ended: bool,
    /// A REFER of ours is in progress.
    pub transferring: bool,
    /// The consultation call of our attended transfer.
    pub consult: Option<CallId>,
    /// Incoming with Replaces: the call it takes over once answered.
    pub replaced: Option<CallId>,
    /// The call whose REFER this call follows.
    pub refer_from: Option<CallId>,
    pub replaces: Option<String>,
    pub referred_by: Option<String>,
    /// Headers an app asked for on the INVITE (kept for a retry).
    pub extra_headers: Vec<(String, String)>,
    /// The INVITE was sent again already (a 3xx, a 422, or a 488 to
    /// optional SRTP).
    pub retried: bool,
    /// The other party's URI (as dialed, or their From).
    pub peer: String,
    /// The session timer in force, if any, and the generation of its
    /// pending timer event.
    pub session: Option<crate::timer::Agreed>,
    pub session_gen: u64,
    /// The interval we ask for (raised by a 422).
    pub session_secs: u32,
    /// What the 2xx to their INVITE says about the session timer.
    pub session_answer: Option<(crate::timer::SessionExpires, bool, crate::timer::Agreed)>,
    /// The peer's `Allow` lists UPDATE (the cheaper refresh).
    pub peer_update: bool,
}

#[cfg(feature = "subscriptions")]
pub(crate) enum SubKind {
    /// `presence` event for a watched contact: the contact's line state
    /// and the user's status in one document.
    Blf(String),
    Mwi,
}

#[cfg(feature = "subscriptions")]
pub(crate) struct Sub {
    pub id: u32,
    pub kind: SubKind,
    pub acct: AccountId,
    pub uri: String,
    pub call_id: String,
    pub local_tag: String,
    /// Empty until the notifier's tag is known.
    pub remote_tag: String,
    pub dialog: Option<ClientSubscriptionDialog>,
    pub generation: u64,
}

pub(crate) struct Core {
    pub cfg: UaConfig,
    pub resolver: Arc<dyn Resolver>,
    pub inner: EndpointInnerRef,
    pub layer: Arc<DialogLayer>,
    pub dialog_tx: DialogStateSender,
    pub mail: Arc<Mail>,
    pub events: Arc<Queue<UaEvent>>,
    pub messages: Arc<Queue<IncomingMessage>>,
    pub local_port: u16,
    pub accts: Vec<Acct>,
    pub calls: Vec<CallRt>,
    #[cfg(feature = "subscriptions")]
    pub subs: Vec<Sub>,
    #[cfg(feature = "subscriptions")]
    pub next_sub: u32,
    pub next_call: u32,
    /// Call-IDs of CANCELs that said the call was answered elsewhere.
    pub elsewhere: Shared<Vec<String>>,
    pub streams: Shared<Streams>,
    /// Calls from before the last change of address, by Call-ID, with the
    /// address their Contact now names.
    pub moved: Shared<BTreeMap<String, rsipstack::sip::HostWithPort>>,
    pub transports: Arc<dyn crate::transport::Transports>,
    /// Counts the stream keepalive timer's restarts; 0 before the first.
    pub keepalive: u64,
    /// Stream ports we accept connections on.
    pub tcp_listening: Option<u16>,
    pub tls_listening: Option<u16>,
    /// The addresses of the accounts' servers and outbound proxies, each
    /// with whether its account registers, for [`LocalCalls`]; and the
    /// generation of the configuration they were resolved for.
    pub servers: Shared<(u64, Vec<(core::net::IpAddr, bool)>)>,
    pub servers_generation: u64,
}

/// The address a request came from: its top Via's `received`, else the
/// Via's host.
fn source_ip(req: &Request) -> Option<core::net::IpAddr> {
    let via = req.via_header().ok()?;
    let (_, at) = rsipstack::transport::SipConnection::parse_target_from_via(via).ok()?;
    match at.host {
        rsipstack::sip::Host::IpAddr(ip) => Some(ip),
        rsipstack::sip::Host::Domain(_) => None,
    }
}

pub(crate) fn sip_transport(t: Transport) -> rsipstack::sip::Transport {
    match t {
        Transport::Udp => rsipstack::sip::Transport::Udp,
        Transport::Tcp => rsipstack::sip::Transport::Tcp,
        Transport::Tls => rsipstack::sip::Transport::Tls,
    }
}

pub(crate) fn uri(text: &str) -> Result<Uri, String> {
    Uri::try_from(text).map_err(|e| format!("bad URI {text}: {e}"))
}

/// `;transport=` suffix for URIs we write.
pub(crate) fn transport_param(t: Transport) -> &'static str {
    match t {
        Transport::Udp => "",
        Transport::Tcp => ";transport=tcp",
        Transport::Tls => ";transport=tls",
    }
}

impl Core {
    /// Posts `t` after `d`.
    pub fn after(&self, d: Duration, t: Timer) {
        self.mail.after(d, t);
    }

    pub fn emit(&self, ev: UaEvent) {
        self.events.push(ev);
    }

    pub fn new_call_id(&mut self) -> CallId {
        self.next_call += 1;
        CallId(self.next_call)
    }

    pub fn acct(&self, id: AccountId) -> Option<&Acct> {
        self.accts.iter().find(|a| a.cfg.id == id)
    }
    pub fn acct_mut(&mut self, id: AccountId) -> Option<&mut Acct> {
        self.accts.iter_mut().find(|a| a.cfg.id == id)
    }
    pub fn call(&self, id: CallId) -> Option<&CallRt> {
        self.calls.iter().find(|c| c.id == id)
    }
    pub fn call_mut(&mut self, id: CallId) -> Option<&mut CallRt> {
        self.calls.iter_mut().find(|c| c.id == id)
    }

    pub fn status(c: &CallRt) -> CallStatus {
        CallStatus {
            outgoing: c.outgoing,
            answered: c.answered,
            ended: c.ended,
            local_hold: c.local_hold,
            remote_hold: c.remote_hold,
            holding: c.local_hold || c.hold_wanted == Some(true),
            media: c.neg.is_some(),
            dtmf_events: c
                .neg
                .as_ref()
                .is_some_and(|n| n.telephone_event_tx_pt.is_some()),
            redirectable: c.server.is_some(),
        }
    }

    pub fn local_hostport(&self) -> String {
        core::net::SocketAddr::new(self.cfg.local_ip, self.port_for(Transport::Udp)).to_string()
    }

    fn local_addr(&self) -> SipAddr {
        SipAddr::from(core::net::SocketAddr::new(
            self.cfg.local_ip,
            self.port_for(Transport::Udp),
        ))
    }

    /// The port peers reach us on over `t`: the listener's for a stream
    /// transport we listen on, else the UDP port.
    pub fn port_for(&self, t: Transport) -> u16 {
        if let Some(lent) = self.cfg.lent_ports {
            return match t {
                Transport::Tls => lent.sips,
                _ => lent.sip,
            };
        }
        match t {
            Transport::Tcp => self.tcp_listening,
            Transport::Tls => self.tls_listening,
            Transport::Udp => None,
        }
        .unwrap_or(self.local_port)
    }

    /// Our Contact URI for an account: the stack's NAT-aware form (the
    /// address the registrar saw, when it differs from ours).
    pub fn contact_uri(
        &self,
        user: &str,
        public: Option<rsipstack::sip::HostWithPort>,
        t: Transport,
    ) -> Uri {
        let local = SipAddr::from(core::net::SocketAddr::new(
            self.cfg.local_ip,
            self.port_for(t),
        ));
        let mut uri = Registration::create_nat_aware_contact(user, public, &local).uri;
        if t != Transport::Udp {
            uri.params
                .push(rsipstack::sip::Param::Transport(sip_transport(t)));
        }
        uri
    }

    pub fn account_contact(&self, a: &Acct) -> Uri {
        self.contact_uri(&a.cfg.user, a.public.clone(), a.cfg.host(a.alt).transport)
    }

    pub fn credential(a: &Acct) -> Credential {
        let (auth_user, password) = a.cfg.credentials(a.alt);
        Credential {
            username: a.cfg.user.clone(),
            password,
            realm: None,
            auth_username: Some(auth_user),
        }
    }

    /// `sip:server[:port][;transport=x]` of an account's current host, with
    /// an optional user part.  The port is written whenever it is not the
    /// transport's default, because the stack routes by the URI alone.
    pub fn host_uri(a: &Acct, user: Option<&str>) -> String {
        let h = a.cfg.host(a.alt);
        let default = if h.transport == Transport::Tls {
            5061
        } else {
            5060
        };
        let port = if h.effective_port() == default {
            String::new()
        } else {
            format!(":{}", h.effective_port())
        };
        let user = user.map(|u| format!("{u}@")).unwrap_or_default();
        format!(
            "sip:{user}{}{port}{}",
            h.server,
            transport_param(h.transport)
        )
    }

    /// The transport address for `host:port` over `t`.
    pub fn addr(host: &str, port: u16, t: Transport) -> Result<SipAddr, String> {
        use rsipstack::sip::{Host, HostWithPort};
        let host = Host::try_from(host.trim_matches(|c| c == '[' || c == ']'))
            .map_err(|e| format!("bad host {host}: {e}"))?;
        Ok(SipAddr {
            r#type: Some(sip_transport(t)),
            addr: HostWithPort {
                host,
                port: Some(port.into()),
            },
        })
    }

    /// Where a new request for `uri` goes: the outbound proxy when one is
    /// configured, else wherever the URI itself points (RFC 3261 8.1.2).
    pub fn request_dest(&self, a: &Acct, uri: &str) -> Result<(SipAddr, Transport), String> {
        let h = a.cfg.host(a.alt);
        if !a.cfg.outbound_proxy.is_empty() {
            let u = SipUri::parse(&format!("sip:{}", a.cfg.outbound_proxy))
                .ok_or("bad outbound proxy")?;
            let port = u.port.unwrap_or(if h.transport == Transport::Tls {
                5061
            } else {
                5060
            });
            return Ok((Self::addr(&u.host, port, h.transport)?, h.transport));
        }
        let u = SipUri::parse(uri).ok_or_else(|| format!("bad URI {uri}"))?;
        let t = match u.param("transport").map(str::to_ascii_lowercase).as_deref() {
            Some("tcp") => Transport::Tcp,
            Some("tls") => Transport::Tls,
            Some("udp") => Transport::Udp,
            _ if u.secure => Transport::Tls,
            _ => h.transport,
        };
        let default = if t == Transport::Tls { 5061 } else { 5060 };
        let port = match u.port {
            Some(p) => p,
            None if u.host.eq_ignore_ascii_case(&h.server) && t == h.transport => {
                h.effective_port()
            }
            None => default,
        };
        Ok((Self::addr(&u.host, port, t)?, t))
    }

    // ------------------------------------- requests outside any dialog

    /// Builds a request that belongs to no dialog (MESSAGE, OPTIONS,
    /// PUBLISH, and the seed of a subscription).  The dialog layer has no
    /// call for these, so they ride a plain transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn make_request(
        &self,
        method: rsipstack::sip::Method,
        target: &str,
        from_uri: &str,
        from_tag: &str,
        to: &str,
        to_tag: Option<&str>,
        call_id: &str,
        cseq: u32,
        transport: Transport,
        contact: Option<Uri>,
        headers: Vec<Header>,
        body: Vec<u8>,
    ) -> Result<Request, String> {
        let mut via_addr = self.local_addr();
        via_addr.r#type = Some(sip_transport(transport));
        let via = self
            .inner
            .get_via(Some(via_addr), None)
            .map_err(|e| e.to_string())?;
        let from = rsipstack::sip::typed::From {
            display_name: None,
            uri: uri(from_uri)?,
            params: vec![],
        }
        .with_tag(from_tag.into());
        let mut to = rsipstack::sip::typed::To {
            display_name: None,
            uri: uri(to)?,
            params: vec![],
        };
        if let Some(tag) = to_tag {
            to = to.with_tag(tag.into());
        }
        let mut req = self.inner.make_request(
            method,
            uri(target)?,
            via,
            from,
            to,
            cseq,
            Some(call_id.to_string().into()),
        );
        if let Some(c) = contact {
            req.headers.push(
                rsipstack::sip::typed::Contact {
                    display_name: None,
                    uri: c,
                    params: vec![],
                }
                .into(),
            );
        }
        for h in headers {
            req.headers.push(h);
        }
        req.body = body;
        Ok(req)
    }

    /// Runs one out-of-dialog client transaction, answering a digest
    /// challenge once with the stack's authenticator.
    pub async fn transact(
        inner: EndpointInnerRef,
        req: Request,
        dest: SipAddr,
        cred: Option<Credential>,
    ) -> Result<Response, String> {
        let mut seq = req
            .cseq_header()
            .ok()
            .and_then(|c| c.seq().ok())
            .unwrap_or(1);
        let key = TransactionKey::from_request(&req, TransactionRole::Client)
            .map_err(|e| e.to_string())?;
        let mut tx = Transaction::new_client(key, req, inner, None);
        tx.destination = Some(dest.clone());
        tx.send().await.map_err(|e| e.to_string())?;
        let mut answered = false;
        while let Some(msg) = tx.receive().await {
            let rsipstack::sip::SipMessage::Response(resp) = msg else {
                continue;
            };
            match resp.status_code.code() {
                0..=199 => {}
                401 | 407 if !answered && cred.is_some() => {
                    answered = true;
                    seq += 1;
                    let cred = cred.as_ref().expect("checked");
                    tx = handle_client_authenticate(seq, &tx, resp, cred)
                        .await
                        .map_err(|e| e.to_string())?;
                    tx.destination = Some(dest.clone());
                    tx.send().await.map_err(|e| e.to_string())?;
                }
                _ => return Ok(resp),
            }
        }
        Err("no answer".into())
    }

    // ------------------------------------------------------- server side

    /// Answers a transaction that belongs to no dialog and keeps it alive
    /// until it has absorbed retransmissions (and the ACK of an INVITE).
    pub fn reply(&self, mut tx: Transaction, code: u16, headers: Vec<Header>) {
        self.mail.spawn(async move {
            if let Err(e) = tx.reply_with(StatusCode::from(code), headers, None).await {
                log::debug!("sip: could not answer: {e}");
            }
            if tx.original.method == rsipstack::sip::Method::Invite {
                while tx.receive().await.is_some() {}
            }
        });
    }

    /// Answers an in-dialog request the layer surfaced with a handle.
    pub fn respond(
        &self,
        handle: TransactionHandle,
        code: u16,
        headers: Vec<Header>,
        body: Option<Vec<u8>>,
    ) {
        self.mail.spawn(async move {
            let headers = (!headers.is_empty()).then_some(headers);
            if handle
                .respond(StatusCode::from(code), headers, body)
                .await
                .is_err()
            {
                log::debug!("sip: the request was gone before it could be answered");
            }
        });
    }

    /// Lets the layer run a request that matched one of its dialogs.
    pub fn dispatch(&self, mut dialog: rsipstack::dialog::dialog::Dialog, mut tx: Transaction) {
        self.mail.spawn(async move {
            if let Err(e) = dialog.handle(&mut tx).await {
                log::debug!("sip: dialog request failed: {e}");
            }
            // A server INVITE transaction still has to see its ACK (or
            // time out); dropping it now would cancel its timers.
            if tx.original.method == rsipstack::sip::Method::Invite {
                while tx.receive().await.is_some() {}
            }
        });
    }

    // ------------------------------------------------------------- state

    /// The application event a request carries.  Stock's app engine takes
    /// its name from `X-Digium-Event-Name`, `X-Event-Name`, or
    /// `X-Event-Type` (the last one present wins).
    pub fn server_event(req: &Request, method: &str) -> Option<ServerEvent> {
        let name = req
            .headers
            .iter()
            .filter(|h| {
                ["x-digium-event-name", "x-event-name", "x-event-type"]
                    .iter()
                    .any(|n| h.name().eq_ignore_ascii_case(n))
            })
            .map(|h| h.value().trim().to_string())
            .filter(|v| !v.is_empty())
            .last()?;
        let kind = util::header(&req.headers, "X-Event-Type")
            .unwrap_or("")
            .trim();
        let sdp = util::header(&req.headers, "Content-Type")
            .is_some_and(|c| c.to_ascii_lowercase().contains("sdp"));
        let data = match util::header(&req.headers, "X-Event-Data") {
            Some(d) => d.trim().to_string(),
            None if !sdp => String::from_utf8_lossy(&req.body).into_owned(),
            None => String::new(),
        };
        Some(ServerEvent {
            name,
            kind: kind.to_string(),
            data,
            method: method.to_string(),
        })
    }

    /// The account an incoming out-of-dialog request is for: the one whose
    /// user matches the request URI or To, else the first.
    /// Resolves the accounts' servers and outbound proxies for
    /// [`Self::takes_call`].
    pub fn resolve_servers(&mut self) {
        self.servers_generation += 1;
        let generation = self.servers_generation;
        let servers = self.servers.clone();
        let store = move |found| {
            servers.lock(|s| {
                let mut s = s.borrow_mut();
                if s.0 < generation {
                    *s = (generation, found);
                }
            })
        };
        if self.cfg.local_calls == LocalCalls::Any {
            return store(Vec::new());
        }
        let mut targets = Vec::new();
        for a in &self.accts {
            let registers = a.cfg.register;
            for h in core::iter::once(&a.cfg.primary).chain(&a.cfg.alternate) {
                if !h.server.is_empty() {
                    targets.push((h.server.clone(), h.effective_port(), h.transport, registers));
                }
            }
            let proxy = Some(&a.cfg.outbound_proxy)
                .filter(|p| !p.is_empty())
                .and_then(|p| SipUri::parse(&format!("sip:{p}")));
            if let Some(u) = proxy {
                let t = a.cfg.primary.transport;
                targets.push((u.host, u.port.unwrap_or(5060), t, registers));
            }
        }
        let resolver = self.resolver.clone();
        self.mail.spawn(async move {
            let mut found = Vec::new();
            for (host, port, t, registers) in targets {
                match resolver.resolve(&host, port, t).await {
                    Ok(addr) => found.push((addr.ip(), registers)),
                    Err(e) => log::warn!("sip: {e}: its calls count as local calls"),
                }
            }
            store(found);
        });
    }

    /// Whether `req`, a call, comes from where [`LocalCalls`] allows.
    pub fn takes_call(&self, req: &Request) -> bool {
        let rule = self.cfg.local_calls;
        if rule == LocalCalls::Any {
            return true;
        }
        let Some(from) = source_ip(req) else {
            return false;
        };
        self.servers.lock(|s| {
            s.borrow()
                .1
                .iter()
                .any(|&(ip, registers)| ip == from && (registers || rule == LocalCalls::Servers))
        })
    }

    pub fn account_for(&self, req: &Request) -> Option<AccountId> {
        let ruri_user = SipUri::parse(&req.uri.to_string())
            .map(|u| u.user)
            .unwrap_or_default();
        let to_user = util::header(&req.headers, "To")
            .map(|t| NameAddr::parse(t).user())
            .unwrap_or_default();
        self.accts
            .iter()
            .find(|a| a.cfg.user == ruri_user)
            .or_else(|| self.accts.iter().find(|a| a.cfg.user == to_user))
            .or(self.accts.first())
            .map(|a| a.cfg.id)
    }

    /// Forgets the stream connections, after a change of address.
    pub fn drop_streams(&mut self) {
        let layer = &self.inner.transport_layer;
        let open = self.streams.lock(|s| {
            let mut streams = s.borrow_mut();
            streams.ours.clear();
            core::mem::take(&mut streams.open)
        });
        for conn in open {
            layer.remove_connection(&conn);
            self.mail.spawn(async move {
                let _ = conn.close().await;
            });
        }
    }

    pub fn handle(&mut self, ev: Ev) {
        match ev {
            Ev::InviteDone { call, result } => self.on_invite_done(call, result),
            Ev::ReinviteDone {
                call,
                hold,
                t38,
                result,
            } => self.on_reinvite_done(call, hold, t38, result),
            Ev::ReferDone { call, result } => self.on_refer_done(call, result),
            Ev::RefreshDone {
                call,
                generation,
                result,
            } => self.on_refresh_done(call, generation, result),
            Ev::AckBody { call, body } => self.on_ack_body(call, &body),
            Ev::Registered {
                acct,
                generation,
                outcome,
            } => self.on_registered(acct, generation, outcome),
            #[cfg(feature = "subscriptions")]
            Ev::Subscribed {
                sub,
                generation,
                result,
            } => self.on_subscribed(sub, generation, result),
            Ev::Timer(t) => match t {
                Timer::Register { acct, generation } => self.on_register_timer(acct, generation),
                Timer::Keepalive { acct, generation } => self.on_keepalive_timer(acct, generation),
                Timer::StreamKeepalive { generation } => self.on_stream_keepalive(generation),
                #[cfg(feature = "subscriptions")]
                Timer::Subscribe { sub, generation } => self.on_subscribe_timer(sub, generation),
                Timer::Linger { call } => self.on_linger(call),
                Timer::HoldRetry { call } => self.on_hold_retry(call),
                Timer::SessionRefresh { call, generation } => {
                    self.on_session_refresh(call, generation)
                }
                Timer::SessionExpire { call, generation } => {
                    self.on_session_expire(call, generation)
                }
            },
            Ev::FlowClosed(addr) => self.on_flow_closed(&addr),
        }
    }

    /// A new server transaction: the dialog layer takes what belongs to
    /// one of its dialogs; the rest is ours.
    pub fn on_incoming(&mut self, tx: Transaction) {
        use rsipstack::sip::Method as M;
        if let Some(dialog) = self.layer.match_dialog(&tx) {
            return self.dispatch(dialog, tx);
        }
        match tx.original.method.clone() {
            M::Invite => self.on_invite(tx),
            M::Ack | M::Cancel => {}
            M::Notify => self.on_stray_notify(tx),
            M::Message => {
                self.deliver_message(&tx.original.clone());
                self.reply(tx, 200, Vec::new());
            }
            M::Options => {
                let headers = vec![
                    Core::allow(),
                    rsipstack::sip::Header::Accept("application/sdp".to_string().into()),
                ];
                self.reply(tx, 200, headers);
            }
            M::Bye | M::Update | M::Info | M::Refer => self.reply(tx, 481, Vec::new()),
            M::Subscribe => self.reply(tx, 489, Vec::new()),
            _ => self.reply(tx, 405, Vec::new()),
        }
    }

    /// Forgets an ended call once retransmissions are over.
    fn on_linger(&mut self, id: CallId) {
        if let Some(c) = self.call(id).filter(|c| c.ended) {
            self.layer.remove_dialog(&c.dialog.id());
            let call_id = c.key.0.clone();
            self.moved.lock(|m| m.borrow_mut().remove(&call_id));
            self.calls.retain(|c| c.id != id);
        }
    }

    pub fn linger(&self, id: CallId) {
        self.after(LINGER, Timer::Linger { call: id });
    }
}

/// Notes CANCELs that carry `Reason: ...;text="Call completed elsewhere"`
/// (the dialog layer ends the call on a CANCEL without showing the
/// request, so this is where its Reason can be seen), and gives the
/// messages of [`Core::moved`] calls their new Contact (the layer keeps a
/// dialog's Contact for good).
pub(crate) struct Inspector {
    pub elsewhere: Shared<Vec<String>>,
    pub moved: Shared<BTreeMap<String, rsipstack::sip::HostWithPort>>,
}

impl rsipstack::transaction::endpoint::MessageInspector for Inspector {
    fn before_send(
        &self,
        mut msg: rsipstack::sip::SipMessage,
        _dest: Option<&SipAddr>,
    ) -> rsipstack::sip::SipMessage {
        use rsipstack::sip::prelude::ToTypedHeader;
        let headers = match &mut msg {
            rsipstack::sip::SipMessage::Request(r) => &mut r.headers,
            rsipstack::sip::SipMessage::Response(r) => &mut r.headers,
        };
        let moved = util::header(headers, "Call-ID")
            .and_then(|id| self.moved.lock(|m| m.borrow().get(id).cloned()));
        if let Some(host) = moved {
            for h in headers.iter_mut() {
                if let Header::Contact(c) = h {
                    if let Ok(mut contact) = c.typed() {
                        contact.uri.host_with_port = host.clone();
                        *h = contact.into();
                    }
                }
            }
        }
        msg
    }

    fn after_received(
        &self,
        msg: rsipstack::sip::SipMessage,
        _from: Option<&SipAddr>,
    ) -> rsipstack::sip::SipMessage {
        if let rsipstack::sip::SipMessage::Request(req) = &msg {
            if req.method == rsipstack::sip::Method::Cancel
                && util::header(&req.headers, "Reason")
                    .is_some_and(|r| r.to_ascii_lowercase().contains("elsewhere"))
            {
                if let Some(id) = util::header(&req.headers, "Call-ID") {
                    self.elsewhere.lock(|list| {
                        let mut list = list.borrow_mut();
                        if list.len() >= 16 {
                            list.remove(0);
                        }
                        list.push(id.to_string());
                    });
                }
            }
        }
        msg
    }
}

#[derive(Default)]
pub(crate) struct Streams {
    /// Registrars (as `TCP host:port`) to which a TCP connection of ours,
    /// marked, is open.
    pub ours: BTreeSet<String>,
    /// Every stream connection the stack has open.
    pub open: Vec<rsipstack::transport::SipConnection>,
}

/// Keeps [`Streams`]: forgets our TCP connections when they close, so the
/// next REGISTER opens (and marks) a new one, and tells the core.
pub(crate) struct StreamWatch(pub Shared<Streams>, pub Arc<Mail>);

#[async_trait::async_trait]
impl rsipstack::transaction::endpoint::TransportEventInspector for StreamWatch {
    async fn handle(
        &self,
        event: rsipstack::transport::TransportEvent,
    ) -> Option<rsipstack::transport::TransportEvent> {
        use rsipstack::transport::TransportEvent as E;
        let same = |a: &rsipstack::transport::SipConnection,
                    b: &rsipstack::transport::SipConnection| {
            a.get_addr() == b.get_addr() && a.get_remote_addr() == b.get_remote_addr()
        };
        let closed = self.0.lock(|streams| {
            let mut streams = streams.borrow_mut();
            match &event {
                E::New(conn) if conn.is_reliable() => streams.open.push(conn.clone()),
                // One dropped at a change of address is no longer listed: its
                // late close must not forget a newer connection to the same
                // registrar.
                E::Closed(conn) => {
                    if let Some(i) = streams.open.iter().position(|c| same(c, conn)) {
                        streams.open.remove(i);
                        let addr = conn.get_remote_addr()?;
                        streams.ours.remove(&addr.to_string());
                        return Some(addr.clone());
                    }
                }
                _ => {}
            }
            None
        });
        if let Some(addr) = closed {
            self.1.post(Ev::FlowClosed(addr));
        }
        Some(event)
    }
}
