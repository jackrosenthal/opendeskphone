//! What the DPMA client needs from the rest of the main role beyond the
//! configuration sink in `telephony`: the files the configuration names,
//! and the discovery inputs (DHCP option 66 and mDNS), kept current.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use log::info;
use opendeskphone_config::nvstore::Provisioning as SavedProvisioning;
use opendeskphone_config::{Config, Nvdata};
use opendeskphone_dpma::resources::{Files, Kind, Resource, Wanted};
use opendeskphone_dpma::{DpmaHandle, discovery};
use opendeskphone_state::{
    Command, DiscoveredServer, DiscoverySource, ProvisionPhase, Provisioning, Topic,
};
use tokio::sync::watch;

use super::net::NetHandle;
use crate::mainrole::Context;

/// The files the configuration in effect names: `contacts.lists`, the
/// ringtone files of `ringtones.tones`, and `display.wallpaper` with
/// `display.palette` (the palette for that picture: fetched only when the
/// picture is named, and on a model with a color screen).
pub fn wanted_resources(cfg: &Config) -> Wanted {
    let mut wanted = Wanted::default();
    for c in cfg.contact_sources() {
        wanted.resources.push(Resource {
            kind: Kind::ContactList,
            id: c.id,
            url: c.url,
            md5: c.md5,
        });
    }
    for t in cfg.ringtones().tones {
        if let Some(url) = t.url {
            wanted.resources.push(Resource {
                kind: Kind::Ringtone,
                id: t.id,
                url,
                md5: t.md5,
            });
        }
    }
    if cfg.model().is_color() {
        let resource = |r: &opendeskphone_config::pb::Resource, kind: Kind| {
            let url = r.url.as_deref().map(str::trim).filter(|u| !u.is_empty())?;
            Some(Resource {
                kind,
                id: String::new(),
                url: url.to_owned(),
                md5: r.md5.clone().filter(|m| !m.is_empty()),
            })
        };
        if let Some(picture) = cfg.wallpaper().and_then(|w| resource(w, Kind::Wallpaper)) {
            wanted.resources.push(picture);
            wanted
                .resources
                .extend(cfg.palette().and_then(|p| resource(p, Kind::Palette)));
        }
    }
    wanted
}

/// nvdata, for the resource pass.
pub struct NvFiles(pub Nvdata);

impl Files for NvFiles {
    fn read(&self, rel: &str) -> Option<Vec<u8>> {
        self.0.read(rel).ok().flatten()
    }
    fn write(&self, rel: &str, data: &[u8]) -> Result<(), String> {
        if let Some(dir) = self.0.path(rel).parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        self.0.write(rel, data).map_err(|e| e.to_string())
    }
    fn remove(&self, rel: &str) {
        let _ = self.0.remove(rel);
    }
    fn list(&self, dir: &str) -> Vec<String> {
        self.0.list(dir).unwrap_or_default()
    }
    fn contact_document(&self, list: &opendeskphone_config::pb::ContactList) -> Vec<u8> {
        opendeskphone_config::contacts::contact_list_document(list).into_bytes()
    }
}

/// The download client for what a configuration names by URL: firmware
/// images, contact lists, and ringtones.  Names are resolved by the network
/// manager's resolver (the one DHCP feeds), or by the host system's when
/// the manager has none (the simulator).  An `https://` server is checked
/// against the trust bundle ([`super::trust::roots`]) unless
/// `allow_insecure_ssl` is set: the policy of SIP over TLS and of the apps'
/// requests.  (Stock fetches firmware with `curl --insecure`; we check that
/// server too.)  Call it on the runtime.
pub fn downloads(
    net: &NetHandle,
    config: super::SharedConfig,
) -> opendeskphone_dpma::fetch::TokioNet {
    use opendeskphone_dpma::fetch::{TokioNet, Trust};
    use std::net::ToSocketAddrs;
    let (runtime, tunnel, net) = (tokio::runtime::Handle::current(), net.clone(), net.clone());
    TokioNet::with_lookup(Box::new(move |host, port| {
        let Some(resolver) = net.resolver() else {
            return (host, port)
                .to_socket_addrs()?
                .next()
                .ok_or_else(|| std::io::Error::other("no address"));
        };
        let addrs = runtime
            .block_on(resolver.lookup_ip(host, false, false))
            .map_err(|e| std::io::Error::other(format!("{e:?}")))?;
        addrs
            .first()
            .map(|ip| SocketAddr::new(*ip, port))
            .ok_or_else(|| std::io::Error::other("no address"))
    }))
    .with_tunnel(Box::new({
        let net = tunnel.clone();
        move |host, port| {
            let (tunnel, host) = (net.satellite().tunnel()?, host.to_owned());
            Some(Box::pin(async move {
                let io = tunnel.connect(&host, port).await?;
                Ok(Box::new(io) as Box<dyn opendeskphone_dpma::fetch::Io>)
            }))
        }
    }))
    .with_trust(Box::new(move || {
        let store = config.lock().unwrap();
        let cfg = store.config();
        Trust::of(cfg.sip().allow_insecure_ssl, || {
            super::trust::roots(store.nvdata(), &cfg)
        })
    }))
}

/// A `_digiumproxy._udp` announcement as a provisioning server.
fn announced(s: &opendeskphone_net::mdns::Service) -> Option<DiscoveredServer> {
    let sip_url = s
        .txt
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("sipUrl"))
        .map(|(_, v)| v.as_str());
    let host = s
        .addrs
        .first()
        .map_or_else(|| s.host.clone(), |a| a.to_string());
    discovery::announced(&s.instance, sip_url, &host, s.port)
}

/// Keeps the DPMA client's discovery inputs current: whether the network
/// is up, DHCP option 66 (whenever it changes, not only with the address),
/// and the servers announced over mDNS, browsed as [`discovery`] says; the
/// last result is passed along with every report.
///
/// Another address is another network to the client: it is told that the
/// network went down and came up, whether or not the time without an
/// address was seen here, so the session is made anew from the address the
/// phone has now.  (The network subsystem takes the new session as the
/// server's answer at a static address the server gave.)  A new address
/// is reported only once SIP (`sip_address`, from
/// [`opendeskphone_sip::SipHandle::address`]) has it, so the client's
/// messages leave from it.
///
/// The satellite tunnel is such another network, whose one server is the
/// tunnel's.  The client starts with that server if the phone has none.
pub async fn feed_discovery(
    ctx: Context,
    net: NetHandle,
    dpma: DpmaHandle,
    mut sip_address: watch::Receiver<SocketAddr>,
) {
    let sub = ctx.store.subscribe([Topic::Network, Topic::Provisioning]);
    let mut mdns: Vec<DiscoveredServer> = Vec::new();
    let mut told: Option<(bool, Option<String>, Vec<DiscoveredServer>)> = None;
    let mut told_address: Option<(IpAddr, Option<u16>)> = None;
    let mut offered = false;
    let mut browse_at = tokio::time::Instant::now();
    loop {
        let tunnel = net.satellite().tunnel();
        // The tunnel's address may be one that the phone also has or had.
        let (address, option66) = if let Some(t) = &tunnel {
            (Some((t.address(), Some(t.sip_port()))), None)
        } else if ctx.sim {
            (None, None)
        } else {
            ctx.store.read::<opendeskphone_state::Network, _>(|n| {
                (
                    n.ipv4.address.map(|a| (a.into(), None)),
                    Some(n.dhcp_tftp_server.clone()).filter(|s| !s.is_empty()),
                )
            })
        };
        let sip = *sip_address.borrow_and_update();
        if address.is_some_and(|(ip, port)| ip != sip.ip() || port.is_some_and(|p| p != sip.port()))
        {
            tokio::select! {
                _ = sub.changed() => {}
                Ok(()) = sip_address.changed() => {}
            }
            continue;
        }
        let up = ctx.sim || address.is_some();
        let waiting = ctx.store.read::<Provisioning, _>(discovery::browse_again);
        let now = tokio::time::Instant::now();
        // The servers heard belong to the network they were heard on.
        let moved = address != told_address;
        if moved {
            mdns.clear();
            offered = false;
        }
        if let Some(t) = &tunnel {
            mdns = Vec::from_iter(discovery::announced("", Some(t.server()), "", 0));
        }
        let browse = up && !ctx.sim && tunnel.is_none() && (moved || (waiting && now >= browse_at));
        let report = (up, option66, mdns.clone());
        if up && moved && told.as_ref().is_some_and(|t| t.0) {
            info!("dpma: the phone's address changed; the session starts over");
            dpma.network(false, report.1.clone(), report.2.clone());
            told = None;
        }
        told_address = address;
        if told.as_ref() != Some(&report) {
            dpma.network(report.0, report.1.clone(), report.2.clone());
            told = Some(report);
        }
        if waiting
            && !offered
            && let Some(t) = &tunnel
        {
            offered = true;
            let start = Command::StartProvisioning {
                server: Some(t.server().to_owned()),
            };
            ctx.store.post(start);
            continue;
        }
        if browse {
            let found: Vec<DiscoveredServer> = net
                .browse_proxies(discovery::BROWSE_WINDOW)
                .await
                .iter()
                .filter_map(announced)
                .collect();
            if found != mdns {
                info!("dpma: {} server(s) announced over mDNS", found.len());
                mdns = found;
            }
            browse_at = tokio::time::Instant::now() + discovery::BROWSE_EVERY;
            // The store may have moved on during the browse.
            continue;
        }
        tokio::select! {
            _ = sub.changed() => {}
            _ = tokio::time::sleep_until(browse_at), if waiting && up && !ctx.sim && tunnel.is_none() => {}
        }
    }
}

/// Whether the phone starts in its setup (`Phase::Provisioning`: the
/// display shows the provisioning screens, not the idle screen): it has no
/// saved provisioning server and no SIP accounts, as
/// after a factory reset.  This is stock's condition for its `fresh` state
/// (`stateMachine.js`, `StateMachine.start`).
///
/// It is decided from nvdata when start-up ends, not from the DPMA client:
/// the client starts only once the phone has an address, and until then
/// (or for good, with no network) the phone would show an idle screen it
/// cannot place a call from.
pub fn starts_in_setup(cfg: &Config, saved: Option<&SavedProvisioning>) -> bool {
    saved.is_none_or(|p| p.server_url.is_empty()) && cfg.accounts().is_empty()
}

/// The phase the phone is in, given the one it was in, the DPMA client's,
/// and the number of SIP accounts.
///
/// Setup begins at the start ([`starts_in_setup`]) or when the client comes
/// to wait for a server on a phone without accounts (it waits only when no
/// server is saved, e.g., after "Forget server").  It ends when the phone
/// is provisioned or the user chose to go on without a server.  A phone
/// with a saved server or with accounts of its own never enters it.
pub fn system_phase(
    now: opendeskphone_state::Phase,
    provisioning: &ProvisionPhase,
    accounts: usize,
) -> opendeskphone_state::Phase {
    use opendeskphone_state::Phase;
    match (now, provisioning) {
        (Phase::Running, ProvisionPhase::AwaitingServer) if accounts == 0 => Phase::Provisioning,
        (Phase::Provisioning, ProvisionPhase::Provisioned | ProvisionPhase::Standalone) => {
            Phase::Running
        }
        (now, _) => now,
    }
}

/// Keeps `System::phase` at [`system_phase`].  Runs from the start of the
/// main role, whether or not the DPMA client ever starts.
pub async fn follow_setup(store: opendeskphone_state::Store) {
    let sub = store.subscribe([Topic::System, Topic::Provisioning, Topic::Accounts]);
    loop {
        let provisioning = store.read::<Provisioning, _>(|p| p.phase.clone());
        let accounts = store.read::<opendeskphone_state::Accounts, _>(|a| a.accounts.len());
        let now = store.read::<opendeskphone_state::System, _>(|s| s.phase);
        let next = system_phase(now, &provisioning, accounts);
        if next != now {
            if next == opendeskphone_state::Phase::Provisioning {
                info!("setup: no saved server and no accounts; showing the server menu");
            } else {
                info!("setup: over ({provisioning:?})");
            }
            // Only the step that was decided on: a shutdown that began in
            // between stays.
            store.update::<opendeskphone_state::System, _>(|s| {
                if s.phase == now {
                    s.phase = next;
                }
            });
        }
        sub.changed().await;
    }
}

/// What the user chose on the setup screens before the DPMA client existed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EarlyChoice {
    /// The server address entered ("Enter address...").
    pub server: Option<String>,
    /// "Use without a server".
    pub standalone: bool,
}

impl EarlyChoice {
    /// Takes a provisioning command the way the client would, as far as
    /// that can be done without it: a server is remembered for the client,
    /// and going on without a server takes effect at once.  Returns the
    /// phase to show, if it changes, and the reply.
    pub fn take(
        &mut self,
        command: &opendeskphone_state::Command,
    ) -> (
        Option<ProvisionPhase>,
        Result<opendeskphone_state::Reply, opendeskphone_state::CommandError>,
    ) {
        use opendeskphone_state::{Command, CommandError, Reply};
        match command {
            Command::StartProvisioning { server } => {
                if let Some(s) = server.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    self.server = Some(s.to_string());
                }
                self.standalone = false;
                (Some(ProvisionPhase::Idle), Ok(Reply::Done))
            }
            Command::Reprovision => {
                self.standalone = false;
                (Some(ProvisionPhase::Idle), Ok(Reply::Done))
            }
            Command::SkipProvisioning => {
                self.standalone = true;
                (Some(ProvisionPhase::Standalone), Ok(Reply::Done))
            }
            _ => (
                None,
                Err(CommandError::Failed(
                    "provisioning has not started: the phone has no network address yet".into(),
                )),
            ),
        }
    }

    /// The commands that tell the client, once it exists, what was chosen.
    pub fn replay(&self) -> Vec<opendeskphone_state::Command> {
        use opendeskphone_state::Command;
        let mut v = Vec::new();
        if let Some(server) = &self.server {
            v.push(Command::StartProvisioning {
                server: Some(server.clone()),
            });
        }
        if self.standalone {
            v.push(Command::SkipProvisioning);
        }
        v
    }
}

/// The provisioning commands' handler until the DPMA client takes them
/// over.  The client starts only once the phone has an address; a phone in
/// its setup with no network must still let its user go on without a
/// server or enter one.
pub struct EarlyCommands {
    choice: Arc<std::sync::Mutex<EarlyChoice>>,
    task: tokio::task::JoinHandle<()>,
}

/// Registers the early handler.  Call it before the client can start.
pub fn early_commands(store: &opendeskphone_state::Store) -> EarlyCommands {
    let rx = store.handle(opendeskphone_state::Domain::Provisioning);
    let choice = Arc::new(std::sync::Mutex::new(EarlyChoice::default()));
    let (store, shared) = (store.clone(), choice.clone());
    let task = tokio::spawn(async move {
        while let Some(envelope) = rx.next().await {
            let (command, responder) = envelope.split();
            let (phase, reply) = {
                let mut choice = shared.lock().unwrap();
                let r = choice.take(&command);
                let server = choice.server.clone();
                if r.0.is_some() {
                    store.update::<Provisioning, _>(|p| {
                        p.phase = r.0.clone().unwrap();
                        p.server = server.map(|s| DiscoveredServer {
                            source: DiscoverySource::Manual,
                            name: s.clone(),
                            address: s,
                        });
                    });
                }
                r
            };
            if let Some(phase) = phase {
                info!("setup: before the provisioning client: {command:?} ({phase:?})");
            }
            responder.reply(reply);
        }
    });
    EarlyCommands { choice, task }
}

impl EarlyCommands {
    /// The client has registered itself for the commands: stop, and tell
    /// it what the user chose meanwhile.  Call it right after the client
    /// starts and before it hears of the network, so that a phone used
    /// without a server does not pass through the server menu again.
    pub fn hand_over(self, store: &opendeskphone_state::Store) {
        self.task.abort();
        for command in self.choice.lock().unwrap().replay() {
            if !store.post(command) {
                log::warn!(
                    "setup: the provisioning client did not take the choice made before it started"
                );
            }
        }
    }
}

/// Starts [`feed_discovery`].
pub fn start_discovery(
    ctx: &Context,
    net: &NetHandle,
    dpma: &DpmaHandle,
    sip_address: watch::Receiver<SocketAddr>,
) {
    tokio::spawn(feed_discovery(
        ctx.clone(),
        net.clone(),
        dpma.clone(),
        sip_address,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendeskphone_config::{Model, phone_config};

    fn config_on(model: Model, settings: &[(&str, &str)]) -> Config {
        Config::of(
            model,
            &phone_config(settings, &[]).unwrap(),
            &Default::default(),
        )
    }

    fn config(settings: &[(&str, &str)]) -> Config {
        config_on(Model::D60, settings)
    }

    #[test]
    fn resources_of_a_provisioned_configuration() {
        let mut served = phone_config(&[], &[]).unwrap();
        let c = served.config.get_or_insert_default();
        let resource =
            |id: &str, url: &str, md5: Option<&str>| opendeskphone_config::pb::Resource {
                id: Some(id.into()),
                url: Some(url.into()),
                md5: md5.map(str::to_owned),
                ..Default::default()
            };
        c.contacts.get_or_insert_default().lists = opendeskphone_config::pb::ContactLists {
            items: vec![
                resource("0", "file://team.xml", None),
                resource(
                    "1",
                    "http://pbx/files/all.xml",
                    Some("0123456789abcdef0123456789abcdef"),
                ),
            ],
            ..Default::default()
        }
        .into();
        c.ringtones.get_or_insert_default().tones = opendeskphone_config::pb::Tones {
            items: vec![
                opendeskphone_config::pb::Tone {
                    file: opendeskphone_config::pb::Resource {
                        id: Some("Digium".into()),
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                },
                opendeskphone_config::pb::Tone {
                    file: resource("Chimes", "file://chimes.sln", None).into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
        .into();
        let w = wanted_resources(&Config::of(Model::D60, &served, &Default::default()));
        let r = |kind, id: &str, url: &str, md5: Option<&str>| Resource {
            kind,
            id: id.into(),
            url: url.into(),
            md5: md5.map(str::to_string),
        };
        assert_eq!(
            w.resources,
            vec![
                r(Kind::ContactList, "0", "file://team.xml", None),
                r(
                    Kind::ContactList,
                    "1",
                    "http://pbx/files/all.xml",
                    Some("0123456789abcdef0123456789abcdef")
                ),
                r(Kind::Ringtone, "Chimes", "file://chimes.sln", None),
            ]
        );
        assert_eq!(wanted_resources(&config(&[])), Wanted::default());
    }

    #[test]
    fn the_wallpaper_picture_and_its_palette_file_are_resources() {
        const PICTURE: (&str, &str) = ("display.wallpaper.url", "file://wall.png");
        let palette = [
            ("display.palette.url", "http://pbx/files/wall.txtpb"),
            ("display.palette.md5", "ab"),
        ];
        let on = |model, settings: &[(&str, &str)]| {
            wanted_resources(&config_on(model, settings)).resources
        };
        let r = |kind, url: &str, md5: Option<&str>| Resource {
            kind,
            id: String::new(),
            url: url.into(),
            md5: md5.map(str::to_string),
        };
        let d65 = Model::D65;
        assert_eq!(
            on(d65, &[PICTURE]),
            vec![r(Kind::Wallpaper, "file://wall.png", None)]
        );
        assert_eq!(
            on(d65, &[PICTURE, palette[0], palette[1]]),
            vec![
                r(Kind::Wallpaper, "file://wall.png", None),
                r(Kind::Palette, "http://pbx/files/wall.txtpb", Some("ab"))
            ]
        );
        // A palette file without a picture is not fetched; neither is
        // anything on a model with a gray screen.
        assert_eq!(on(d65, &palette), vec![]);
        assert_eq!(on(Model::D50, &[PICTURE, palette[0]]), vec![]);
        // A picture without a URL names nothing.
        assert_eq!(on(d65, &[("display.wallpaper.url", " ")]), vec![]);
    }

    #[test]
    fn nvdata_as_resource_files() {
        let dir =
            std::env::temp_dir().join(format!("opendeskphone-provisioning-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nv = Nvdata::new(&dir);
        let f = NvFiles(nv.clone());
        // The directories need not exist yet.
        f.write("contact_lists/0", b"<contacts/>").unwrap();
        f.write("md5s/0", b"0123456789abcdef0123456789abcdef")
            .unwrap();
        assert_eq!(
            f.read("contact_lists/0").as_deref(),
            Some(&b"<contacts/>"[..])
        );
        assert_eq!(f.list("contact_lists"), vec!["0"]);
        // The same files through the names the rest of the firmware uses.
        assert_eq!(
            nv.contact_list("0").unwrap().as_deref(),
            Some(&b"<contacts/>"[..])
        );
        assert_eq!(
            nv.cached_md5("0").unwrap().as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        f.remove("contact_lists/0");
        assert_eq!(f.read("contact_lists/0"), None);
        assert!(f.list("ringtones").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn choices_made_before_the_client_exists() {
        use opendeskphone_state::{Command, Reply};
        // "Use without a server": at once, and the client is told.
        let mut c = EarlyChoice::default();
        assert_eq!(
            c.take(&Command::SkipProvisioning),
            (Some(ProvisionPhase::Standalone), Ok(Reply::Done))
        );
        assert_eq!(c.replay(), [Command::SkipProvisioning]);
        // Setup ends with it (see `system_phase`).
        assert_eq!(
            system_phase(
                opendeskphone_state::Phase::Provisioning,
                &ProvisionPhase::Standalone,
                0
            ),
            opendeskphone_state::Phase::Running
        );
        // An address entered afterward is what counts.
        assert_eq!(
            c.take(&Command::StartProvisioning {
                server: Some(" 10.0.0.5:5060 ".into())
            }),
            (Some(ProvisionPhase::Idle), Ok(Reply::Done))
        );
        assert_eq!(
            c.replay(),
            [Command::StartProvisioning {
                server: Some("10.0.0.5:5060".into())
            }]
        );
        // Retry without an address keeps the one entered.
        assert_eq!(
            c.take(&Command::StartProvisioning { server: None }).1,
            Ok(Reply::Done)
        );
        assert_eq!(
            c.replay(),
            [Command::StartProvisioning {
                server: Some("10.0.0.5:5060".into())
            }]
        );
        // An address, then "Use without a server": the client gets both,
        // and stays out of the way until asked again.
        assert_eq!(
            c.take(&Command::SkipProvisioning),
            (Some(ProvisionPhase::Standalone), Ok(Reply::Done))
        );
        assert_eq!(
            c.replay(),
            [
                Command::StartProvisioning {
                    server: Some("10.0.0.5:5060".into())
                },
                Command::SkipProvisioning
            ]
        );
        // What needs the client says so.
        assert!(
            c.take(&Command::SelectUser {
                id: "100".into(),
                pin: String::new()
            })
            .1
            .is_err()
        );
        assert!(c.take(&Command::ForgetProvisioning).1.is_err());
        assert!(EarlyChoice::default().replay().is_empty());
    }

    #[test]
    fn a_phone_starts_in_setup_without_a_server_and_accounts() {
        let mut local = opendeskphone_config::pb::Config::default();
        local.accounts.get_or_insert_default().items = vec![opendeskphone_config::pb::Account {
            index: Some(1),
            username: Some("100".into()),
            ..Default::default()
        }];
        let with_account = Config::of(Model::D60, &Default::default(), &local);
        let saved = SavedProvisioning {
            server_url: "sip:proxy@10.0.0.5:5060".into(),
            ..Default::default()
        };
        // After a factory reset: no server, no accounts.
        assert!(starts_in_setup(&config(&[]), None));
        assert!(starts_in_setup(
            &config(&[]),
            Some(&SavedProvisioning::default())
        ));
        // A saved server: the phone goes to it, whatever comes of it.
        assert!(!starts_in_setup(&config(&[]), Some(&saved)));
        // Accounts of the phone's own.
        assert!(!starts_in_setup(&with_account, None));
    }

    #[test]
    fn setup_is_for_a_phone_with_no_server_and_no_accounts() {
        use opendeskphone_state::Phase;
        let failed = ProvisionPhase::Failed {
            reason: "no answer".into(),
            code: None,
            detail: String::new(),
        };
        // After a factory reset: no saved server, so the client waits for
        // one, and no accounts.  The server menu takes the display.
        assert_eq!(
            system_phase(Phase::Running, &ProvisionPhase::AwaitingServer, 0),
            Phase::Provisioning
        );
        // It keeps it before the client has started (no address yet),
        // through the choice of a server and of a user, and through a
        // failure.
        for p in [
            ProvisionPhase::AwaitingServer,
            ProvisionPhase::Handshaking,
            ProvisionPhase::AwaitingUser,
            ProvisionPhase::FetchingConfig,
            ProvisionPhase::Applying,
            failed.clone(),
            ProvisionPhase::Idle,
        ] {
            assert_eq!(
                system_phase(Phase::Provisioning, &p, 0),
                Phase::Provisioning,
                "{p:?}"
            );
        }
        // Provisioned, or used without a server: the idle screen.
        assert_eq!(
            system_phase(Phase::Provisioning, &ProvisionPhase::Provisioned, 1),
            Phase::Running
        );
        assert_eq!(
            system_phase(Phase::Provisioning, &ProvisionPhase::Standalone, 0),
            Phase::Running
        );
        // A phone with a saved server goes straight to it and never waits
        // for one; whatever happens then, the idle screen stays.
        for p in [
            ProvisionPhase::Idle,
            ProvisionPhase::Handshaking,
            ProvisionPhase::AwaitingUser,
            ProvisionPhase::FetchingConfig,
            failed,
            ProvisionPhase::Provisioned,
        ] {
            assert_eq!(system_phase(Phase::Running, &p, 0), Phase::Running, "{p:?}");
        }
        // A phone with accounts of its own and no server is not held up.
        assert_eq!(
            system_phase(Phase::Running, &ProvisionPhase::AwaitingServer, 1),
            Phase::Running
        );
        // Start-up, recovery, and shutdown are not setup's to change.
        for now in [
            Phase::Starting,
            Phase::NetworkWait,
            Phase::Recovery,
            Phase::ShuttingDown,
        ] {
            assert_eq!(system_phase(now, &ProvisionPhase::AwaitingServer, 0), now);
        }
    }

    #[test]
    fn announcements() {
        let mut s = opendeskphone_net::mdns::Service {
            instance: "Digium Phone Config Server".into(),
            fullname: "Digium Phone Config Server._digiumproxy._udp.local".into(),
            host: "pbx.local".into(),
            port: 5060,
            addrs: vec!["10.0.0.5".parse().unwrap()],
            txt: [("serviceType".to_string(), "asterisk".to_string())].into(),
        };
        assert_eq!(announced(&s).unwrap().address, "10.0.0.5:5060");
        s.txt.insert(
            "SIPURL".into(),
            "sip:proxy@10.0.0.5:5062;transport=tcp".into(),
        );
        assert_eq!(
            announced(&s).unwrap().address,
            "sip:proxy@10.0.0.5:5062;transport=tcp"
        );
        s.txt.clear();
        s.addrs.clear();
        assert_eq!(announced(&s).unwrap().address, "pbx.local:5060");
        s.host.clear();
        assert!(announced(&s).is_none());
    }
}
