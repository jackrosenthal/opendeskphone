//! Satellite mode: while the server does not answer on the phone's
//! network, the phone's traffic with the server goes through a tunnel to
//! Open DPMA (`opendeskphone-satellite`).
//!
//! [`run`] opens and closes the tunnel.  The others ask [`Satellite`] at
//! each use: SIP, media, name resolution, and the HTTP clients.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use log::{info, warn};
use opendeskphone_config::Config;
use opendeskphone_satellite::client::{self, Tunnel};
use opendeskphone_satellite::{BoxIo, Credentials, Url, pq};
use opendeskphone_sip_core::uri::SipUri;
use opendeskphone_state::{
    Accounts, Calls, Network, Provisioning, SatellitePhase, Store, Topic, Transport,
};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{Notify, watch};
use tokio::time::{Instant, sleep, sleep_until, timeout};

use super::SharedConfig;
use super::net::NetHandle;
use crate::mainrole::Context;

/// How long the server has to answer on the phone's network before the
/// tunnel is tried.
const GRACE: Duration = Duration::from_secs(20);
/// How often a phone in satellite mode looks for the server on the phone's
/// network.
const PROBE: Duration = Duration::from_secs(60);
/// The longest wait between looks, after servers that answered but were not
/// the phone's.
const PROBE_MAX: Duration = Duration::from_secs(3600);
const RETRY: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// A tunnel or a direct connection that lasted this long was a good one.
const STABLE: Duration = Duration::from_secs(120);
/// One for each call the phone holds at once.
const MEDIA_PORTS: u32 = 4;

/// The open tunnel, if any.
#[derive(Clone, Default)]
pub struct Satellite(Arc<watch::Sender<Option<Arc<Tunnel>>>>);

impl Satellite {
    pub fn tunnel(&self) -> Option<Arc<Tunnel>> {
        self.0.borrow().clone()
    }

    fn set(&self, tunnel: Option<Arc<Tunnel>>) {
        let detour = tunnel
            .clone()
            .map(|t| Arc::new(Detour(t)) as Arc<dyn opendeskphone_sip::Detour>);
        self.0.send_replace(tunnel);
        opendeskphone_sip::set_detour(detour);
    }
}

struct Detour(Arc<Tunnel>);

#[async_trait::async_trait]
impl opendeskphone_sip::Detour for Detour {
    fn address(&self) -> SocketAddr {
        SocketAddr::new(self.0.address(), self.0.sip_port())
    }

    async fn send_to(&self, datagram: &[u8], to: SocketAddr) -> Result<(), String> {
        self.0.send_sip(datagram, to).await
    }

    async fn recv_from(&self) -> Option<(Vec<u8>, SocketAddr)> {
        self.0.recv_sip().await
    }

    async fn connect(&self, to: SocketAddr) -> Result<Box<dyn opendeskphone_sip::Stream>, String> {
        let io: BoxIo = self.0.connect(&to.ip().to_string(), to.port()).await?;
        Ok(Box::new(io))
    }
}

#[derive(Clone, PartialEq)]
struct Settings {
    url: Url,
    credentials: Credentials,
}

/// `None`: the phone has no URL or no credentials.
fn settings(cfg: &Config) -> Option<Result<Settings, String>> {
    let (url, pem) = (cfg.satellite_url().value, cfg.satellite_credentials().value);
    if url.is_empty() || pem.is_empty() {
        return None;
    }
    let parse = || {
        Ok(Settings {
            url: url.parse()?,
            credentials: Credentials::from_pem(&pem)?,
        })
    };
    Some(parse().map_err(|e: String| format!("the satellite settings are unusable: {e}")))
}

/// Whether the phone reaches the server: the DPMA server when the phone is
/// provisioned by one, else the server of any account.
fn reached(store: &Store) -> bool {
    let (attached, dpma) = store.read::<Provisioning, _>(|p| (p.attached, p.server.is_some()));
    if dpma {
        return attached;
    }
    store.read::<Accounts, _>(|a| a.accounts.iter().any(|a| a.registration.is_registered()))
}

fn in_call(store: &Store) -> bool {
    store.read::<Calls, _>(|c| !c.calls.is_empty())
}

struct Phone {
    ctx: Context,
    config: SharedConfig,
    net: NetHandle,
    /// The configuration changed.
    changed: Arc<Notify>,
    state: opendeskphone_state::Subscription,
}

pub async fn run(ctx: Context, config: SharedConfig, net: NetHandle, changed: Arc<Notify>) {
    let state = ctx.store.subscribe([
        Topic::Network,
        Topic::Provisioning,
        Topic::Accounts,
        Topic::Calls,
    ]);
    let phone = Phone {
        ctx,
        config,
        net,
        changed,
        state,
    };
    let mut probe = PROBE;
    let mut retry = RETRY;
    // Whether to wait for the server on the phone's network first.
    let mut direct = true;
    loop {
        let settings = match phone.settings() {
            Some(Ok(s)) => s,
            other => {
                let (phase, error) = match other {
                    Some(Err(e)) => (SatellitePhase::Standby, e),
                    _ => (SatellitePhase::Off, String::new()),
                };
                phone.leave(phase, Some(error));
                direct = true;
                phone.changed.notified().await;
                continue;
            }
        };
        if direct {
            phone.leave(SatellitePhase::Standby, None);
            let since = Instant::now();
            if !phone.unreached().await {
                continue;
            }
            if since.elapsed() > STABLE {
                probe = PROBE;
            }
            direct = false;
        }
        phone.phase(SatellitePhase::Connecting, None);
        let opened = tokio::select! {
            opened = phone.open(&settings) => opened,
            () = phone.changed.notified() => continue,
        };
        let tunnel = match opened {
            Ok(t) => Arc::new(t),
            Err(e) => {
                if phone.error() != e {
                    warn!("satellite: {e}");
                }
                phone.leave(SatellitePhase::Connecting, Some(e));
                let wait = Instant::now() + retry;
                retry = (retry * 2).min(RETRY_MAX);
                direct = phone.waited(wait).await;
                continue;
            }
        };
        info!(
            "satellite: connected through {}; the phone is at {}:{}",
            settings.url.host(),
            tunnel.address(),
            tunnel.sip_port()
        );
        let since = Instant::now();
        phone.net.satellite().set(Some(tunnel.clone()));
        phone.phase(SatellitePhase::Connected, Some(String::new()));
        let end = tokio::select! {
            end = phone.connected(&settings, &tunnel, probe) => end,
            () = phone.incoming(&tunnel) => End::Closed(tunnel.closed().await),
        };
        if since.elapsed() > STABLE {
            retry = RETRY;
        }
        match end {
            End::Closed(why) => {
                info!("satellite: the tunnel closed: {why}");
                // A tunnel that does not last is not reopened in a hurry.
                sleep(if retry == RETRY { RETRY / 5 } else { retry }).await;
                retry = (retry * 2).min(RETRY_MAX);
            }
            End::Settings => {}
            End::Moved => {
                info!("satellite: the phone's address changed");
                direct = true;
            }
            End::Found => {
                info!("satellite: a server answers on this network; leaving the tunnel");
                // Should the server not be the phone's, the phone comes
                // back to the tunnel, and looks less often.
                probe = (probe * 2).min(PROBE_MAX);
                direct = true;
            }
        }
    }
}

/// Why satellite mode ended.
enum End {
    Closed(String),
    Settings,
    Moved,
    Found,
}

impl Phone {
    fn config(&self) -> Arc<Config> {
        self.config.lock().unwrap().config()
    }

    fn settings(&self) -> Option<Result<Settings, String>> {
        settings(&self.config())
    }

    fn address(&self) -> Option<Ipv4Addr> {
        self.ctx.store.read::<Network, _>(|n| n.ipv4.address)
    }

    fn error(&self) -> String {
        self.ctx
            .store
            .read::<Network, _>(|n| n.satellite.error.clone())
    }

    fn phase(&self, phase: SatellitePhase, error: Option<String>) {
        self.ctx.store.update::<Network, _>(|n| {
            n.satellite.phase = phase;
            if let Some(e) = error {
                n.satellite.error = e;
            }
        });
    }

    /// Closes the tunnel, if one is open.
    fn leave(&self, phase: SatellitePhase, error: Option<String>) {
        if self.net.satellite().tunnel().is_some() {
            self.net.satellite().set(None);
        }
        self.phase(phase, error);
    }

    /// Waits until the server has been out of reach for [`GRACE`], with the
    /// network up and no call in progress; or, returning false, until the
    /// configuration changes.
    async fn unreached(&self) -> bool {
        let mut end = None;
        loop {
            let up = self.ctx.sim || self.address().is_some();
            if !up || reached(&self.ctx.store) || in_call(&self.ctx.store) {
                end = None;
            } else {
                end.get_or_insert_with(|| Instant::now() + GRACE);
            }
            tokio::select! {
                _ = self.state.changed() => {}
                () = self.changed.notified() => return false,
                () = async { sleep_until(end.unwrap()).await }, if end.is_some() => return true,
            }
        }
    }

    /// Waits until `end`, the configuration changes, or the server is
    /// reached on the phone's network, which it returns.
    async fn waited(&self, end: Instant) -> bool {
        loop {
            if reached(&self.ctx.store) {
                return true;
            }
            tokio::select! {
                _ = self.state.changed() => {}
                () = self.changed.notified() => return false,
                () = sleep_until(end) => return false,
            }
        }
    }

    async fn open(&self, s: &Settings) -> Result<Tunnel, String> {
        let tls = {
            let cfg = self.config();
            let nv = self.config.lock().unwrap().nvdata().clone();
            let roots = super::trust::roots(&nv, &cfg);
            let verify = if cfg.sip().allow_insecure_ssl {
                opendeskphone_tls::Verify::Any
            } else {
                opendeskphone_tls::Verify::Roots {
                    roots: &[&roots],
                    wildcards: true,
                }
            };
            opendeskphone_tls::client_config(
                Arc::new(pq::preferred()),
                Arc::new(tokio_rustls::rustls::time_provider::DefaultTimeProvider),
                verify,
            )
            .map_err(|e| e.to_string())?
        };
        let dial = || async {
            let addr = super::apphttp::resolve(Some(&self.net), s.url.host(), s.url.port())
                .await
                .map_err(std::io::Error::other)?;
            let tcp = TcpStream::connect(addr).await?;
            // The tunnel carries the calls' audio.
            if let Err(e) = opendeskphone_net::qos::mark_socket(
                &tcp,
                opendeskphone_net::TrafficClass::Rtp,
                &self.net.qos(),
            ) {
                warn!("satellite: cannot mark the socket: {e}");
            }
            Ok(tcp)
        };
        client::connect(dial, &s.url, Arc::new(tls), &s.credentials, MEDIA_PORTS).await
    }

    /// Waits for the end of satellite mode.
    async fn connected(&self, settings: &Settings, tunnel: &Tunnel, probe: Duration) -> End {
        let address = self.address();
        let mut look = Instant::now() + probe;
        loop {
            tokio::select! {
                why = tunnel.closed() => return End::Closed(why),
                () = self.changed.notified() => {
                    if !matches!(self.settings(), Some(Ok(s)) if s == *settings) {
                        return End::Settings;
                    }
                }
                _ = self.state.changed() => {
                    let now = self.address();
                    if now.is_some() && now != address {
                        return End::Moved;
                    }
                }
                () = sleep_until(look) => {
                    if !in_call(&self.ctx.store) && self.server_answers().await
                        && !in_call(&self.ctx.store)
                    {
                        return End::Found;
                    }
                    look = Instant::now() + probe;
                }
            }
        }
    }

    /// Hands the connections that arrive for the phone to the phone's SIP
    /// listeners.  Returns when the tunnel closes.
    async fn incoming(&self, tunnel: &Tunnel) {
        while let Some(mut incoming) = tunnel.accept().await {
            let sip = self.config().sip();
            let port = if incoming.tls {
                sip.tls_port
            } else {
                sip.tcp_port
            };
            tokio::spawn(async move {
                if let Ok(mut tcp) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await {
                    let _ = tokio::io::copy_bidirectional(&mut incoming.io, &mut tcp).await;
                }
            });
        }
    }

    /// Whether the phone's server, or another at the same address, answers
    /// on the phone's network.
    async fn server_answers(&self) -> bool {
        let dpma = self
            .ctx
            .store
            .read::<Provisioning, _>(|p| p.server.as_ref().map(|s| s.address.clone()));
        let server = match dpma {
            Some(address) => endpoint(&address),
            None => self
                .config()
                .accounts()
                .into_iter()
                .find_map(|a| a.primary)
                .map(|h| (h.server, h.port, h.transport)),
        };
        let Some((host, port, transport)) = server else {
            return false;
        };
        let answer = async {
            let addr = super::apphttp::resolve(Some(&self.net), &host, port).await?;
            if transport != Transport::Udp {
                return TcpStream::connect(addr)
                    .await
                    .map(drop)
                    .map_err(|e| e.to_string());
            }
            ping(addr).await.map_err(|e| e.to_string())
        };
        matches!(timeout(Duration::from_secs(4), answer).await, Ok(Ok(())))
    }
}

/// The host, port, and transport of a server given as a SIP URI or as
/// `host:port`.
fn endpoint(server: &str) -> Option<(String, u16, Transport)> {
    let uri = SipUri::parse(server).or_else(|| SipUri::parse(&format!("sip:{server}")))?;
    let transport = match uri.params.iter().find(|(k, _)| k == "transport") {
        Some((_, t)) if t.eq_ignore_ascii_case("tcp") => Transport::Tcp,
        Some((_, t)) if t.eq_ignore_ascii_case("tls") => Transport::Tls,
        _ if uri.secure => Transport::Tls,
        _ => Transport::Udp,
    };
    let default = if transport == Transport::Tls {
        5061
    } else {
        5060
    };
    let host = uri.host.trim_matches(['[', ']']).to_owned();
    Some((host, uri.port.unwrap_or(default), transport))
}

/// Asks the SIP server at `addr` for its options, over UDP; any answer will
/// do.
async fn ping(addr: SocketAddr) -> std::io::Result<()> {
    let any: std::net::IpAddr = match addr {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => std::net::Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = UdpSocket::bind((any, 0)).await?;
    socket.connect(addr).await?;
    let local = socket.local_addr()?;
    let id = local.port();
    let request = format!(
        "OPTIONS sip:{addr} SIP/2.0\r\n\
         Via: SIP/2.0/UDP {local};rport;branch=z9hG4bK-reach-{id}\r\n\
         Max-Forwards: 1\r\n\
         From: <sip:phone@{local}>;tag={id}\r\n\
         To: <sip:{addr}>\r\n\
         Call-ID: reach-{id}@{local}\r\n\
         CSeq: 1 OPTIONS\r\n\
         Content-Length: 0\r\n\r\n"
    );
    let mut buf = [0; 2048];
    loop {
        socket.send(request.as_bytes()).await?;
        if let Ok(received) = timeout(Duration::from_secs(1), socket.recv(&mut buf)).await
            && buf[..received?].starts_with(b"SIP/2.0 ")
        {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints() {
        let of = |s: &str| endpoint(s).unwrap();
        assert_eq!(
            of("192.0.2.1:5070"),
            ("192.0.2.1".into(), 5070, Transport::Udp)
        );
        assert_eq!(
            of("sip:proxy@pbx.example.com;transport=TCP"),
            ("pbx.example.com".into(), 5060, Transport::Tcp)
        );
        assert_eq!(
            of("sips:[2001:db8::1]"),
            ("2001:db8::1".into(), 5061, Transport::Tls)
        );
    }
}
