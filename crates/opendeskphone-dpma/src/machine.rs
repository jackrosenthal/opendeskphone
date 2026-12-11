//! The provisioning state machine (plan section 9): discover, handshake,
//! verify or obtain a token, fetch and apply the configuration and the
//! files it names, then stay attached for pushes.

use crate::fetch::Connect;
use crate::firmware::FirmwareInstaller;
use crate::link::{DpmaError, Link, body_of};
use crate::{ConfigSink, DpmaConfig, Input, SavedProvisioning, Shared, discovery};
use alloc::borrow::ToOwned;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use dpma_proto::cert::PhoneIdentity;
use dpma_proto::client::{deletes_token, sip_uri};
use dpma_proto::config::wire::{self, WireError};
use dpma_proto::message::Incoming;
use dpma_proto::{errors, headers, types};
use embassy_futures::select::{Either, Either6, select, select3, select6};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Ticker, Timer};
use md5::{Digest, Md5};
use opendeskphone_config::store_records::ServerSource;
use opendeskphone_state::{
    Command, CommandError, CommandReceiver, DiscoveredServer, DiscoverySource, Envelope, Event,
    ProvisionPhase, ProvisionUser, Provisioning, Reply, Store, Subsystem, clock,
};
use rsa::pkcs1::{DecodeRsaPrivateKey, EncodeRsaPrivateKey};

/// How one provisioning attempt ended.
enum Outcome {
    Provisioned,
    /// Waiting for `StartProvisioning { server }`.
    NeedServer,
    /// Waiting for `SelectUser`; with `retry`, the server is asked again
    /// after a while in case it comes to match the MAC.
    NeedUser {
        retry: bool,
    },
}

struct Fail {
    /// What went wrong, in technical terms.
    reason: String,
    code: Option<i32>,
    /// Trying again by itself may help (timeouts, transport).
    retry: bool,
    /// What the user is told ([`Machine::advice`]).
    cause: Cause,
}

/// The kind of a failure, for what the phone's user is told of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// The server did not answer, or could not be reached.
    NoAnswer,
    /// The server answered with an error code (`Fail::code`).
    Server,
    /// The server's answer made no sense to the phone.
    Answer,
    /// The configuration the server gave could not be used.
    Config,
    /// The server does not serve the settings format of this firmware.
    Unsupported,
    /// The phone's identity could not be made or kept.
    Identity,
    /// The configuration is larger than the device keeps
    /// ([`DpmaConfig::max_record`]).
    TooLarge,
}

/// A server's address as a person would write it: without `sip:` and the
/// user before `@`.
fn shown_address(address: &str) -> &str {
    let a = address.trim();
    let a = a
        .strip_prefix("sips:")
        .or_else(|| a.strip_prefix("sip:"))
        .unwrap_or(a);
    a.rsplit_once('@').map_or(a, |(_, host)| host)
}

/// A `SelectUser` that has not ended yet.
struct Selection {
    /// The user and the token the phone had when the command came, while
    /// the PBX has not granted the new user a token: what a refused login
    /// goes back to.
    previous: Option<(Option<String>, Vec<u8>)>,
}

impl From<DpmaError> for Fail {
    fn from(e: DpmaError) -> Fail {
        match e {
            DpmaError::Server { code, text } => Fail {
                reason: text,
                code: Some(code),
                retry: code == errors::msg::SESSION_TIMEOUT,
                cause: Cause::Server,
            },
            e @ (DpmaError::Transport(_) | DpmaError::Timeout) => Fail {
                reason: e.to_string(),
                code: None,
                retry: true,
                cause: Cause::NoAnswer,
            },
            other => Fail {
                reason: other.to_string(),
                code: None,
                retry: true,
                cause: Cause::Answer,
            },
        }
    }
}

pub(crate) struct Machine<'a, S: ConfigSink + ?Sized> {
    store: Store,
    cfg: DpmaConfig,
    link: &'a Link,
    shared: &'a Shared,
    sink: Arc<S>,
    blocking: &'a dyn Fn(&mut dyn FnMut()),
    net_up: bool,
    /// [`discovery::candidates`].
    found: Vec<DiscoveredServer>,
    manual: Option<String>,
    user: Option<String>,
    pin: Option<String>,
    standalone: bool,
    attached: bool,
    server: Option<DiscoveredServer>,
    /// What the server's last HandshakeResponse required for a token and
    /// for the user list (lowercase).  They hold for the session, so a
    /// pass that reuses the session (after `digium.config.update`) still
    /// knows them.
    token_reqs: String,
    userlist_reqs: String,
    /// A server (by SIP URI) that answered the single-certificate
    /// Handshake after leaving the chain form unanswered.
    legacy_only: Option<String>,
    jobs: &'a Jobs,
    /// The `SelectUser` under way: until it ends, nothing saved for the
    /// user before stands in for what the command named.
    selecting: Option<Selection>,
    /// The user canceled the contact with a server: the phone waits for
    /// a choice of server, the saved one too, until a `StartProvisioning`
    /// or a `Reprovision`.
    choosing: bool,
}

/// The two bodies a Handshake can carry (`dpma-proto`'s `cert`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HandshakeForm {
    /// Three certificates: one for servers that read only the first, the
    /// provisioning CA's, and the phone's.  The server answers with
    /// `Handshake-Version: 1` and encrypts to the last certificate.
    Chain,
    /// The phone's certificate alone, as stock firmware sends it (seen in
    /// the D60's 2_9_28: the body is its `phonecert.pem`).
    Legacy,
}

/// What the state machine asks of the jobs beside it.
#[derive(Default)]
pub(crate) struct Jobs {
    /// Starts and stops the pass that fetches the files the configuration
    /// names.
    resources: Signal<NoopRawMutex, crate::resources::Order>,
    /// The firmware entries of a configuration to check.
    firmware: Signal<NoopRawMutex, Vec<dpma_proto::config::Firmware>>,
}

/// When the clock is not set: 2026-01-01.  Servers do not check the
/// identity's validity.
const NO_CLOCK_UNIX: u64 = 1_767_225_600;

/// A `rand_core` generator over [`DpmaConfig::fill_random`].
struct FillRng(fn(&mut [u8]));

impl rsa::rand_core::TryRng for FillRng {
    type Error = rsa::rand_core::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        rsa::rand_core::utils::next_word_via_fill(self)
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        rsa::rand_core::utils::next_word_via_fill(self)
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
        (self.0)(dst);
        Ok(())
    }
}

impl rsa::rand_core::TryCryptoRng for FillRng {}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

/// A DER certificate as PEM.
fn pem_certificate(der: &[u8]) -> Vec<u8> {
    use base64::Engine;
    let text = base64::engine::general_purpose::STANDARD.encode(der);
    let mut pem = b"-----BEGIN CERTIFICATE-----\n".to_vec();
    for line in text.as_bytes().chunks(64) {
        pem.extend_from_slice(line);
        pem.push(b'\n');
    }
    pem.extend_from_slice(b"-----END CERTIFICATE-----\n");
    pem
}

/// A digest the server names in hexadecimal, as bytes.
fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

fn header_text(m: &Incoming, name: &str) -> String {
    m.first
        .header(name)
        .map(|v| String::from_utf8_lossy(v).trim().to_string())
        .unwrap_or_default()
}

impl<'a, S: ConfigSink + ?Sized> Machine<'a, S> {
    pub fn new(
        store: Store,
        cfg: DpmaConfig,
        shared: &'a Shared,
        sink: Arc<S>,
        blocking: &'a dyn Fn(&mut dyn FnMut()),
        jobs: &'a Jobs,
    ) -> Self {
        Machine {
            store,
            cfg,
            link: &shared.link,
            shared,
            sink,
            blocking,
            net_up: false,
            found: Vec::new(),
            manual: None,
            user: None,
            pin: None,
            standalone: false,
            attached: false,
            server: None,
            token_reqs: String::new(),
            userlist_reqs: String::new(),
            legacy_only: None,
            jobs,
            selecting: None,
            choosing: false,
        }
    }

    /// What the phone's user is told of a failure: what happened, in a
    /// sentence, and what to do about it.  (`Fail::reason` says it for an
    /// administrator.)
    fn advice(&self, f: &Fail) -> String {
        use errors::msg;
        let server = match self.server.as_ref().map(|s| shown_address(&s.address)) {
            Some(a) if !a.is_empty() => format!("The server at \u{201c}{a}\u{201d}"),
            _ => "The server".to_string(),
        };
        match (f.cause, f.code) {
            (Cause::NoAnswer, _) => format!("{server} did not answer. Check the address and the network cable."),
            (Cause::Server, Some(msg::INVALID_PASSWORD)) => "The PIN was not accepted. Try again with the extension's PIN.".into(),
            (Cause::Server, Some(msg::USER_NOT_FOUND)) => "The server does not know that extension. Try again, or ask your administrator.".into(),
            (Cause::Server, Some(msg::INVALID_CERTIFICATE)) => format!("{server} did not accept this phone. Ask your administrator to allow it."),
            (Cause::Server, Some(msg::SESSION_TIMEOUT | msg::INVALID_TOKEN)) => format!("{server} ended the phone's session. Try again."),
            (Cause::Server, Some(msg::INVALID_CONFIG_PASSWORD | msg::CREDENTIALS_NOT_PROVIDED)) => {
                format!("{server} asked for a password this phone does not have. Ask your administrator.")
            }
            (Cause::Server, _) => format!("{server} turned the phone away. Try again, or ask your administrator."),
            (Cause::Answer, _) => format!("{server} answered in a way this phone does not understand. Ask your administrator."),
            (Cause::Config, _) => "The phone could not use the settings from the server. Ask your administrator.".into(),
            (Cause::Unsupported, _) => format!("{server} does not provision Open Desk Phone. Ask your administrator to update the server to Open DPMA."),
            (Cause::Identity, _) => "The phone could not prepare its security certificate. Restart the phone and try again.".into(),
            (Cause::TooLarge, _) => format!("{server} sent more settings than this device can keep. Ask your administrator."),
        }
    }

    fn phase(&self, phase: ProvisionPhase) {
        self.store.update::<Provisioning, _>(|p| p.phase = phase);
    }

    /// Runs the machine, and beside it the resource passes and the
    /// firmware checks, until the handles or the command handler are gone.
    pub async fn run<N: Connect, I: FirmwareInstaller>(
        self,
        commands: CommandReceiver,
        net: &N,
        installer: Option<&I>,
    ) {
        let (link, sink, jobs, store) =
            (self.link, self.sink.clone(), self.jobs, self.store.clone());
        let policy = self.firmware_policy();
        select3(
            self.machine(commands),
            crate::resources::job(link, &*sink, &jobs.resources, net),
            crate::firmware::job(&store, policy, net, installer, &*sink, &jobs.firmware),
        )
        .await;
    }

    async fn machine(mut self, commands: CommandReceiver) {
        let input = self.shared.input.clone();
        let events = self.link.events.clone();
        let ping_every = secs(self.cfg.ping_secs.max(1));
        let mut want = false;
        let mut full = true;
        let mut retry_at: Option<Instant> = None;
        let mut beat = Ticker::every(secs(5));
        let mut ping_at = Instant::now() + ping_every;
        loop {
            let pinging = self.attached && self.cfg.ping_secs > 0;
            let woke = select6(
                input.next(),
                commands.next(),
                events.next(),
                async {
                    match retry_at {
                        Some(t) => Timer::at(t).await,
                        None => core::future::pending().await,
                    }
                },
                async {
                    if pinging {
                        Timer::at(ping_at).await
                    } else {
                        core::future::pending().await
                    }
                },
                beat.next(),
            )
            .await;
            match woke {
                Either6::First(i) => match i {
                    Some(Input::Network { up, option66, mdns }) => {
                        let came_up = up && !self.net_up;
                        // Discovery inputs are reported again whenever the
                        // integrator looks; only a change is a reason to
                        // start over.
                        let found = discovery::candidates(option66.as_deref(), &mdns);
                        let changed = up != self.net_up || found != self.found;
                        self.net_up = up;
                        self.found = found;
                        if !up {
                            self.attached = false;
                            self.link.forget();
                            self.stop_resources();
                            self.store.update::<Provisioning, _>(|p| p.attached = false);
                        } else if (came_up || (changed && !self.attached)) && !self.standalone {
                            want = true;
                            full = true;
                        } else if changed {
                            // Attached: the server in use stays, and the
                            // list shown to the user follows.
                            let (_, found) = self.pick_server();
                            self.store
                                .update::<Provisioning, _>(|p| p.discovered = found);
                        }
                    }
                    None => break,
                },
                Either6::Second(env) => match env {
                    Some(env) => {
                        if self.command(env) {
                            want = true;
                            full = true;
                        }
                    }
                    None => break,
                },
                Either6::Third(ev) => match ev {
                    Some(ev) => {
                        if let Some(f) = self.event(ev) {
                            want = true;
                            full = f;
                        }
                    }
                    None => break,
                },
                Either6::Fourth(()) => {
                    retry_at = None;
                    want = true;
                }
                Either6::Fifth(()) => {
                    ping_at = Instant::now() + ping_every;
                    match self
                        .link
                        .request(types::PING_REQUEST, Vec::new(), |_| {})
                        .await
                    {
                        Ok(r) if r.error == 0 => {}
                        other => {
                            log::warn!(
                                "dpma: ping failed ({}); starting over",
                                match other {
                                    Ok(r) => format!("error {}", r.error),
                                    Err(e) => e.to_string(),
                                }
                            );
                            self.attached = false;
                            self.store.update::<Provisioning, _>(|p| p.attached = false);
                            want = true;
                            full = true;
                        }
                    }
                }
                Either6::Sixth(()) => self.store.heartbeat(Subsystem::Dpma),
            }
            while want && self.net_up && !self.standalone {
                want = false;
                retry_at = None;
                // The pass.  A server that does not answer takes most of a
                // minute to give up on, and the user may cancel that: a
                // `CancelProvisioning` ends the pass where it is.  Other
                // commands wait for the end of the pass, as they always
                // have.
                let mut held = Vec::new();
                let result = {
                    let mut pass = core::pin::pin!(self.provision(full));
                    let mut open = true;
                    loop {
                        if !open {
                            break Some(pass.await);
                        }
                        match select(&mut pass, commands.next()).await {
                            Either::First(r) => break Some(r),
                            Either::Second(Some(env)) => {
                                let cancel = matches!(env.command, Command::CancelProvisioning);
                                held.push(env);
                                if cancel {
                                    break None;
                                }
                            }
                            Either::Second(None) => open = false,
                        }
                    }
                };
                full = true;
                let Some(result) = result else {
                    // Canceled: what the pass began is let go, a user
                    // being chosen goes back to the one before, and the
                    // command has the user choose a server.
                    log::info!("dpma: provisioning canceled");
                    self.link.forget();
                    self.attached = false;
                    if let Some(selection) = self.selecting.take() {
                        let canceled = Fail {
                            reason: "canceled".into(),
                            code: None,
                            retry: false,
                            cause: Cause::NoAnswer,
                        };
                        self.selected(selection, &Err(canceled));
                    }
                    for env in held {
                        want |= self.command(env);
                    }
                    continue;
                };
                match &result {
                    Ok(Outcome::Provisioned) => {
                        self.attached = true;
                        ping_at = Instant::now() + ping_every;
                    }
                    Ok(Outcome::NeedServer) => self.phase(ProvisionPhase::AwaitingServer),
                    Ok(Outcome::NeedUser { retry }) => {
                        self.phase(ProvisionPhase::AwaitingUser);
                        if *retry {
                            retry_at = Some(Instant::now() + secs(self.cfg.retry_secs));
                        }
                    }
                    Err(f) => {
                        log::warn!(
                            "dpma: provisioning failed: {} (code {:?})",
                            f.reason,
                            f.code
                        );
                        self.attached = false;
                        let reason = self.advice(f);
                        self.store.update::<Provisioning, _>(|p| {
                            p.attached = false;
                            p.phase = ProvisionPhase::Failed {
                                reason,
                                code: f.code,
                                detail: f.reason.clone(),
                            };
                        });
                        if f.retry {
                            retry_at = Some(Instant::now() + secs(self.cfg.retry_secs));
                        }
                    }
                }
                if let Some(selection) = self.selecting.take()
                    && self.selected(selection, &result)
                {
                    // The assignment the phone had comes back.
                    retry_at = None;
                    want = true;
                }
                for env in held {
                    want |= self.command(env);
                }
            }
        }
    }

    /// Handles a command; returns whether to (re)start provisioning.
    fn command(&mut self, env: Envelope) -> bool {
        let (command, responder) = env.split();
        let mut start = false;
        let result = match command {
            Command::StartProvisioning { server } => {
                if let Some(s) = server.filter(|s| !s.trim().is_empty()) {
                    self.manual = Some(s);
                }
                self.standalone = false;
                self.choosing = false;
                start = true;
                Ok(Reply::Done)
            }
            Command::CancelProvisioning => {
                // (A pass under way was ended before this came here.)
                // The server named in this session is let go, and the
                // phone waits for the user's choice.
                self.manual = None;
                self.choosing = true;
                self.attached = false;
                self.link.forget();
                let (_, found) = self.pick_server();
                self.store.update::<Provisioning, _>(|p| {
                    p.attached = false;
                    p.discovered = found;
                    p.phase = ProvisionPhase::AwaitingServer;
                });
                Ok(Reply::Done)
            }
            Command::SelectUser { id, pin } => {
                // The PBX decides about the user: the token the phone
                // holds is for the user before, and with it the PBX would
                // never be asked.  It is kept for a refusal.
                let previous = match self.selecting.take() {
                    Some(earlier) => earlier.previous,
                    None => self.link.token().map(|token| (self.user.clone(), token)),
                };
                self.link.set_token(None);
                self.selecting = Some(Selection { previous });
                self.user = Some(id).filter(|u| !u.is_empty());
                self.pin = Some(pin).filter(|p| !p.is_empty());
                self.standalone = false;
                self.store.update::<Provisioning, _>(|p| p.selection = None);
                start = true;
                Ok(Reply::Done)
            }
            Command::Reprovision => {
                self.standalone = false;
                self.choosing = false;
                start = true;
                Ok(Reply::Done)
            }
            Command::ForgetProvisioning => {
                self.link.forget();
                self.link.set_token(None);
                self.manual = None;
                self.user = None;
                self.pin = None;
                self.attached = false;
                self.server = None;
                self.token_reqs.clear();
                self.userlist_reqs.clear();
                self.legacy_only = None;
                self.selecting = None;
                self.choosing = false;
                self.stop_resources();
                self.sink.update_identity(&mut |id| {
                    id.dpma_key_der.clear();
                    id.dpma_certificate_der.clear();
                });
                let r = self.sink.forget();
                self.store.set(Provisioning::default());
                self.standalone = false;
                start = true;
                r.map(|_| Reply::Done).map_err(CommandError::Failed)
            }
            Command::SkipProvisioning => {
                self.standalone = true;
                self.attached = false;
                self.link.forget();
                self.stop_resources();
                self.store.update::<Provisioning, _>(|p| {
                    p.attached = false;
                    p.phase = ProvisionPhase::Standalone;
                });
                Ok(Reply::Done)
            }
            other => Err(CommandError::Invalid(format!(
                "not a provisioning command: {other:?}"
            ))),
        };
        responder.reply(result);
        start
    }

    /// Handles a server-initiated message.  `Some(full)` asks for another
    /// provisioning pass, with or without a new handshake.
    fn event(&mut self, ev: Incoming) -> Option<bool> {
        let name = header_text(&ev, headers::EVENT_NAME);
        if ev.error == errors::msg::SESSION_TIMEOUT {
            // Reassignment (`digium.assignment.update` arrives as ID
            // `bootcReset` with -398) or an expired session: like stock,
            // go back to the handshake.  A reassignment also invalidates
            // the token and the chosen user.
            if ev.id == b"bootcReset" {
                self.link.set_token(None);
                self.user = None;
                self.pin = None;
                self.save(|p| {
                    p.token.clear();
                    p.user.clear();
                });
            }
            self.attached = false;
            self.link.forget();
            self.store.update::<Provisioning, _>(|p| p.attached = false);
            return Some(true);
        }
        if name == types::events::CONFIG_UPDATE {
            if deletes_token(&ev.payload) {
                self.link.set_token(None);
                self.save(|p| p.token.clear());
            }
            self.store.emit(Event::Push {
                name,
                body: String::from_utf8_lossy(&ev.payload).into_owned(),
            });
            return Some(false);
        }
        if !name.is_empty() {
            self.store.emit(Event::Push {
                name,
                body: String::from_utf8_lossy(&ev.payload).into_owned(),
            });
        } else {
            log::debug!(
                "dpma: unexpected message id {:?}",
                String::from_utf8_lossy(&ev.id)
            );
        }
        None
    }

    /// Ends a `SelectUser` with the pass that carried it out: tells the
    /// state how it ended, and, when the PBX did not take the user, gives
    /// the phone back the user and the token it had.  Returns whether
    /// another pass is wanted for that.
    fn selected(&mut self, selection: Selection, result: &Result<Outcome, Fail>) -> bool {
        let outcome = match result {
            Ok(Outcome::Provisioned) => Ok(()),
            // Logged out, and the PBX has no configuration for a phone
            // without a user: the phone waits for one.
            Ok(Outcome::NeedUser { .. }) if self.user.is_none() => {
                self.save(|p| {
                    p.token.clear();
                    p.user.clear();
                    p.pin.clear();
                });
                self.store
                    .update::<Provisioning, _>(|p| p.assigned_user.clear());
                Ok(())
            }
            Ok(Outcome::NeedUser { .. }) => Err("the PBX needs a PIN for the user".to_string()),
            Ok(Outcome::NeedServer) => Err("the phone has no PBX".to_string()),
            Err(f) => Err(match f.code {
                Some(code) => format!("{} ({code})", f.reason),
                None => f.reason.clone(),
            }),
        };
        let restore = match (&outcome, selection.previous) {
            (Err(_), Some((user, token))) => {
                self.user = user;
                self.pin = None;
                self.link.set_token(Some(&token));
                true
            }
            _ => false,
        };
        self.store
            .update::<Provisioning, _>(|p| p.selection = Some(outcome));
        restore
    }

    /// The provisioning record, or an empty one.
    fn saved(&self) -> SavedProvisioning {
        self.sink.provisioning().unwrap_or_default()
    }

    /// Changes the provisioning record.
    fn save(&self, f: impl FnOnce(&mut SavedProvisioning)) {
        let mut f = Some(f);
        self.sink.update_provisioning(&mut |p| {
            if let Some(f) = f.take() {
                f(p)
            }
        });
    }

    /// The server to use, and what discovery offers
    /// ([`discovery::candidates`]).
    ///
    /// Only a server the user named in this session (picked from the list
    /// or typed) or the saved one (the provisioning record's, written once
    /// a server has given the phone a token) is used without asking.  A phone
    /// with neither, as after a factory reset, lists what discovery found
    /// and waits for a `StartProvisioning`.  The server menu sends it: for
    /// the user's choice, or by itself for a lone entry after stock's
    /// six-second countdown (`choosePbx.js`, `startSingleCountdown`).  So
    /// does a phone whose user canceled the contact with its server, with
    /// the saved server listed first.  A device without a server menu
    /// uses the first server discovery offers instead of waiting.
    fn pick_server(&self) -> (Option<DiscoveredServer>, Vec<DiscoveredServer>) {
        let mut found = self.found.clone();
        if let Some(m) = &self.manual {
            // A pick from the list stays what discovery said it was.
            let picked = found
                .iter()
                .find(|f| discovery::same(&f.address, m))
                .cloned();
            let server = picked.unwrap_or_else(|| DiscoveredServer {
                source: DiscoverySource::Manual,
                name: m.clone(),
                address: m.clone(),
            });
            return (Some(server), found);
        }
        let url = self.saved().server_url;
        if !url.is_empty() {
            let saved = DiscoveredServer {
                source: DiscoverySource::Saved,
                name: url.clone(),
                address: url,
            };
            // After a cancel, the saved server is one of the choices.
            if self.choosing {
                if !found
                    .iter()
                    .any(|f| discovery::same(&f.address, &saved.address))
                {
                    found.insert(0, saved);
                }
                return (None, found);
            }
            return (Some(saved), found);
        }
        if !self.cfg.server_menu && !self.choosing {
            return (found.first().cloned(), found);
        }
        (None, found)
    }

    /// The phone identity: minted on first use with the provisioning CA
    /// built into `dpma-proto`, and kept in the store's identity record.
    /// Stock's `phonekey.pem`/`phonecert.pem` are never touched.
    fn identity(&self) -> Result<PhoneIdentity, Fail> {
        let fail = |reason: String| Fail {
            reason,
            code: None,
            retry: false,
            cause: Cause::Identity,
        };
        if let Some(saved) = self
            .sink
            .identity()
            .filter(|id| !id.dpma_key_der.is_empty() && !id.dpma_certificate_der.is_empty())
        {
            if let Ok(private_key) = rsa::PrivateKey::from_pkcs1_der(&saved.dpma_key_der) {
                return Ok(PhoneIdentity {
                    certificate_pem: pem_certificate(&saved.dpma_certificate_der),
                    private_key,
                });
            }
            log::warn!("dpma: the saved identity key is unreadable; minting a new identity");
        }
        let mut minted = None;
        (self.blocking)(&mut || minted = Some(self.mint()));
        let id = minted
            .expect("the blocking hook runs its work")
            .map_err(|e| fail(format!("cannot mint an identity: {e}")))?;
        let key = id
            .private_key
            .to_pkcs1_der()
            .map_err(|e| fail(format!("cannot encode the identity key: {e}")))?;
        let certificate = id
            .certificate_der()
            .map_err(|e| fail(format!("cannot encode the identity: {}", e.message())))?;
        self.sink.update_identity(&mut |saved| {
            saved.dpma_key_der = key.as_bytes().to_vec();
            saved.dpma_certificate_der = certificate.clone();
        });
        Ok(id)
    }

    /// A new identity, as Digium phones mint theirs, from
    /// [`DpmaConfig::fill_random`] and dated by the wall clock.
    fn mint(&self) -> Result<PhoneIdentity, String> {
        use dpma_proto::cert::phone::{VALIDITY, phone_ca_key, phone_ca_subject};
        let Some(fill) = self.cfg.fill_random else {
            #[cfg(feature = "std")]
            return PhoneIdentity::generate().map_err(|e| e.message().to_owned());
            #[cfg(not(feature = "std"))]
            return Err("no random source".into());
        };
        let now = match clock::unix_secs() {
            0 => NO_CLOCK_UNIX,
            n => n,
        };
        let now = core::time::Duration::from_secs(now);
        PhoneIdentity::generate_with(
            &mut FillRng(fill),
            now,
            now + VALIDITY,
            Some((phone_ca_key(), phone_ca_subject())),
        )
        .map_err(|e| e.message().to_owned())
    }

    /// The Handshake: the certificate-chain form first, and the phone's
    /// certificate alone when a server leaves that unanswered (a server
    /// that refuses the certificates sends nothing at all).
    ///
    /// The phone has one identity, and it stands in both places of the
    /// chain form that carry a phone certificate.  A server that reads the
    /// whole chain encrypts the common password to the last certificate,
    /// and one that reads only the first to the first: the same key either
    /// way.
    async fn handshake(
        &mut self,
        identity: &PhoneIdentity,
        server_uri: &str,
    ) -> Result<Incoming, Fail> {
        let forms: &[HandshakeForm] = if self.legacy_only.as_deref() == Some(server_uri) {
            &[HandshakeForm::Legacy]
        } else {
            &[HandshakeForm::Chain, HandshakeForm::Legacy]
        };
        for (n, form) in forms.iter().enumerate() {
            let body = match form {
                HandshakeForm::Chain => identity.chain_body(identity),
                HandshakeForm::Legacy => identity.legacy_body(),
            };
            self.link.forget();
            match self.link.handshake(body).await {
                Ok(resp) => {
                    if resp.error == 0 {
                        log::info!(
                            "dpma: handshake answered ({}{})",
                            match form {
                                HandshakeForm::Chain => "certificate chain",
                                HandshakeForm::Legacy => "single certificate",
                            },
                            if resp.handshake_version.is_empty() {
                                String::new()
                            } else {
                                format!(
                                    ", Handshake-Version {}",
                                    String::from_utf8_lossy(&resp.handshake_version)
                                )
                            }
                        );
                        if *form == HandshakeForm::Legacy && n > 0 {
                            self.legacy_only = Some(server_uri.to_string());
                        }
                    }
                    return Ok(resp);
                }
                Err(DpmaError::Timeout) if n + 1 < forms.len() => {
                    log::info!(
                        "dpma: no answer to the certificate-chain Handshake; sending the single certificate"
                    );
                }
                // A refused certificate gets no HandshakeResponse at all.
                Err(DpmaError::Timeout) => {
                    return Err(Fail {
                        reason: "no HandshakeResponse (server unreachable, or it refused the phone certificate)".into(),
                        code: None,
                        retry: true,
                        cause: Cause::NoAnswer,
                    });
                }
                Err(other) => return Err(other.into()),
            }
        }
        unreachable!("the last form returns")
    }

    async fn provision(&mut self, full: bool) -> Result<Outcome, Fail> {
        // The files of the previous configuration are not fetched while a
        // new one may be on its way.
        self.stop_resources();
        if full || !self.link.has_session() {
            let (server, found) = self.pick_server();
            // A phone that waits for its user stays in that phase while
            // the list follows discovery: the screen that shows the list
            // (and counts down to a lone entry) is not started over.
            let Some(server) = server else {
                self.store.update::<Provisioning, _>(|p| {
                    p.discovered = found;
                    p.phase = ProvisionPhase::AwaitingServer;
                });
                return Ok(Outcome::NeedServer);
            };
            self.store
                .update::<Provisioning, _>(|p| p.discovered = found);
            if self.server.as_ref() != Some(&server) {
                log::info!(
                    "dpma: using {} ({}, from {:?})",
                    server.address,
                    server.name,
                    server.source
                );
            }
            let server_uri = sip_uri(&server.address);
            self.link.set_server(&server_uri);
            self.server = Some(server.clone());
            self.store.update::<Provisioning, _>(|p| {
                p.server = Some(server);
                p.phase = ProvisionPhase::Handshaking;
                p.attached = false;
            });
            let identity = self.identity()?;
            self.token_reqs.clear();
            self.userlist_reqs.clear();
            let resp = self.handshake(&identity, &server_uri).await?;
            if resp.error != 0 {
                return Err(Fail {
                    reason: errors::msg_error_text(resp.error).into(),
                    code: Some(resp.error),
                    retry: true,
                    cause: Cause::Server,
                });
            }
            self.link.accept_handshake(&resp, &identity.private_key)?;
            self.token_reqs =
                header_text(&resp, headers::TOKEN_AUTH_REQUIREMENTS).to_ascii_lowercase();
            self.userlist_reqs =
                header_text(&resp, headers::USERLIST_AUTH_REQUIREMENTS).to_ascii_lowercase();
            let ua = {
                let v = header_text(&resp, headers::USER_AGENT);
                if v.is_empty() {
                    header_text(&resp, "Server")
                } else {
                    v
                }
            };
            self.store.update::<Provisioning, _>(|p| {
                p.server_user_agent = ua;
                p.attached = true;
            });
        }
        let has = |reqs: &str, what: &str| reqs.split(',').any(|r| r.trim() == what);
        let (token_reqs, userlist_reqs) = (self.token_reqs.clone(), self.userlist_reqs.clone());

        // Saved state applies only to the server it was saved for.
        let saved = self.saved();
        let server_addr = self
            .server
            .as_ref()
            .map(|s| s.address.clone())
            .unwrap_or_default();
        let same_server =
            saved.server_url.is_empty() || sip_uri(&saved.server_url) == sip_uri(&server_addr);
        let nonempty = |s: &str| Some(s.to_string()).filter(|s| !s.is_empty());
        // What is saved for the user is the user before's while a
        // `SelectUser` is under way.
        let fresh = self.selecting.is_some();
        if self.user.is_none() && same_server && !fresh {
            self.user = nonempty(&saved.user);
        }
        let saved_pin = nonempty(&saved.pin).filter(|_| same_server);
        let saved_user_pass = saved_pin.clone().filter(|_| !fresh);
        let saved_cfg_pass = saved_pin;
        if let (true, true, Some(t)) = (
            self.link.token().is_none(),
            same_server && !fresh,
            nonempty(&saved.token),
        ) {
            self.link.set_token(Some(t.as_bytes()));
        }
        let user = self.user.clone().unwrap_or_default();

        // A token from an earlier boot: verify it.  Only a digest equal to
        // the cached one lets us skip the download ("md5sum_match").
        if full && self.link.token().is_some() {
            let u = user.clone();
            let resp = self
                .link
                .request(types::VERIFY_REQUEST, Vec::new(), |r| {
                    r.username = u.into_bytes();
                    wire::advertise(r);
                })
                .await?;
            if resp.error == 0 {
                let md5 = header_text(&resp, headers::MD5);
                let cached = (!saved.config_md5.is_empty()).then(|| hex(&saved.config_md5));
                if !md5.is_empty() && cached.as_deref() == Some(md5.to_ascii_lowercase().as_str()) {
                    // Same configuration as last boot; the firmware it
                    // provisions is still checked, as stock does on
                    // every boot.
                    self.check_firmware();
                    self.done(&user, &md5);
                    self.start_resources();
                    return Ok(Outcome::Provisioned);
                }
            } else if resp.error == errors::msg::SESSION_TIMEOUT {
                return Err(Fail {
                    reason: "session timeout".into(),
                    code: Some(resp.error),
                    retry: true,
                    cause: Cause::Server,
                });
            } else {
                log::info!(
                    "dpma: the saved token was refused ({}); asking for a new one",
                    resp.error
                );
                self.link.set_token(None);
            }
        }

        if self.link.token().is_none() {
            let need_user = has(&token_reqs, "user");
            let need_pass = has(&token_reqs, "pass");
            let need_cfg = has(&token_reqs, "configpass");
            let pass = self.pin.clone().or(saved_user_pass.clone());
            let cfg_pass = self.pin.clone().or(saved_cfg_pass.clone());
            let by_mac = self.cfg.match_by_mac && user.is_empty() && !need_pass && !need_cfg;
            let missing = (need_user && user.is_empty() && !by_mac)
                || (need_pass && pass.is_none())
                || (need_cfg && cfg_pass.is_none());
            if missing {
                self.offer_users(&userlist_reqs, cfg_pass, need_pass || need_cfg)
                    .await;
                return Ok(Outcome::NeedUser { retry: false });
            }
            let (u, p, c) = (user.clone(), pass.clone(), cfg_pass.clone());
            let resp = self
                .link
                .request(types::TOKEN_REQUEST, Vec::new(), |r| {
                    r.username = u.into_bytes();
                    if let (true, Some(p)) = (need_pass, p) {
                        r.password = p.into_bytes();
                    }
                    if let (true, Some(c)) = (need_cfg, c) {
                        r.config_password = c.into_bytes();
                    }
                    wire::advertise(r);
                })
                .await?;
            if by_mac && resp.error != 0 && resp.error != errors::msg::SESSION_TIMEOUT {
                log::info!(
                    "dpma: no phone section for this MAC ({}); waiting for a user",
                    resp.error
                );
                self.offer_users(&userlist_reqs, cfg_pass, false).await;
                return Ok(Outcome::NeedUser { retry: true });
            }
            if resp.error != 0 {
                // Wrong PIN or user: ask again rather than looping.
                self.pin = None;
                return Err(Fail {
                    reason: errors::msg_error_text(resp.error).into(),
                    code: Some(resp.error),
                    retry: resp.error == errors::msg::SESSION_TIMEOUT,
                    cause: Cause::Server,
                });
            }
            if resp.config_token.is_empty() {
                return Err(Fail {
                    reason: "the TokenResponse has no token".into(),
                    code: None,
                    retry: true,
                    cause: Cause::Answer,
                });
            }
            self.link.set_token(Some(&resp.config_token));
            // The PBX took the user: there is no going back to the one
            // before.
            if let Some(selection) = &mut self.selecting {
                selection.previous = None;
            }
            let assigned = String::from_utf8_lossy(&resp.username).into_owned();
            if self.user.is_none() && !assigned.is_empty() {
                self.user = Some(assigned);
            }
            // Keep what was used for the next boot.
            let token = String::from_utf8_lossy(&resp.config_token).into_owned();
            let user_now = self.user.clone().unwrap_or_default();
            let source = match self.server.as_ref().map(|s| s.source) {
                Some(DiscoverySource::DhcpOption66) => Some(ServerSource::SERVER_SOURCE_DHCP),
                Some(DiscoverySource::Mdns) => Some(ServerSource::SERVER_SOURCE_MDNS),
                Some(DiscoverySource::Manual) => Some(ServerSource::SERVER_SOURCE_LOCAL),
                Some(DiscoverySource::Saved) | None => None,
            };
            let pin =
                if need_pass { pass } else { None }.or(if need_cfg { cfg_pass } else { None });
            self.save(|p| {
                if let Some(source) = source {
                    p.server_source = source.into();
                }
                p.server_url = server_addr.clone();
                p.user = user_now;
                if need_pass || need_cfg {
                    p.pin = pin.unwrap_or_default();
                }
                p.token = token;
            });
        }

        // Download.
        self.phase(ProvisionPhase::FetchingConfig);
        let user = self.user.clone().unwrap_or_default();
        let u = user.clone();
        let resp = self
            .link
            .request(types::CONFIG_REQUEST, Vec::new(), |r| {
                r.username = u.into_bytes();
                wire::advertise(r);
            })
            .await?;
        if resp.error != 0 {
            if resp.error == errors::msg::INVALID_TOKEN {
                self.link.set_token(None);
                self.save(|p| p.token.clear());
            }
            return Err(Fail {
                reason: errors::msg_error_text(resp.error).into(),
                code: Some(resp.error),
                retry: matches!(
                    resp.error,
                    errors::msg::INVALID_TOKEN | errors::msg::SESSION_TIMEOUT
                ),
                cause: Cause::Server,
            });
        }
        let config = wire::decode_phone_config(&resp).map_err(|e| Fail {
            reason: e.to_string(),
            code: None,
            retry: false,
            cause: match e {
                WireError::NotServed => Cause::Unsupported,
                _ => Cause::Answer,
            },
        })?;
        // The server's digest when it sends one, else the MD5 of the body.
        let md5 = unhex(&header_text(&resp, headers::MD5))
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| Md5::digest(body_of(&resp)).to_vec());
        if let Some(max) = self.cfg.max_record {
            use buffa::Message as _;
            let mut record = self.saved();
            record.config = config.clone().into();
            record.config_md5 = md5.clone();
            let len = record.encoded_len() as usize;
            if len > max {
                return Err(Fail {
                    reason: format!("the configuration takes {len} bytes; the device keeps {max}"),
                    code: None,
                    retry: false,
                    cause: Cause::TooLarge,
                });
            }
        }
        self.phase(ProvisionPhase::Applying);
        self.sink.apply(config, md5.clone()).map_err(|e| Fail {
            reason: format!("cannot apply the configuration: {e}"),
            code: None,
            retry: false,
            cause: Cause::Config,
        })?;
        // The setting in effect with this configuration: a configuration
        // can set it and offer firmware at once.
        if let Some(ignore) = self.sink.ignore_provisioned_firmware() {
            self.shared.firmware.ignore.store(ignore, Ordering::SeqCst);
        }
        self.check_firmware();
        self.done(&user, &hex(&md5));
        self.start_resources();
        Ok(Outcome::Provisioned)
    }

    /// Lists the server's users in the state, when the server gives the
    /// list out.
    async fn offer_users(&self, userlist_reqs: &str, cfg_pass: Option<String>, needs_pin: bool) {
        let mut users = Vec::new();
        let can_list = match userlist_reqs {
            "disabled" => false,
            "configpass" => cfg_pass.is_some(),
            _ => true,
        };
        if can_list {
            match self
                .link
                .request(types::USERLIST_REQUEST, Vec::new(), |r| {
                    if let Some(p) = cfg_pass {
                        r.config_password = p.into_bytes();
                    }
                })
                .await
            {
                Ok(r) if r.error == 0 => users = parse_users(&body_of(&r), needs_pin),
                Ok(r) => log::info!("dpma: no user list: error {}", r.error),
                Err(e) => log::info!("dpma: no user list: {e}"),
            }
        }
        self.store.update::<Provisioning, _>(|p| p.users = users);
    }

    fn firmware_policy(&self) -> crate::firmware::Policy {
        // `Digium <model> <version>`.
        let mut words = self.cfg.user_agent.split_whitespace().skip(1);
        let (model, running) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        let mac: Vec<&str> = (0..self.cfg.mac.len() / 2)
            .map(|i| &self.cfg.mac[i * 2..i * 2 + 2])
            .collect();
        let mut policy = crate::firmware::Policy::new(model, running, &mac.join(":"));
        policy.mac_in_user_agent = self.cfg.mac_in_user_agent;
        policy
    }

    fn stop_resources(&mut self) {
        self.jobs.resources.signal(crate::resources::Order::Stop);
    }

    /// Fetches the files the configuration in effect names, beside the
    /// machine: the session stays free for pushes and app requests
    /// meanwhile.
    fn start_resources(&mut self) {
        let Some(files) = self.sink.files() else {
            self.stop_resources();
            return;
        };
        self.jobs.resources.signal(crate::resources::Order::Start {
            wanted: self.sink.wanted_resources(),
            files,
            user_agent: self.firmware_policy().user_agent(),
        });
    }

    /// Compares the firmware the configuration in effect provisions with
    /// the installed images and installs it when it is not among them.
    /// Runs beside the machine: the download and the flash write take
    /// minutes.
    fn check_firmware(&self) {
        let firmwares = self.sink.firmwares();
        let (own, public) = crate::firmware::entries(&firmwares);
        let model = self.cfg.user_agent.split_whitespace().nth(1).unwrap_or("");
        let offered = crate::firmware::select(&own, &public, model).map(|p| p.version);
        self.store
            .update::<Provisioning, _>(|p| p.offered_firmware = offered.clone());
        if self.shared.firmware.ignore.load(Ordering::SeqCst) {
            if let Some(version) = offered {
                log::info!(
                    "dpma: ignoring provisioned firmware {version} (provisioning.ignore_firmware is set)"
                );
            }
        } else {
            self.jobs.firmware.signal(firmwares);
        }
    }

    fn done(&self, user: &str, md5: &str) {
        self.store.update::<Provisioning, _>(|p| {
            p.phase = ProvisionPhase::Provisioned;
            p.attached = true;
            p.assigned_user = user.to_string();
            p.config_md5 = md5.to_string();
            p.last_success_unix = Some(clock::unix_secs());
            p.users.clear();
        });
    }
}

/// `{"users":[{"extension":"100","name":"Desk","assigned":"0"}]}`;
/// `assigned` is a string.
fn parse_users(body: &[u8], needs_pin: bool) -> Vec<ProvisionUser> {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let text = |x: &serde_json::Value| match x {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => String::new(),
    };
    v.get("users")
        .and_then(|u| u.as_array())
        .map(|list| {
            list.iter()
                .map(|u| {
                    let id = u.get("extension").map(text).unwrap_or_default();
                    let name = u
                        .get("name")
                        .map(text)
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| id.clone());
                    ProvisionUser {
                        id,
                        name,
                        needs_pin,
                        assigned: u.get("assigned").map(text).as_deref() == Some("1"),
                    }
                })
                .filter(|u| !u.id.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_json() {
        let u = parse_users(br#"{"users":[{"extension":"100","name":"Desk","assigned":"0"},{"extension":101,"name":"","assigned":"1"}]}"#, true);
        assert_eq!(u.len(), 2);
        assert_eq!(
            (
                u[0].id.as_str(),
                u[0].name.as_str(),
                u[0].needs_pin,
                u[0].assigned
            ),
            ("100", "Desk", true, false)
        );
        assert!(u[1].assigned);
        assert_eq!((u[1].id.as_str(), u[1].name.as_str()), ("101", "101"));
        assert!(parse_users(b"not json", false).is_empty());
    }
}
