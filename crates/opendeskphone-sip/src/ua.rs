//! The user agent's API: per-call primitives, and the events that report
//! what happened.  Each primitive borrows the core for one synchronous
//! step; the core reports through queues, so nothing re-enters it.

use crate::config::{LentPorts, UaConfig};
use crate::core::{Core, Shared, Streams, shared};
use crate::jobs::{Mail, Queue};
use crate::transport::Transports;
use crate::{
    AccountId, CallId, IncomingMessage, Media, MediaOffer, MessageLink, OutMessage, Resolver,
    StackResolver, UaEvent,
};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::net::IpAddr;
use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::{CriticalSectionRawMutex, NoopRawMutex, RawMutex};
use embassy_sync::signal::Signal;
use opendeskphone_sip_core::call::SipError;
use rsipstack::EndpointBuilder;
use rsipstack::dialog::dialog::DialogStateReceiver;
use rsipstack::dialog::dialog_layer::DialogLayer;
use rsipstack::transaction::TransactionReceiver;
use rsipstack::transaction::endpoint::Endpoint;

/// An outgoing call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dial {
    pub account: AccountId,
    /// A SIP URI, or digits to call on the account's server.
    pub target: String,
    pub media: MediaOffer,
    /// The Replaces header to send (an attended transfer's target).
    pub replaces: Option<String>,
    pub referred_by: Option<String>,
    /// The call whose REFER ([`crate::CallEvent::Referred`]) this call
    /// follows: its progress is reported there.
    pub refer_from: Option<CallId>,
    /// Extra INVITE headers.
    pub headers: Vec<(String, String)>,
}

impl Dial {
    pub fn new(account: AccountId, target: impl Into<String>, media: MediaOffer) -> Self {
        Dial {
            account,
            target: target.into(),
            media,
            replaces: None,
            referred_by: None,
            refer_from: None,
            headers: Vec::new(),
        }
    }
}

/// What a call is doing now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallStatus {
    pub outgoing: bool,
    pub answered: bool,
    pub ended: bool,
    pub local_hold: bool,
    pub remote_hold: bool,
    /// On hold, or a hold is waiting to be sent.
    pub holding: bool,
    /// Media is agreed.
    pub media: bool,
    /// The agreed media carries telephone events.
    pub dtmf_events: bool,
    /// Incoming and still answerable with a redirect.
    pub redirectable: bool,
}

/// An account's registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountStatus {
    pub registered: bool,
    /// Using the alternate host.
    pub alternate: bool,
}

type Receivers = (TransactionReceiver, DialogStateReceiver);

/// The SIP user agent.  `M` guards the core for the length of one
/// primitive: [`NoopRawMutex`] where one task uses the user agent, or a
/// lock that lets threads share it.  Not a critical section: the core
/// calls into the stack while it holds `M`, and the stack's threads take
/// critical sections.
pub struct Ua<M: RawMutex = NoopRawMutex> {
    core: Mutex<M, RefCell<Core>>,
    endpoint: Endpoint,
    mail: Arc<Mail>,
    events: Arc<Queue<UaEvent>>,
    messages: Arc<Queue<IncomingMessage>>,
    receivers: Mutex<M, RefCell<Option<Receivers>>>,
}

impl<M: RawMutex> Ua<M> {
    /// A user agent with signaling on `local_port`, configured with `cfg`.
    /// Add the transports' listeners to [`Ua::endpoint`] and serve it, and
    /// run [`Ua::run`].
    pub fn new(
        cfg: UaConfig,
        local_port: u16,
        transports: Arc<dyn Transports>,
        resolver: Arc<dyn Resolver>,
    ) -> Self {
        let elsewhere = shared(Vec::new());
        let moved = shared(Default::default());
        let streams: Shared<Streams> = shared(Streams::default());
        let mail = Arc::new(Mail::new());
        let endpoint = EndpointBuilder::new()
            .with_inspector(Box::new(crate::core::Inspector {
                elsewhere: elsewhere.clone(),
                moved: moved.clone(),
            }))
            .with_transport_inspector(Box::new(crate::core::StreamWatch(
                streams.clone(),
                mail.clone(),
            )))
            .with_user_agent(&cfg.user_agent)
            .with_domain_resolver(Box::new(StackResolver(resolver.clone())))
            .build();
        let incoming = endpoint
            .incoming_transactions()
            .expect("a new endpoint has its receiver");
        let inner = endpoint.inner.clone();
        let layer = Arc::new(DialogLayer::new(inner.clone()));
        let (dialog_tx, dialogs) = layer.new_dialog_state_channel();
        let events = Arc::new(Queue::new());
        let messages = Arc::new(Queue::new());
        let mut core = Core {
            cfg: UaConfig::new(cfg.user_agent.clone(), cfg.local_ip),
            resolver,
            inner,
            layer,
            dialog_tx,
            mail: mail.clone(),
            events: events.clone(),
            messages: messages.clone(),
            local_port,
            accts: Vec::new(),
            calls: Vec::new(),
            #[cfg(feature = "subscriptions")]
            subs: Vec::new(),
            #[cfg(feature = "subscriptions")]
            next_sub: 0,
            next_call: 0,
            elsewhere,
            streams,
            moved,
            transports: transports.clone(),
            keepalive: 0,
            tcp_listening: None,
            tls_listening: None,
            servers: shared((0, Vec::new())),
            servers_generation: 0,
        };
        transports.configure(&cfg);
        core.configure(cfg);
        Ua {
            core: Mutex::new(RefCell::new(core)),
            endpoint,
            mail,
            events,
            messages,
            receivers: Mutex::new(RefCell::new(Some((incoming, dialogs)))),
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut Core) -> R) -> R {
        self.core.lock(|c| f(&mut c.borrow_mut()))
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// The signaling port.
    pub fn local_port(&self) -> u16 {
        self.with(|c| c.local_port)
    }

    /// Handles requests, dialog changes, and timers, and runs the user
    /// agent's jobs.  Call once.
    pub async fn run(&self) -> ! {
        let receivers = self.receivers.lock(|r| r.borrow_mut().take());
        let (mut incoming, mut dialogs) = receivers.expect("Ua::run runs once");
        match select(
            self.mail.run_jobs(),
            self.serve(&mut incoming, &mut dialogs),
        )
        .await
        {
            Either::First(n) | Either::Second(n) => n,
        }
    }

    async fn serve(
        &self,
        incoming: &mut TransactionReceiver,
        dialogs: &mut DialogStateReceiver,
    ) -> ! {
        let (mut incoming, mut dialogs) = (Some(incoming), Some(dialogs));
        loop {
            while let Some(ev) = self.mail.pop() {
                self.with(|c| c.handle(ev));
            }
            let tx = async {
                match incoming.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => core::future::pending().await,
                }
            };
            let state = async {
                match dialogs.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => core::future::pending().await,
                }
            };
            use embassy_futures::select::{Either3, select3};
            match select3(tx, state, self.mail.posted()).await {
                Either3::First(Some(tx)) => self.with(|c| c.on_incoming(tx)),
                Either3::Second(Some(state)) => self.with(|c| c.on_dialog(state)),
                Either3::Third(()) => {}
                Either3::First(None) => incoming = None,
                Either3::Second(None) => dialogs = None,
            }
        }
    }

    /// The next event; one task consumes them.
    pub async fn next_event(&self) -> UaEvent {
        self.events.pop().await
    }

    /// The next MESSAGE that arrived, in or out of a dialog; one task
    /// consumes them.
    pub async fn next_message(&self) -> IncomingMessage {
        self.messages.pop().await
    }

    /// Applies a new configuration.  Accounts that did not change keep
    /// their registrations, unless the address changed.
    pub async fn reconfigure(&self, cfg: UaConfig) {
        self.with(|c| c.transports.configure(&cfg));
        self.move_to(cfg.local_ip, cfg.lent_ports).await;
        self.with(|c| c.configure(cfg));
    }

    /// Moves the user agent to `ip`, keeping the rest of its configuration
    /// as it is when the move completes.
    pub async fn set_address(&self, ip: IpAddr) {
        let lent = self.with(|c| c.cfg.lent_ports);
        self.move_to(ip, lent).await;
        self.with(|c| {
            let mut cfg = c.cfg.clone();
            cfg.local_ip = ip;
            c.configure(cfg);
        });
    }

    async fn move_to(&self, ip: IpAddr, lent: Option<LentPorts>) {
        let (transports, inner, old, port, tcp) = self.with(|c| {
            (
                c.transports.clone(),
                c.inner.clone(),
                (c.cfg.local_ip, c.cfg.lent_ports),
                lent.map_or(c.local_port, |l| l.sip),
                c.tcp_listening.map(|p| lent.map_or(p, |l| l.sip)),
            )
        });
        if (ip, lent) != old {
            match transports.readdress(&inner, ip, port, tcp).await {
                Ok(()) => self.with(|c| c.drop_streams()),
                Err(e) => log::error!("sip: cannot move to {ip}: {e}"),
            }
        }
    }

    /// The configuration in force.
    pub fn config(&self) -> UaConfig {
        self.with(|c| c.cfg.clone())
    }

    // ----------------------------------------------------------- accounts

    pub fn account(&self, id: AccountId) -> Option<AccountStatus> {
        self.with(|c| {
            c.acct(id).map(|a| AccountStatus {
                registered: a.registered,
                alternate: a.alt,
            })
        })
    }

    /// `sip:[user@]server[:port][;transport=x]` of an account's host in
    /// use.
    pub fn account_uri(&self, id: AccountId, user: Option<&str>) -> Option<String> {
        self.with(|c| c.acct(id).map(|a| Core::host_uri(a, user)))
    }

    /// The URI a [`crate::Watch`] subscribes to.
    #[cfg(feature = "subscriptions")]
    pub fn watch_uri(&self, account: AccountId, target: &str) -> Option<String> {
        self.with(|c| c.watch_uri(account, target))
    }

    /// Registers an account again now.
    pub fn reregister(&self, id: AccountId) {
        self.with(|c| c.start_registration(id))
    }

    /// Un-registers every account.
    pub fn unregister_all(&self) {
        self.with(|c| c.unregister_all())
    }

    /// PUBLISHes our presence on every registered account; `body` makes
    /// the PIDF document for an account's entity URI.
    #[cfg(feature = "subscriptions")]
    pub fn publish_presence(&self, body: impl Fn(&str) -> String) {
        self.with(|c| c.publish_presence(&body))
    }

    // -------------------------------------------------------------- calls

    /// An identifier for a new outgoing call.
    pub fn next_call_id(&self) -> CallId {
        self.with(|c| c.new_call_id())
    }

    /// The URI that `target` (a URI, or digits) dials on an account.
    pub fn dial_uri(&self, account: AccountId, target: &str) -> Result<String, SipError> {
        self.with(|c| c.dial_uri(account, target))
    }

    /// Places call `id`; returns its SIP Call-ID.
    pub fn call(&self, id: CallId, dial: Dial) -> Result<String, SipError> {
        self.with(|c| c.dial(id, dial))
    }

    pub fn status(&self, id: CallId) -> Option<CallStatus> {
        self.with(|c| c.call(id).map(Core::status))
    }

    /// Whether an incoming call's offer can be answered with `media`.
    pub fn offer_acceptable(&self, id: CallId, media: &MediaOffer) -> Result<(), SipError> {
        self.with(|c| c.offer_acceptable(id, media))
    }

    /// Sends 180 Ringing for an incoming call.
    pub fn ring(&self, id: CallId) -> Result<(), SipError> {
        self.with(|c| c.ring(id))
    }

    /// Answers an incoming call; returns the media agreed, if the INVITE
    /// carried an offer (otherwise the ACK answers, as
    /// [`crate::CallEvent::Media`]).
    pub fn answer(&self, id: CallId, media: MediaOffer) -> Result<Option<Media>, SipError> {
        self.with(|c| c.answer(id, media))
    }

    /// Refuses an incoming call with `status`.
    pub fn reject(&self, id: CallId, status: u16) -> Result<(), SipError> {
        self.with(|c| c.reject(id, status))
    }

    /// Answers an incoming call with 302 to `target` (a URI, or a user on
    /// the account's server).
    pub fn redirect(&self, id: CallId, target: &str) -> Result<(), SipError> {
        self.with(|c| c.redirect(id, target))
    }

    /// Ends a call: CANCEL or BYE, as its dialog's state calls for.
    pub fn hangup(&self, id: CallId) -> Result<(), SipError> {
        self.with(|c| c.hangup(id))
    }

    pub fn hold(&self, id: CallId) -> Result<(), SipError> {
        self.with(|c| c.send_reinvite(id, true))
    }

    pub fn resume(&self, id: CallId) -> Result<(), SipError> {
        self.with(|c| c.send_reinvite(id, false))
    }

    /// Asks the peer to switch the call to T.38 (a re-INVITE); the answer
    /// arrives as [`crate::CallEvent::T38`] or
    /// [`crate::CallEvent::T38Refused`].  The call's [`MediaOffer`] must
    /// allow T.38.
    pub fn request_t38(&self, id: CallId) -> Result<(), SipError> {
        self.with(|c| c.request_t38(id))
    }

    /// Blind transfer: REFER to `target` (a URI, or digits).
    pub fn transfer(&self, id: CallId, target: &str) -> Result<(), SipError> {
        self.with(|c| c.transfer(id, target))
    }

    /// Attended transfer: the peer of `id` calls the peer of `consult`,
    /// replacing our consultation call.
    pub fn transfer_attended(&self, id: CallId, consult: CallId) -> Result<(), SipError> {
        self.with(|c| c.transfer_attended(id, consult))
    }

    /// The call a [`crate::CallEvent::Referred`] asked for could not be
    /// placed.
    pub fn refer_failed(&self, id: CallId) {
        self.with(|c| c.notify_refer(id, 503, true))
    }

    /// Sends a DTMF digit as SIP INFO.
    pub fn info_dtmf(&self, id: CallId, digit: char) -> Result<(), SipError> {
        self.with(|c| c.info_dtmf(id, digit))
    }

    /// Sends an out-of-dialog MESSAGE; `reply` gets its final status.
    pub fn send_message(
        &self,
        msg: OutMessage,
        reply: impl FnOnce(Result<u16, String>) + Send + 'static,
    ) {
        self.with(|c| c.send_message(msg, Box::new(reply)))
    }
}

impl<M: RawMutex> MessageLink for Ua<M> {
    async fn send(&self, msg: OutMessage) -> Result<u16, String> {
        let reply = Arc::new(Signal::<CriticalSectionRawMutex, _>::new());
        let done = reply.clone();
        self.send_message(msg, move |r| done.signal(r));
        reply.wait().await
    }

    async fn recv(&self) -> Option<IncomingMessage> {
        Some(self.next_message().await)
    }
}
