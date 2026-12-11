//! The application: lines, the user agent, DPMA, and DPMA's updates.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::marker::PhantomData;
use core::net::Ipv4Addr;

use dpma_proto::client::sip_uri;
use dpma_proto::config::{Config, PhoneConfig};
use embassy_futures::select::{Either, select, select3};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_storage::nor_flash::NorFlash as BlockingNorFlash;
use embedded_storage_async::nor_flash::NorFlash;
use opendeskphone_config::nvstore::{ConfigStore, Identity, Kind};
use opendeskphone_dpma::{self as dpma, DpmaConfig, DpmaHandle, SavedProvisioning, discovery};
use opendeskphone_platform::{Board, Net, NetError, TlsAcceptor, TlsConnector};
use opendeskphone_sip::transport::embassy::Network;
use opendeskphone_sip::{
    AccountConfig, AccountId, CallId, Dial, Incoming, LocalCalls, Media, MediaOffer, SipError, Ua,
    UaConfig, UaEvent,
};
use opendeskphone_state::{self as state, Command, DiscoveredServer, ProvisionPhase, Reply, Topic};
use opendeskphone_web_services::services::config_error;
use opendeskphone_web_services::{Code, Error, pb, server};

use crate::base::{Base, Core, Installer, Role, Snapshot, change_settings, housekeeping};
use crate::web::Backend;
use crate::{Parts, Platform, metrics, spawn};
use opendeskphone_config::store_records::ServerSource;
use opendeskphone_config::view;
use opendeskphone_fxs::line::{
    CallPhase, Ctx, Input, LineConfig, LineFsm, LineView, PumpCtl, Sip, rtp_port,
};
use opendeskphone_fxs::pump::{self, RtpTotals};
use opendeskphone_fxs::settings;
use opendeskphone_fxs::{Fxs, FxsEvent, Lifeline, Line, LineMedia, lifeline};

/// The hardware types of the application, as one parameter.
pub trait Hw: Base {
    type F: Fxs + 'static;
    type T: TlsConnector + Clone + 'static;
}

type PartsOf<H> = Parts<
    <H as Hw>::F,
    <H as Base>::N,
    <H as Base>::B,
    <H as Hw>::T,
    <H as Base>::NF,
    <H as Base>::SF,
    <H as Base>::C,
>;

pub struct HwOf<F, N, B, T, NF, SF, C>(PhantomData<(F, N, B, T, NF, SF, C)>);

impl<F, N, B, T, NF, SF, C> Base for HwOf<F, N, B, T, NF, SF, C>
where
    F: 'static,
    N: Net + Clone + 'static,
    B: Platform + 'static,
    T: 'static,
    NF: NorFlash + embedded_storage_async::nor_flash::MultiwriteNorFlash + 'static,
    SF: BlockingNorFlash + embedded_storage::nor_flash::MultiwriteNorFlash + NorFlash + 'static,
    C: embedded_io_async::Read + embedded_io_async::Write + 'static,
{
    type N = N;
    type B = B;
    type NF = NF;
    type SF = SF;
    type C = C;
}

impl<F, N, B, T, NF, SF, C> Hw for HwOf<F, N, B, T, NF, SF, C>
where
    F: Fxs + 'static,
    N: Net + Clone + 'static,
    B: Platform + 'static,
    T: TlsConnector + Clone + 'static,
    NF: NorFlash + embedded_storage_async::nor_flash::MultiwriteNorFlash + 'static,
    SF: BlockingNorFlash + embedded_storage::nor_flash::MultiwriteNorFlash + NorFlash + 'static,
    C: embedded_io_async::Read + embedded_io_async::Write + 'static,
{
    type F = F;
    type T = T;
}

/// One line's mailbox and what other tasks read of it.
pub struct LineShared {
    pub inbox: Channel<NoopRawMutex, Input, 8>,
    pub pump: PumpCtl,
    pub view: RefCell<LineView>,
    pub idle: Cell<bool>,
    pub reg: RefCell<state::Registration>,
}

pub struct App<H: Hw> {
    pub core: &'static Core<H>,
    pub fxs: &'static H::F,
    pub ua: Ua,
    sip_net: Network<H::N, H::T, SipTls<H>>,
    pub user_agent: String,
    pub lines: Vec<LineShared>,
    /// The DPMA settings changed: start the client over.
    pub dpma_restart: Signal<NoopRawMutex, ()>,
    /// The settings before the DPMA client changed them, until applied.
    dpma_before: RefCell<Option<Snapshot>>,
    dpma_changed: Signal<NoopRawMutex, ()>,
    /// A line's registration changed.
    registrations: Signal<NoopRawMutex, ()>,
    calls: RefCell<metrics::CallTally>,
    /// The packets of RTP streams that stopped.
    rtp: Cell<RtpTotals>,
}

pub fn start<H: Hw>(spawner: embassy_executor::Spawner, parts: PartsOf<H>) {
    spawn::init(spawner);
    let lines = parts.fxs.lines();
    let console = parts.console;
    let core: &'static Core<H> = Box::leak(Box::new(Core::new(
        parts.net,
        parts.board,
        parts.fill_random,
        parts.store,
        parts.nvram,
        parts.slots,
        parts.golden,
        parts.stock,
        parts.running_slot,
        parts.board_id,
        parts.version,
        parts.model,
        parts.last_reboot_reason,
        state::Phase::Running,
    )));
    let user_agent = format!("Digium {} {}", core.model, core.version);
    let config = core.store.config();
    parts.fxs.set_tone_set(view::tone_set(&config.config));
    let sip = view::sip(&config.config);
    let sip_net = Network::new(
        core.net.clone(),
        parts.tls,
        sip.udp_port,
        spawn::sip_spawn,
        parts.fill_random,
    )
    .accept_tls(SipTls(core));
    let mut cfg = UaConfig::new(&user_agent, Ipv4Addr::UNSPECIFIED.into());
    cfg.accounts = accounts(&config.config, usize::from(lines));
    cfg.udp = sip.udp_enabled;
    cfg.tcp_port = sip.tcp_enabled.then_some(sip.tcp_port);
    cfg.tls_port = sip.tls_allowed.then_some(sip.tls_port);
    cfg.local_calls = LocalCalls::from_view(&sip);
    let ua = Ua::new(cfg, sip.udp_port, sip_net.transports(), sip_net.resolver());
    drop(config);
    let app: &'static App<H> = Box::leak(Box::new(App {
        core,
        fxs: parts.fxs,
        ua,
        sip_net,
        user_agent,
        lines: (0..lines)
            .map(|_| LineShared {
                inbox: Channel::new(),
                pump: PumpCtl::default(),
                view: RefCell::default(),
                idle: Cell::new(true),
                reg: RefCell::default(),
            })
            .collect(),
        dpma_restart: Signal::new(),
        dpma_before: RefCell::default(),
        dpma_changed: Signal::new(),
        registrations: Signal::new(),
        calls: RefCell::default(),
        rtp: Cell::default(),
    }));
    log::info!("{} starting, {lines} lines", app.user_agent);
    app.show_registrations(&app.ua.config().accounts);
    spawn::spawn(spawner, async move {
        app.sip_net.run(&app.ua).await;
    });
    spawn::spawn(spawner, app.sip_events());
    spawn::spawn(spawner, app.fxs_events());
    for i in 0..usize::from(lines) {
        spawn::spawn(spawner, app.line_task(i));
        spawn::spawn(spawner, app.pump_task(i));
    }
    spawn::spawn(spawner, async move { core.writer.run().await });
    spawn::spawn(spawner, app.dpma_task());
    spawn::spawn(spawner, app.dpma_follow());
    spawn::spawn(spawner, housekeeping(app));
    if let Some(relay) = core.board.lifeline() {
        spawn::spawn(spawner, app.lifeline_task(relay));
    }
    spawn::spawn(spawner, crate::syslog::run(core));
    spawn::spawn(spawner, crate::web::serve(app));
    if let Some(io) = console {
        spawn::spawn(spawner, crate::console::run(Backend(app), io));
    }
}

/// Accepts SIP over TLS with the web server's certificate.
struct SipTls<H: Hw>(&'static Core<H>);

impl<H: Hw> TlsAcceptor<<H::N as Net>::Tcp> for SipTls<H> {
    type Stream = opendeskphone_tls::ServerTlsStream<<H::N as Net>::Tcp>;

    async fn accept(&self, tcp: <H::N as Net>::Tcp) -> Result<Self::Stream, NetError> {
        let config = self.0.server_config().await.ok_or(NetError::Refused)?;
        opendeskphone_tls::ServerTlsStream::accept(tcp, config, self.0.board)
            .await
            .map_err(|e| match e {
                opendeskphone_tls::TlsError::Net(e) => e,
                _ => NetError::Refused,
            })
    }
}

/// The accounts of the lines the user agent can use.
fn accounts(c: &Config, lines: usize) -> Vec<AccountConfig> {
    (0..lines)
        .filter_map(|i| sip_account(i, &view::account(c, i as u32)?))
        .collect()
}

/// Line `line`'s account `a`, if the user agent can use it.
fn sip_account(line: usize, a: &view::Account) -> Option<AccountConfig> {
    AccountConfig::from_view(AccountId(u8::try_from(line).ok()?), a)
}

fn mac_user(mac: [u8; 6]) -> String {
    mac.iter().map(|b| format!("{b:02x}")).collect()
}

/// The user agent as a line sees it; counts the calls the line ends.
struct LineSip<'a> {
    ua: &'a Ua,
    /// The line's account.
    account: AccountId,
    calls: &'a RefCell<metrics::CallTally>,
}

impl LineSip<'_> {
    fn dial(&self, dial: Dial) -> Result<CallId, SipError> {
        let id = self.ua.next_call_id();
        self.ua.call(id, dial)?;
        Ok(id)
    }
}

impl Sip for LineSip<'_> {
    fn call(
        &self,
        account: AccountId,
        target: &str,
        offer: MediaOffer,
    ) -> Result<CallId, SipError> {
        self.dial(Dial::new(account, target, offer))
    }
    fn ring(&self, id: CallId) -> Result<(), SipError> {
        self.ua.ring(id)
    }
    fn answer(&self, id: CallId, offer: MediaOffer) -> Result<Option<Media>, SipError> {
        let media = self.ua.answer(id, offer)?;
        self.calls.borrow_mut().answered(id);
        Ok(media)
    }
    fn reject(&self, id: CallId, status: u16) -> Result<(), SipError> {
        self.ua.reject(id, status)?;
        self.calls.borrow_mut().hung_up(id);
        Ok(())
    }
    fn hangup(&self, id: CallId) -> Result<(), SipError> {
        self.ua.hangup(id)?;
        self.calls.borrow_mut().hung_up(id);
        Ok(())
    }
    fn hold(&self, id: CallId) -> Result<(), SipError> {
        self.ua.hold(id)
    }
    fn resume(&self, id: CallId) -> Result<(), SipError> {
        self.ua.resume(id)
    }
    fn transfer(&self, id: CallId, target: &str) -> Result<(), SipError> {
        self.ua.transfer(id, target)
    }
    fn transfer_attended(&self, id: CallId, consult: CallId) -> Result<(), SipError> {
        self.ua.transfer_attended(id, consult)
    }
    fn request_t38(&self, id: CallId) -> Result<(), SipError> {
        self.ua.request_t38(id)
    }
    fn follow_refer(
        &self,
        from: CallId,
        target: &str,
        replaces: Option<String>,
        referred_by: Option<String>,
        offer: MediaOffer,
    ) -> Result<CallId, SipError> {
        let mut dial = Dial::new(self.account, target, offer);
        dial.replaces = replaces;
        dial.referred_by = referred_by;
        dial.refer_from = Some(from);
        self.dial(dial).inspect_err(|e| {
            log::warn!("sip: cannot follow a REFER: {e:?}");
            self.ua.refer_failed(from);
        })
    }
}

/// The DPMA client's records, in the settings store.
struct DpmaSink<H: Hw>(&'static App<H>);

impl<H: Hw> dpma::ConfigSink for DpmaSink<H> {
    fn provisioning(&self) -> Option<SavedProvisioning> {
        let mut p = self.0.core.store.lock(|c| c.provisioning().cloned())?;
        // The web UI's "discover" keeps the server, with no source, as a
        // candidate: the client looks for a server instead.
        if p.server_source == ServerSource::SERVER_SOURCE_UNSPECIFIED {
            p.server_url.clear();
        }
        Some(p)
    }

    fn update_provisioning(&self, f: &mut dyn FnMut(&mut SavedProvisioning)) {
        self.0.core.store.lock(|c| {
            c.update_provisioning(f);
        });
    }

    fn apply(&self, config: PhoneConfig, md5: Vec<u8>) -> Result<(), String> {
        self.0.dpma_change(|c| {
            c.update_provisioning(|p| {
                p.config = config.into();
                p.config_md5 = md5;
            });
        });
        Ok(())
    }

    fn firmwares(&self) -> Vec<dpma_proto::config::Firmware> {
        self.0.core.store.config().config.firmwares.items.clone()
    }

    fn ignore_provisioned_firmware(&self) -> Option<bool> {
        Some(
            self.0
                .core
                .store
                .config()
                .config
                .provisioning
                .ignore_firmware
                == Some(true),
        )
    }

    fn forget(&self) -> Result<(), String> {
        self.0.dpma_change(|c| c.remove(Kind::KIND_PROVISIONING));
        Ok(())
    }

    fn identity(&self) -> Option<Identity> {
        self.0.core.store.lock(|c| c.identity().cloned())
    }

    fn update_identity(&self, f: &mut dyn FnMut(&mut Identity)) {
        self.0.core.store.lock(|c| {
            let mut record = c.identity().cloned().unwrap_or_default();
            f(&mut record);
            c.set_identity(record);
        });
    }
}

fn fxs_line(ev: &FxsEvent) -> Line {
    match *ev {
        FxsEvent::OffHook(l)
        | FxsEvent::OnHook(l)
        | FxsEvent::Flash(l)
        | FxsEvent::Digit(l, _)
        | FxsEvent::Fault(l)
        | FxsEvent::Fax(l, _) => l,
    }
}

impl<H: Hw> App<H> {
    /// Hands the user agent the lines' accounts and the SIP settings.  A
    /// new UDP port takes a reboot.
    async fn apply_sip(&self) {
        let r = self.core.store.config();
        let sip = view::sip(&r.config);
        let mut cfg = self.ua.config();
        cfg.accounts = accounts(&r.config, self.lines.len());
        cfg.udp = sip.udp_enabled;
        cfg.tcp_port = sip.tcp_enabled.then_some(sip.tcp_port);
        cfg.tls_port = sip.tls_allowed.then_some(sip.tls_port);
        cfg.local_calls = LocalCalls::from_view(&sip);
        drop(r);
        self.core.state.update::<state::ConfigInfo, _>(|c| {
            c.restart_needed = sip.udp_port != self.ua.local_port();
        });
        self.show_registrations(&cfg.accounts);
        self.ua.reconfigure(cfg).await;
    }

    /// Marks the lines that do not register, and those about to.
    fn show_registrations(&self, accounts: &[opendeskphone_sip::AccountConfig]) {
        for (i, l) in self.lines.iter().enumerate() {
            let registers = accounts
                .iter()
                .any(|a| usize::from(a.id.0) == i && a.register);
            let mut reg = l.reg.borrow_mut();
            if !registers {
                *reg = state::Registration::Disabled;
            } else if matches!(
                *reg,
                state::Registration::Disabled | state::Registration::Unregistered
            ) {
                *reg = state::Registration::Registering;
            }
        }
        self.publish_accounts();
    }

    /// Publishes the lines' accounts and their registrations.
    fn publish_accounts(&self) {
        let r = self.core.store.config();
        let dpma = crate::base::dpma_enabled(&r.config);
        let accounts = self
            .lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| {
                let sip = sip_account(i, &view::account(&r.config, i as u32)?)?;
                let mut a = state::Account::new(sip.id);
                a.label = format!("Line {}", i + 1);
                a.user = sip.user;
                a.server = sip.primary.server;
                a.dpma = dpma;
                a.registration = l.reg.borrow().clone();
                Some(a)
            })
            .collect();
        self.core
            .state
            .update::<state::Accounts, _>(|a| a.accounts = accounts);
        self.registrations.signal(());
    }

    fn registered(&self, id: AccountId) -> bool {
        self.ua.account(id).is_some_and(|a| a.registered)
    }

    fn line_config(&self, i: usize) -> LineConfig {
        let r = self.core.store.config();
        let c = &r.config;
        let account = view::account(c, i as u32);
        let sip = account.as_ref().and_then(|a| sip_account(i, a));
        LineConfig {
            provisioned: sip.is_some(),
            ready: sip.is_some_and(|s| !s.register || self.registered(s.id)),
            dial_plan: account.as_ref().and_then(|a| settings::dial_plan(c, a)),
            codecs: account.map(|a| settings::codecs(c, &a)).unwrap_or_default(),
            features: settings::features(c, Line(i as u8)),
            local_ip: self.core.net_config.borrow().as_ref().map(|c| c.address),
        }
    }

    async fn refresh_lines(&self) {
        for (i, l) in self.lines.iter().enumerate() {
            l.inbox.send(Input::Config(self.line_config(i))).await;
        }
    }

    fn local_time(&self) -> Option<(u8, u8, u8, u8)> {
        let now = self.core.net.unix_time()?;
        let r = self.core.store.config();
        opendeskphone_fxs::clock::local(now, r.config.time.time_zone.as_deref()?)
    }

    // ------------------------------------------------------------- tasks

    async fn sip_events(&'static self) {
        loop {
            match self.ua.next_event().await {
                UaEvent::Registered {
                    account,
                    expires,
                    alternate,
                } => {
                    let account = usize::from(account.0);
                    log::info!("line {account}: registered for {expires} s");
                    if let Some(l) = self.lines.get(account) {
                        *l.reg.borrow_mut() = state::Registration::Registered {
                            host: if alternate {
                                state::ActiveHost::Alternate
                            } else {
                                state::ActiveHost::Primary
                            },
                            expires_mono_ms: state::clock::mono_ms() + u64::from(expires) * 1000,
                        };
                        self.publish_accounts();
                        l.inbox.send(Input::Config(self.line_config(account))).await;
                    }
                }
                UaEvent::RegistrationFailed {
                    account,
                    status,
                    reason,
                    retry_secs,
                    ..
                } => {
                    let account = usize::from(account.0);
                    log::warn!("line {account}: registration failed: {status}");
                    if let Some(l) = self.lines.get(account) {
                        *l.reg.borrow_mut() = state::Registration::Failed {
                            code: status,
                            reason,
                            retry_mono_ms: state::clock::mono_ms() + u64::from(retry_secs) * 1000,
                        };
                        self.publish_accounts();
                        l.inbox.send(Input::Config(self.line_config(account))).await;
                    }
                }
                UaEvent::Incoming(inc) => {
                    let Incoming {
                        call,
                        account,
                        caller,
                        replaces,
                        ..
                    } = *inc;
                    let account = usize::from(account.0);
                    self.calls.borrow_mut().incoming(call);
                    match self.lines.get(account) {
                        Some(l) => {
                            l.inbox
                                .send(Input::Incoming {
                                    call,
                                    caller,
                                    replaces,
                                })
                                .await
                        }
                        None => {
                            if self.ua.reject(call, 404).is_ok() {
                                self.calls.borrow_mut().hung_up(call);
                            }
                        }
                    }
                }
                // Each line ignores the calls it does not have.
                UaEvent::Call(id, ev) => {
                    self.calls.borrow_mut().event(id, &ev);
                    for l in &self.lines {
                        l.inbox.send(Input::Call(id, ev.clone())).await;
                    }
                }
                UaEvent::CheckSync
                    if view::sip(&self.core.store.config().config).enable_check_sync =>
                {
                    log::info!("sip: check-sync received; asking for the configuration again");
                    self.core.state.post(Command::Reprovision);
                }
                // The phone's registration and subscription news.
                _ => {}
            }
        }
    }

    async fn lifeline_task(&'static self, relay: &'static dyn Lifeline) {
        relay.set(false);
        let mut policy = lifeline::Policy::new(lifeline::Mode::Auto, Instant::now());
        loop {
            let registered = self
                .lines
                .iter()
                .any(|l| matches!(*l.reg.borrow(), state::Registration::Registered { .. }));
            policy.set_registered(registered, Instant::now());
            if let Some(connected) = policy.poll(Instant::now()) {
                log::info!(
                    "lifeline: PSTN {}",
                    if connected {
                        "connected"
                    } else {
                        "disconnected"
                    }
                );
                relay.set(connected);
            }
            match policy.deadline() {
                Some(at) => {
                    select(self.registrations.wait(), Timer::at(at)).await;
                }
                None => self.registrations.wait().await,
            }
        }
    }

    async fn fxs_events(&'static self) {
        loop {
            let ev = self.fxs.next_event().await;
            match self.lines.get(usize::from(fxs_line(&ev).0)) {
                Some(l) => l.inbox.send(Input::Fxs(ev)).await,
                None => log::warn!("fxs: event {ev:?} of an unknown line"),
            }
        }
    }

    async fn line_task(&'static self, i: usize) {
        let line = Line(i as u8);
        let shared = &self.lines[i];
        let mut fsm = LineFsm::new(line, self.fxs.legs(), self.fxs.fax_pump().is_some());
        let clock = || self.local_time();
        let cx = Ctx {
            fxs: self.fxs,
            sip: &LineSip {
                ua: &self.ua,
                account: AccountId(line.0),
                calls: &self.calls,
            },
            pump: &shared.pump,
            random: self.core.fill_random,
            clock: &clock,
        };
        fsm.handle(&cx, Input::Config(self.line_config(i))).await;
        loop {
            if let Some(ip) = fsm.announcing() {
                self.announce(line, ip, &shared.inbox).await;
            }
            let input = match fsm.deadline() {
                Some(at) => match select(shared.inbox.receive(), Timer::at(at)).await {
                    Either::First(input) => input,
                    Either::Second(()) => Input::Timeout,
                },
                None => shared.inbox.receive().await,
            };
            fsm.handle(&cx, input).await;
            *shared.view.borrow_mut() = fsm.view();
            shared.idle.set(fsm.idle());
        }
    }

    /// Speaks `ip` until the telephone hangs up or another input arrives.
    /// Each clip plays whole: `Fxs::play` must not be cancelled.
    async fn announce(&self, line: Line, ip: Ipv4Addr, inbox: &Channel<NoopRawMutex, Input, 8>) {
        loop {
            for clip in opendeskphone_prompts::announce_ipv4(ip) {
                if !inbox.is_empty() || !self.fxs.off_hook(line) {
                    return;
                }
                if self.fxs.play(line, clip).await.is_err() {
                    return;
                }
            }
            Timer::after_secs(1).await;
        }
    }

    async fn pump_task(&'static self, i: usize) {
        let line = Line(i as u8);
        let socks = [
            self.bind(rtp_port(line, 0)).await,
            self.bind(rtp_port(line, 1)).await,
        ];
        pump::run(self.fxs, line, &self.lines[i].pump, &socks, &self.rtp).await
    }

    async fn bind(&self, port: u16) -> <H::N as Net>::Udp {
        loop {
            match self.core.net.udp_bind(port) {
                Ok(s) => return s,
                Err(e) => {
                    log::error!("rtp: cannot bind port {port}: {e:?}");
                    Timer::after_secs(5).await;
                }
            }
        }
    }

    /// Runs the DPMA client while provisioning is on, from the start each
    /// time the DPMA settings change.
    async fn dpma_task(&'static self) {
        let mac = mac_user(self.core.board.mac());
        let sink = Arc::new(DpmaSink(self));
        loop {
            if !self.core.dpma_on() {
                self.core.state.set(state::Provisioning {
                    phase: ProvisionPhase::Standalone,
                    ..Default::default()
                });
                self.dpma_restart.wait().await;
                continue;
            }
            self.core.state.set(state::Provisioning::default());
            let mut cfg = DpmaConfig::new(mac.clone(), self.user_agent.clone());
            cfg.match_by_mac = true;
            cfg.max_record = Some(odp_smol_nvram::Nvram::<H::NF>::MAX_RECORD);
            cfg.fill_random = Some(self.core.fill_random);
            cfg.server_menu = self
                .core
                .model
                .parse::<state::Model>()
                .is_ok_and(state::Model::has_screen);
            let (handle, client) = dpma::new(self.core.state.clone(), cfg, sink.clone());
            let client = client
                .with_net(Downloads(self.core))
                .with_installer(Installer(self.core));
            let transport = dpma::sip::transport(&self.ua, &mac);
            let board = self.core.board;
            let blocking = |f: &mut dyn FnMut()| board.blocking(f);
            select3(
                client.run(&transport, &blocking),
                self.discover(&handle),
                self.dpma_restart.wait(),
            )
            .await;
        }
    }

    /// Keeps the DPMA client's discovery inputs current: DHCP option 66
    /// and the servers announced over mDNS, browsed as [`discovery`] says.
    async fn discover(&self, dpma: &DpmaHandle) -> ! {
        let sub = self.core.state.subscribe(Topic::Provisioning);
        let every = Duration::from_secs(discovery::BROWSE_EVERY.as_secs());
        let window = Duration::from_secs(discovery::BROWSE_WINDOW.as_secs());
        let mut address = None;
        let mut mdns: Vec<DiscoveredServer> = Vec::new();
        let mut told = None;
        let mut browse_at = Instant::now();
        loop {
            let net = self.core.net.config().await;
            let moved = address != Some(net.address);
            if moved {
                address = Some(net.address);
                mdns.clear();
            }
            let waiting = discovery::browse_again(&self.core.state.get::<state::Provisioning>());
            let option66 = net.tftp_server_name.as_deref().map(ToString::to_string);
            let report = (option66, mdns.clone());
            if told.as_ref() != Some(&report) {
                dpma.network(true, report.0.clone(), report.1.clone());
                told = Some(report);
            }
            if moved || (waiting && Instant::now() >= browse_at) {
                mdns = self
                    .core
                    .net
                    .browse(discovery::MDNS_SERVICE, window)
                    .await
                    .iter()
                    .filter_map(|s| {
                        discovery::announced(&s.instance, None, &s.addr.to_string(), s.port)
                    })
                    .collect();
                browse_at = Instant::now() + every;
                continue;
            }
            select(sub.changed(), Timer::after(every)).await;
        }
    }

    /// Changes the settings store for the DPMA client, keeping the
    /// settings before for [`Self::dpma_follow`] to apply.
    fn dpma_change(&self, f: impl FnOnce(&mut ConfigStore)) {
        let mut before = self.dpma_before.borrow_mut();
        if before.is_none() {
            *before = Some(self.core.snapshot());
        }
        drop(before);
        self.core.store.lock(f);
        self.dpma_changed.signal(());
    }

    /// Follows the DPMA client: applies the settings the client changes.
    async fn dpma_follow(&'static self) {
        let sub = self.core.state.subscribe(Topic::Provisioning);
        let mut was_provisioned = false;
        loop {
            let changed = match select(sub.changed(), self.dpma_changed.wait()).await {
                Either::First(_) => false,
                Either::Second(()) => true,
            };
            let p = self.core.state.get::<state::Provisioning>();
            let provisioned = p.phase == ProvisionPhase::Provisioned;
            let arrived = provisioned && !was_provisioned;
            was_provisioned = provisioned;
            if arrived && let Some(s) = &p.server {
                log::info!("dpma: provisioned by {}", s.address);
            }
            if changed || arrived {
                self.dpma_settings().await;
            }
        }
    }

    /// Applies what the DPMA client changed in the settings.
    async fn dpma_settings(&self) {
        let before = self.dpma_before.take();
        // The record resolves at the address the server answered at, which
        // the housekeeping task may not have seen yet.
        let moved = self.core.poll_address();
        if let Some(old) = before.or(moved) {
            let new = self.core.snapshot();
            self.core.apply(&old, &new);
            self.settings_changed(&old, &new).await;
        }
    }
}

fn failed(message: String) -> Error {
    Error::new(Code::FailedPrecondition, message)
}

impl<H: Hw> App<H> {
    /// Provisions from `server` (empty: the one discovery finds), or again
    /// from the server in use.
    async fn start_provisioning(&self, server: &str) -> Result<(), Error> {
        let manual = !server.is_empty();
        let uri = if manual {
            sip_uri(server)
        } else {
            String::new()
        };
        let same = self.core.store.lock(|c| {
            crate::base::dpma_enabled(&c.config().config)
                && c.provisioning().is_some_and(|p| {
                    let saved_manual =
                        p.server_source.as_known() == Some(ServerSource::SERVER_SOURCE_LOCAL);
                    saved_manual == manual && (!manual || p.server_url == uri)
                })
        });
        if same {
            return self.provision().await.map_err(failed);
        }
        change_settings(self, |c| {
            if c.config().local().provisioning.enabled.is_some() {
                c.unset("provisioning.enabled")?;
            }
            c.update_provisioning(|p| {
                if manual {
                    if p.server_url != uri {
                        p.user.clear();
                        p.pin.clear();
                    }
                    p.server_url = uri;
                    p.server_source = ServerSource::SERVER_SOURCE_LOCAL.into();
                } else {
                    // The saved server stays a candidate for discovery.
                    p.server_source = ServerSource::SERVER_SOURCE_UNSPECIFIED.into();
                }
                p.token.clear();
                p.config_md5.clear();
            });
            Ok(())
        })
        .await
        .map_err(config_error)
    }

    /// Provisions as `user` with `pin` from the server in use; an error is
    /// what the server said against them.  With DPMA off, keeps them for
    /// when it is on.
    async fn select_user(&self, user: &str, pin: &str) -> Result<(), Error> {
        if !self.core.dpma_on() {
            return change_settings(self, |c| {
                c.update_provisioning(|p| {
                    p.user = user.into();
                    p.pin = pin.into();
                    p.token.clear();
                });
                Ok(())
            })
            .await;
        }
        let sub = self.core.state.subscribe(Topic::Provisioning);
        let chosen = async {
            self.core
                .state
                .send(Command::SelectUser {
                    id: user.into(),
                    pin: pin.into(),
                })
                .await
                .map_err(|e| e.to_string())?;
            loop {
                if let Some(r) = self
                    .core
                    .state
                    .get::<state::Provisioning>()
                    .selection
                    .clone()
                {
                    return r;
                }
                sub.changed().await;
            }
        };
        match with_timeout(Duration::from_secs(30), chosen).await {
            Ok(Err(e)) => {
                log::warn!("dpma: provisioning as {user}: {e}");
                Err(failed(e))
            }
            Ok(Ok(())) => Ok(()),
            Err(_) => Err(failed("The DPMA server did not answer.".into())),
        }
    }
}

/// DPMA's downloads: with TLS when the firmware has it.
#[cfg(feature = "tls")]
use crate::base::Checked as Downloads;
#[cfg(not(feature = "tls"))]
use crate::base::Plain as Downloads;

impl<H: Hw> Role for App<H> {
    type K = H;
    type Services = server::Application;

    fn core(&self) -> &'static Core<H> {
        self.core
    }

    fn fxs_lines(&self) -> Vec<pb::FxsLineStatus> {
        self.lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let view = l.view.borrow();
                pb::FxsLineStatus {
                    index: i as u32,
                    off_hook: view.off_hook,
                    ringing: view.ringing,
                    remote: view.call.clone().unwrap_or_default(),
                }
            })
            .collect()
    }

    fn banner(&self) -> Option<String> {
        self.core.golden_damaged.get().then(|| {
            format!(
                "The golden image, which the device falls back to, is damaged: install {}fw.bin \
                 on the System page to repair it.",
                self.core.model.to_ascii_lowercase()
            )
        })
    }

    async fn settings_changed(&self, old: &Snapshot, new: &Snapshot) {
        self.fxs.set_tone_set(view::tone_set(&new.config.config));
        let (old, new) = (&old.config.config.region, &new.config.config.region);
        let board = self.core.board;
        if old.line_country != new.line_country {
            board
                .set_country(new.line_country.as_deref().unwrap_or_default())
                .await;
        }
        if old.caller_id_standard != new.caller_id_standard {
            board
                .set_caller_id_standard(
                    new.caller_id_standard
                        .and_then(|s| s.as_known())
                        .unwrap_or_default(),
                )
                .await;
        }
        self.apply_sip().await;
        self.refresh_lines().await;
    }

    fn restart_dpma(&self) {
        self.dpma_restart.signal(());
    }

    async fn command(&self, command: Command) -> Result<Reply, Error> {
        match command {
            Command::Reregister { account } => {
                for (id, _) in (0..).map(AccountId).zip(&self.lines) {
                    if account.is_none_or(|a| a == id) {
                        self.ua.reregister(id);
                    }
                }
            }
            Command::StartProvisioning { server } => {
                self.start_provisioning(server.as_deref().unwrap_or_default())
                    .await?
            }
            Command::SelectUser { id, pin } => self.select_user(&id, &pin).await?,
            Command::Reprovision => self.provision().await.map_err(failed)?,
            Command::ForgetProvisioning => {
                change_settings(self, |c| {
                    c.remove(Kind::KIND_PROVISIONING);
                    Ok::<_, Error>(())
                })
                .await?
            }
            Command::SkipProvisioning => change_settings(self, |c| {
                c.set_many(&[("provisioning.enabled", "false")]).map(drop)
            })
            .await
            .map_err(config_error)?,
            _ => return Err(Error::unimplemented()),
        }
        Ok(Reply::Done)
    }

    async fn provision(&self) -> Result<(), String> {
        if !self.core.dpma_on() {
            return Err("DPMA provisioning is off; set provisioning.enabled true.".into());
        }
        match with_timeout(
            Duration::from_secs(20),
            self.core.state.send(Command::Reprovision),
        )
        .await
        {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(format!("DPMA: {e:?}")),
            Err(_) => Err("The DPMA client did not answer.".into()),
        }
    }

    fn user_agent(&self) -> String {
        self.user_agent.clone()
    }

    const SUBSYSTEMS: &'static [state::Subsystem] = &[
        state::Subsystem::Core,
        state::Subsystem::Config,
        state::Subsystem::Net,
        state::Subsystem::Sip,
        state::Subsystem::Dpma,
        state::Subsystem::Web,
        state::Subsystem::Update,
    ];

    /// The user agent and the DPMA client run once the network is up;
    /// registrations and provisioning report their own failures.
    fn health(&self) -> Vec<state::SubsystemHealth> {
        use state::HealthStatus as H;
        let net = match self.core.net_health() {
            H::Ok => H::Ok,
            _ => H::Starting,
        };
        let dpma = match self.core.dpma_on() {
            true => net.clone(),
            false => H::Stopped,
        };
        self.core.health(alloc::vec![
            state::SubsystemHealth {
                subsystem: state::Subsystem::Sip,
                status: net,
            },
            state::SubsystemHealth {
                subsystem: state::Subsystem::Dpma,
                status: dpma,
            },
        ])
    }

    fn tick(&self, blink: bool) {
        for (i, l) in self.lines.iter().enumerate() {
            let view = l.view.borrow();
            let on = if view.off_hook || view.ringing {
                blink
            } else {
                matches!(*l.reg.borrow(), state::Registration::Registered { .. })
            };
            self.fxs.set_led(Line(i as u8), on);
        }
    }

    fn idle(&self) -> bool {
        self.lines.iter().all(|l| l.idle.get())
    }

    fn call_metrics(&self, scrape: &mut metrics::Scrape) {
        scrape.calls = Some(
            self.lines
                .iter()
                .flat_map(|l| l.view.borrow().calls.clone())
                .map(|p| match p {
                    CallPhase::Setup => metrics::CallState::Setup,
                    CallPhase::Ringing => metrics::CallState::Ringing,
                    CallPhase::Active => metrics::CallState::Active,
                    CallPhase::Held => metrics::CallState::Held,
                })
                .collect(),
        );
        scrape.calls_ended = Some(self.calls.borrow().ended.clone());
        let rtp = self.rtp.get();
        scrape.rtp = Some(metrics::Rtp {
            sent: rtp.sent,
            received: rtp.received,
            lost: rtp.lost,
        });
    }
}
