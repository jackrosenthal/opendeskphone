//! Satellite phones (`satellite` in open_dpma.txtpb): the server's end of the
//! tunnels through which phones away from this network reach the module.
//! Not a part of the official DPMA.
//!
//! The crate `opendeskphone-satellite` defines the tunnel.  This file runs its
//! server on a thread, tells the server which phones may connect and where
//! Asterisk is, and keeps the certificates in AstDB, family [`DB_FAMILY`]:
//! the key `server`, and `phone/<name>` for each phone, each the PEM text of
//! the certificate and its private key.  A phone that loses the option keeps
//! the entry, so that a phone far away works again when the option is back;
//! `digium_phones satellite replace` removes an entry.

use crate::users::{self, Phone};
use dpma_ast::cli::{CliArgs, CliCommand, CliResult};
use dpma_ast::log::{LOG_ERROR, LOG_WARNING};
use dpma_ast::{ast_log, bformat, db, dpma_log, threadpool};
use opendeskphone_satellite::credentials::Identity;
use opendeskphone_satellite::server::{self, address_toward, Directory, Registrar, Tunnels};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use tokio::sync::oneshot;

pub const DB_FAMILY: &str = "OpenDPMASatellite";

const SERVER_KEY: &[u8] = b"server";

/// The identities read from AstDB since the last [`sync`].
static IDENTITIES: Mutex<Option<HashMap<Vec<u8>, Identity>>> = Mutex::new(None);
static SITE: Mutex<Option<Arc<Site>>> = Mutex::new(None);
/// Held by [`sync`] and [`stop`] throughout, ahead of the other locks.
static LISTENER: Mutex<Listener> = Mutex::new(Listener {
    running: None,
    error: None,
});

struct Listener {
    running: Option<Running>,
    error: Option<String>,
}

struct Running {
    bind: SocketAddr,
    /// The certificate served, DER.
    certificate: Vec<u8>,
    tunnels: Tunnels,
    /// Dropped to stop the thread.
    stop: oneshot::Sender<()>,
    handle: JoinHandle<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn phone_key(name: &[u8]) -> Vec<u8> {
    bformat!("phone/{}", name)
}

/// The identity stored under `key`, made when there is none.
fn identity(key: &[u8], name: &[u8]) -> Option<Identity> {
    let mut identities = lock(&IDENTITIES);
    let identities = identities.get_or_insert_default();
    if let Some(i) = identities.get(key) {
        return Some(i.clone());
    }
    let stored = db::get(DB_FAMILY, key)
        .map(|pem| Identity::from_pem(&String::from_utf8_lossy(&pem)))
        .and_then(|i| {
            i.map_err(|e| {
                ast_log!(
                    LOG_ERROR,
                    "The satellite certificate '{}' in AstDB is unusable and is replaced: {}",
                    key,
                    e
                )
            })
            .ok()
        });
    let identity = match stored {
        Some(i) => i,
        None => {
            let made =
                Identity::generate(&String::from_utf8_lossy(name)).and_then(|i| {
                    match db::put(DB_FAMILY, key, i.to_pem()) {
                        true => Ok(i),
                        false => Err("cannot write to AstDB".into()),
                    }
                });
            match made {
                Ok(i) => {
                    dpma_log!("Made the satellite certificate '{}'", key);
                    i
                }
                Err(e) => {
                    ast_log!(
                        LOG_ERROR,
                        "Cannot make the satellite certificate '{}': {}",
                        key,
                        e
                    );
                    return None;
                }
            }
        }
    };
    identities.insert(key.to_vec(), identity.clone());
    Some(identity)
}

/// The URL and the credentials (PEM) for `p`, when `p` is a satellite phone.
pub fn access(p: &Phone) -> Option<(String, String)> {
    if !p.satellite {
        return None;
    }
    let url = crate::config::get().satellite_url.clone()?;
    let server = identity(SERVER_KEY, b"server")?;
    let phone = identity(&phone_key(&p.name), &p.name)?;
    Some((url, phone.credentials_pem(&server)))
}

/// What the tunnels' server knows, as of the last [`sync`].
struct Site {
    /// Names by certificate (DER).
    phones: HashMap<Vec<u8>, Vec<u8>>,
    /// The announced SIP URI, and the address in that URI.
    announced: Option<(String, Option<IpAddr>)>,
    /// Where Asterisk listens, and whether for TCP.
    listening: Option<(bool, SocketAddr)>,
}

impl Site {
    fn new(phones: HashMap<Vec<u8>, Vec<u8>>) -> Site {
        let settings = crate::config::settings();
        let announced = settings.and_then(|s| {
            let uri = String::from_utf8_lossy(&s.sip_url()?).into_owned();
            let host = String::from_utf8_lossy(&s.mdns_addr).into_owned();
            let ip = host.trim_matches(['[', ']']).parse().ok();
            Some((uri, ip))
        });
        Site {
            phones,
            announced,
            listening: crate::pjsip::listening(),
        }
    }

    /// This host's address for the phones on its network: the announced
    /// one, else the one Asterisk binds, else that of the default route.
    fn address(&self) -> Option<IpAddr> {
        let toward = |ip: IpAddr| address_toward(SocketAddr::new(ip, 9)).ok();
        let announced = self.announced.as_ref().and_then(|(_, ip)| *ip);
        let bound = self.listening.map(|(_, a)| a.ip());
        announced
            .filter(|ip| toward(*ip) == Some(*ip))
            .or(bound.filter(|ip| !ip.is_unspecified()))
            .or_else(|| toward(announced?))
            // Documentation addresses, which only the default route has.
            .or_else(|| toward(Ipv4Addr::new(192, 0, 2, 1).into()))
            .or_else(|| toward(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1).into()))
    }

    fn registrar(&self) -> Registrar {
        let address = self.address().unwrap_or_else(|| {
            ast_log!(
                LOG_WARNING,
                "Satellite phones cannot reach Asterisk: this host has no default route; set registration_address"
            );
            Ipv4Addr::UNSPECIFIED.into()
        });
        let uri = match (&self.announced, self.listening) {
            (Some((uri, _)), _) => uri.clone(),
            (None, listening) => {
                let (tcp, port) = listening.map_or((false, 5060), |(tcp, a)| (tcp, a.port()));
                format!(
                    "sip:proxy@{}{}",
                    SocketAddr::new(address, port),
                    if tcp { ";transport=tcp" } else { "" }
                )
            }
        };
        Registrar { address, uri }
    }
}

struct Phones;

impl Directory for Phones {
    fn phone(&self, certificate: &[u8]) -> Option<String> {
        let site = lock(&SITE).clone()?;
        let name = site.phones.get(certificate)?;
        Some(String::from_utf8_lossy(name).into_owned())
    }

    fn registrar(&self) -> Registrar {
        let site = lock(&SITE).clone();
        site.unwrap_or_else(|| Arc::new(Site::new(HashMap::new())))
            .registrar()
    }
}

fn satellite_phones() -> Vec<Vec<u8>> {
    users::read()
        .as_ref()
        .map(|reg| {
            reg.phones
                .values()
                .filter(|p| p.satellite)
                .map(|p| p.name.clone())
                .collect()
        })
        .unwrap_or_default()
}

fn start(bind: SocketAddr, server: Identity) -> Result<Running, String> {
    let listener = std::net::TcpListener::bind(bind)
        .and_then(|l| l.set_nonblocking(true).map(|()| l))
        .map_err(|e| format!("cannot listen on {bind}: {e}"))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .thread_name("satellite")
        .build()
        .map_err(|e| e.to_string())?;
    let (stop, stopped) = oneshot::channel::<()>();
    let certificate = server.certificate().to_vec();
    let tunnels = Tunnels::default();
    let served = tunnels.clone();
    let handle = std::thread::Builder::new()
        .name("satellite".into())
        .spawn(move || {
            threadpool::register_thread(&threadpool::thread_name(
                "satellite",
                line!() as i32,
                file!(),
                "start",
            ));
            // Dropping the runtime at the end waits for its threads.
            dpma_ast::guard((), || {
                runtime.block_on(async {
                    let serve = async {
                        let listener = tokio::net::TcpListener::from_std(listener)
                            .map_err(|e| e.to_string())?;
                        server::serve(listener, &server, Arc::new(Phones), served)
                            .await
                            .map_err(|e| e.to_string())
                    };
                    tokio::select! {
                        Err(e) = serve => {
                            ast_log!(LOG_ERROR, "The satellite listener stopped: {}", e)
                        }
                        _ = stopped => {}
                    }
                });
                drop(runtime);
            });
            threadpool::unregister_thread();
        })
        .map_err(|e| e.to_string())?;
    Ok(Running {
        bind,
        certificate,
        tunnels,
        stop,
        handle,
    })
}

fn halt(running: Option<Running>) {
    if let Some(r) = running {
        drop(r.stop);
        let _ = r.handle.join();
    }
}

/// Follows the loaded configuration and AstDB: who may connect, and whether
/// and where the server listens.
pub fn sync() {
    let mut listener = lock(&LISTENER);
    let general = crate::config::get();
    *lock(&IDENTITIES) = None;
    let names = match general.satellite_url {
        Some(_) => satellite_phones(),
        None => Vec::new(),
    };
    let phones = names
        .into_iter()
        .filter_map(|n| Some((identity(&phone_key(&n), &n)?.certificate().to_vec(), n)))
        .collect();
    let site = Arc::new(Site::new(phones));
    *lock(&SITE) = Some(site);

    listener.error = None;
    if general.satellite_url.is_none() {
        halt(listener.running.take());
        return;
    }
    let Some(server) = identity(SERVER_KEY, b"server") else {
        halt(listener.running.take());
        listener.error = Some("no server certificate".into());
        return;
    };
    let current = listener.running.as_ref().is_some_and(|r| {
        r.bind == general.satellite_bind
            && r.certificate == server.certificate()
            && !r.handle.is_finished()
    });
    if current {
        if let Some(r) = &listener.running {
            r.tunnels.recheck();
        }
        return;
    }
    halt(listener.running.take());
    match start(general.satellite_bind, server) {
        Ok(running) => {
            dpma_log!("Listening for satellite phones on {}", running.bind);
            listener.running = Some(running);
        }
        Err(e) => {
            ast_log!(LOG_ERROR, "Satellite phones cannot connect: {}", e);
            listener.error = Some(e);
        }
    }
}

/// Ends every tunnel and waits for the server's thread.
pub fn stop() {
    let mut listener = lock(&LISTENER);
    halt(listener.running.take());
    listener.error = None;
    *lock(&SITE) = None;
    *lock(&IDENTITIES) = None;
}

fn show_satellites(a: &CliArgs) -> CliResult {
    if a.argc() != 3 {
        return CliResult::ShowUsage;
    }
    let general = crate::config::get();
    a.out("---- Satellite Phones ----\n");
    a.out(format!(
        "URL: {}\n",
        general.satellite_url.as_deref().unwrap_or("<Not Set>")
    ));
    {
        let listener = lock(&LISTENER);
        a.out(match (&listener.running, &listener.error) {
            (Some(r), _) if !r.handle.is_finished() => format!("Listening on: {}\n", r.bind),
            (_, Some(e)) => format!("Not listening: {e}\n"),
            _ => "Not listening\n".into(),
        });
    }
    if general.satellite_url.is_some() {
        let registrar = Phones.registrar();
        a.out(format!(
            "Server for the phones: {} from {}\n",
            registrar.uri, registrar.address
        ));
    }
    let names = satellite_phones();
    let tunnels = lock(&LISTENER).running.as_ref().map(|r| r.tunnels.clone());
    for name in &names {
        let connected = tunnels
            .as_ref()
            .is_some_and(|t| t.connected(&String::from_utf8_lossy(name)));
        a.out(bformat!(
            "{}  {}\n",
            name,
            if connected {
                "Connected"
            } else {
                "Not connected"
            }
        ));
    }
    a.out(format!("---- {} Phones Found ----\n", names.len()));
    CliResult::Success
}

fn show_credentials(a: &CliArgs) -> CliResult {
    if a.argc() != 4 {
        return CliResult::ShowUsage;
    }
    let access = {
        let g = users::read();
        g.as_ref()
            .and_then(|reg| reg.phones.get(&a.argv[3]))
            .and_then(access)
    };
    match access {
        Some((url, credentials)) => {
            a.out(format!("{url}\n{credentials}"));
            CliResult::Success
        }
        None => {
            a.out(bformat!(
                "'{}' is not a satellite phone: in open_dpma.txtpb, set satellite_url, and the phone's satellite: true\n",
                a.argv[3]
            ));
            CliResult::Failure
        }
    }
}

/// Also takes a phone without the option, so that the certificate of a lost
/// phone can be removed before the option is on again.
fn replace(a: &CliArgs) -> CliResult {
    if a.argc() != 4 {
        return CliResult::ShowUsage;
    }
    let name = users::read()
        .as_ref()
        .and_then(|reg| reg.phones.get(&a.argv[3]).map(|p| p.name.clone()))
        .unwrap_or_else(|| a.argv[3].clone());
    let key = phone_key(&name);
    if db::get(DB_FAMILY, &key).is_none() {
        a.out(bformat!("Phone '{}' has no satellite certificate\n", name));
        return CliResult::Failure;
    }
    if !db::del(DB_FAMILY, &key) {
        a.out("Cannot write to AstDB: the certificate stays valid\n");
        return CliResult::Failure;
    }
    sync();
    a.out(bformat!(
        "The satellite certificate of phone '{}' is no longer valid.\n",
        name
    ));
    if satellite_phones().contains(&name) {
        a.out(bformat!(
            "The phone gets a new one with its next configuration on this network, or from 'digium_phones satellite credentials {}'.\n",
            name
        ));
    }
    CliResult::Success
}

pub fn commands() -> Vec<CliCommand> {
    vec![
        CliCommand {
            command: "digium_phones show satellites",
            summary: "digium_phones show satellites",
            usage: "Usage digium_phones show satellites\n",
            exec: show_satellites,
            complete: None,
        },
        CliCommand {
            command: "digium_phones satellite credentials",
            summary: "digium_phones satellite credentials",
            usage: "Usage digium_phones satellite credentials <phone name>\n       Prints the URL and the credentials, which include a private key, to enter in the phone's web interface\n",
            exec: show_credentials,
            complete: Some(users::cli::complete_phone),
        },
        CliCommand {
            command: "digium_phones satellite replace",
            summary: "digium_phones satellite replace",
            usage: "Usage digium_phones satellite replace <phone name>\n       Replaces the phone's certificate; the old one no longer connects\n",
            exec: replace,
            complete: Some(users::cli::complete_phone),
        },
    ]
}
