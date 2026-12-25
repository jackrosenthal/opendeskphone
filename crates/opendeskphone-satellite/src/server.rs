//! Open DPMA's end of the tunnel.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::pki_types::{CertificateDer, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::sign::SingleCertAndKey;
use rustls::{DigitallySignedStruct, DistinguishedName, ServerConfig, SignatureScheme};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

use crate::credentials::Identity;
use crate::mux::{self, Opener, Stream};
use crate::proto::__buffa::oneof::open::Kind;
use crate::proto::{self, Datagram, Open};
use crate::{BoxIo, SETUP, SILENCE, pq, wire, ws};

/// Connections that have not shown a certificate yet, at once.
const STRANGERS: usize = 64;
/// The most pairs of media ports a phone gets.
const MEDIA_PORTS: u32 = 8;
/// Datagrams that wait for the tunnel; media beyond them is dropped.
const QUEUE: usize = 64;

/// What the server knows of its phones.  After a change, call
/// [`Tunnels::recheck`].
pub trait Directory: Send + Sync + 'static {
    /// The name of the phone that has `certificate` (DER), if one may
    /// connect with that certificate.
    fn phone(&self, certificate: &[u8]) -> Option<String>;
    /// The DPMA server the phones are to use.
    fn registrar(&self) -> Registrar;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registrar {
    /// The host's address on the way to the server: the phones' ports open
    /// there ([`address_toward`]).
    pub address: IpAddr,
    /// A SIP URI.
    pub uri: String,
}

/// The address this host uses toward `peer`.
pub fn address_toward(peer: SocketAddr) -> io::Result<IpAddr> {
    let any: IpAddr = match peer {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => std::net::Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = std::net::UdpSocket::bind((any, 0))?;
    socket.connect(peer)?;
    Ok(socket.local_addr()?.ip())
}

struct Verifier(Arc<dyn Directory>);

impl std::fmt::Debug for Verifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Verifier")
    }
}

impl ClientCertVerifier for Verifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        match self.0.phone(certificate) {
            Some(_) => Ok(ClientCertVerified::assertion()),
            None => Err(rustls::CertificateError::ApplicationVerificationFailure.into()),
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.3 only".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            certificate,
            signature,
            &pq::only().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ML_DSA_65]
    }
}

/// The open tunnels of a server.
#[derive(Clone, Default)]
pub struct Tunnels(Arc<Registry>);

#[derive(Default)]
struct Registry {
    /// By the phone's name: a new tunnel ends the one before, whose end the
    /// server may not have noticed yet.
    phones: Mutex<HashMap<String, oneshot::Sender<()>>>,
    recheck: watch::Sender<()>,
}

impl Tunnels {
    pub fn connected(&self, phone: &str) -> bool {
        let phones = self.0.phones.lock().unwrap();
        phones.get(phone).is_some_and(|end| !end.is_closed())
    }

    /// Closes the tunnels of the phones that the [`Directory`] no longer
    /// knows by the same certificate.
    pub fn recheck(&self) {
        self.0.recheck.send_replace(());
    }
}

struct Shared {
    directory: Arc<dyn Directory>,
    tls: tokio_rustls::TlsAcceptor,
    strangers: Semaphore,
    tunnels: Tunnels,
}

/// Serves tunnels on `listener`, over HTTP without TLS, until dropped.
pub async fn serve(
    listener: TcpListener,
    identity: &Identity,
    directory: Arc<dyn Directory>,
    tunnels: Tunnels,
) -> Result<std::convert::Infallible, rustls::Error> {
    let mut tls = ServerConfig::builder_with_provider(Arc::new(pq::only()))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(Verifier(directory.clone())))
        .with_cert_resolver(Arc::new(SingleCertAndKey::from(identity.certified.clone())));
    // A resumed session would skip the check of the phone's certificate.
    tls.send_tls13_tickets = 0;
    let shared = Arc::new(Shared {
        directory,
        tls: Arc::new(tls).into(),
        strangers: Semaphore::new(STRANGERS),
        tunnels,
    });
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((tcp, from)) => {
                    let shared = shared.clone();
                    connections.spawn(async move {
                        if let Err(e) = connection(&shared, tcp).await {
                            log::info!("satellite: connection from {from}: {e}");
                        }
                    });
                }
                Err(e) => {
                    log::warn!("satellite: accepting a connection: {e}");
                    sleep(Duration::from_millis(200)).await;
                }
            },
            Some(_) = connections.join_next() => {}
        }
    }
}

async fn connection(shared: &Shared, tcp: TcpStream) -> Result<(), String> {
    crate::tune(&tcp);
    let permit = shared
        .strangers
        .try_acquire()
        .map_err(|_| "too many connections".to_owned())?;
    let tls = timeout(SETUP, async {
        let tunnel = ws::accept(tcp).await?;
        shared.tls.accept(tunnel).await
    })
    .await
    .map_err(|_| "timed out".to_owned())?
    .map_err(|e| e.to_string())?;
    drop(permit);
    let certificate = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|c| c.first())
        .ok_or("no certificate")?
        .clone()
        .into_owned();
    // Ahead of the check, to miss no change after it.
    let mut recheck = shared.tunnels.0.recheck.subscribe();
    let name = shared
        .directory
        .phone(&certificate)
        .ok_or("unknown phone")?;
    let phones = &shared.tunnels.0.phones;
    let (end, mut ended) = oneshot::channel();
    // Dropping the earlier sender ends the earlier tunnel.
    phones.lock().unwrap().insert(name.clone(), end);
    log::info!("satellite: phone '{name}' connected");
    let still_known = async {
        while recheck.changed().await.is_ok() {
            if shared.directory.phone(&certificate).as_ref() != Some(&name) {
                break;
            }
        }
    };
    let why = tokio::select! {
        why = tunnel(shared, tls) => why,
        _ = &mut ended => "the phone connected again".to_owned(),
        () = still_known => "the phone's certificate is no longer valid".to_owned(),
    };
    log::info!("satellite: phone '{name}' disconnected: {why}");
    // A closed channel is this tunnel's; an open one, its successor's.
    drop(ended);
    let mut phones = phones.lock().unwrap();
    if phones.get(&name).is_some_and(oneshot::Sender::is_closed) {
        phones.remove(&name);
    }
    Ok(())
}

/// Whether a phone may reach `ip` through ports on `own`: what a phone on
/// that network could reach.  This host's loopback services are not, unless
/// the ports are on loopback as well.
fn reachable(ip: IpAddr, own: IpAddr) -> bool {
    let ip = ip.to_canonical();
    let special = match ip {
        IpAddr::V4(a) => a.is_unspecified() || a.is_broadcast() || a.is_link_local(),
        IpAddr::V6(a) => a.is_unspecified() || a.is_unicast_link_local(),
    };
    !special && !ip.is_multicast() && (!ip.is_loopback() || own.is_loopback())
}

/// The ports lent to a phone.
struct Ports {
    udp: HashMap<u16, Arc<UdpSocket>>,
    sip: (TcpListener, u16),
    sips: (TcpListener, u16),
    media: Vec<u16>,
}

impl Ports {
    async fn open(ip: IpAddr, media: u32) -> io::Result<Self> {
        let mut udp = HashMap::new();
        let mut tries = 0;
        let mut again = |e: io::Error| {
            tries += 1;
            if tries > 200 { Err(e) } else { Ok(()) }
        };
        let sip = loop {
            let socket = UdpSocket::bind((ip, 0)).await?;
            let port = socket.local_addr()?.port();
            match TcpListener::bind((ip, port)).await {
                Ok(listener) => {
                    udp.insert(port, Arc::new(socket));
                    break (listener, port);
                }
                Err(e) => again(e)?,
            }
        };
        let listener = TcpListener::bind((ip, 0)).await?;
        let port = listener.local_addr()?.port();
        let sips = (listener, port);
        let mut pairs = Vec::new();
        while pairs.len() < media.min(MEDIA_PORTS) as usize {
            let first = UdpSocket::bind((ip, 0)).await?;
            let port = first.local_addr()?.port();
            // The port with this one in an even and odd pair.
            match UdpSocket::bind((ip, port ^ 1)).await {
                Ok(second) => {
                    udp.insert(port, Arc::new(first));
                    udp.insert(port ^ 1, Arc::new(second));
                    pairs.push(port & !1);
                }
                Err(e) => again(e)?,
            }
        }
        Ok(Ports {
            udp,
            sip,
            sips,
            media: pairs,
        })
    }
}

/// Runs a phone's tunnel; returns why it ended.
async fn tunnel(shared: &Shared, tls: tokio_rustls::server::TlsStream<BoxIo>) -> String {
    let (opener, mut streams, run) = mux::start(tls, yamux::Mode::Server);
    let session = async {
        let first = async {
            let mut stream = streams.recv().await.ok_or("closed".to_owned())?;
            match wire::read::<Open>(&mut stream).await.map(|o| o.kind) {
                Ok(Some(Kind::Start(start))) => Ok((stream, start.media_ports)),
                Ok(_) => Err("the phone did not start a session".to_owned()),
                Err(e) => Err(e.to_string()),
            }
        };
        let (mut stream, media) = timeout(SETUP, first)
            .await
            .map_err(|_| "the phone did not start a session".to_owned())??;
        let registrar = shared.directory.registrar();
        let ports = Ports::open(registrar.address, media)
            .await
            .map_err(|e| format!("cannot open ports on {}: {e}", registrar.address))?;
        let hello = proto::Session {
            address: wire::address_bytes(registrar.address),
            sip_port: ports.sip.1.into(),
            sips_port: ports.sips.1.into(),
            media_ports: ports.media.iter().map(|p| u32::from(*p)).collect(),
            server: registrar.uri,
        };
        wire::write(&mut stream, &hello)
            .await
            .map_err(|e| e.to_string())?;
        Err::<std::convert::Infallible, _>(
            relay(registrar.address, ports, stream, &opener, &mut streams).await,
        )
    };
    tokio::select! {
        why = run => why,
        Err(why) = session => why,
    }
}

async fn relay(
    own: IpAddr,
    ports: Ports,
    stream: Stream,
    opener: &Opener,
    streams: &mut mpsc::Receiver<Stream>,
) -> String {
    let (mut read, mut write) = tokio::io::split(stream);
    let (tx, mut rx) = mpsc::channel::<Datagram>(QUEUE);
    // Ends with this function.
    let mut tasks = JoinSet::new();
    for (&port, socket) in &ports.udp {
        let sip = port == ports.sip.1;
        tasks.spawn(receive(port, sip, socket.clone(), tx.clone()));
    }
    let from_phone = async {
        loop {
            let d = match timeout(SILENCE, wire::read::<Datagram>(&mut read)).await {
                Ok(Ok(d)) => d,
                Ok(Err(e)) => return e.to_string(),
                Err(_) => return "the phone went silent".to_owned(),
            };
            if d.port == 0 {
                let _ = tx.try_send(d);
                continue;
            }
            let socket = u16::try_from(d.port).ok().and_then(|p| ports.udp.get(&p));
            let peer = wire::socket_address(&d.peer_address, d.peer_port);
            if let (Some(socket), Some(peer)) = (socket, peer)
                && reachable(peer.ip(), own)
            {
                let _ = socket.send_to(&d.payload, peer).await;
            }
        }
    };
    let to_phone = async {
        while let Some(d) = rx.recv().await {
            if let Err(e) = wire::write(&mut write, &d).await {
                return e.to_string();
            }
        }
        "closed".to_owned()
    };
    let from_network = async {
        let mut calls = JoinSet::new();
        loop {
            let (accepted, port) = tokio::select! {
                a = ports.sip.0.accept() => (a, ports.sip.1),
                a = ports.sips.0.accept() => (a, ports.sips.1),
            };
            match accepted {
                Ok((tcp, peer)) => {
                    calls.spawn(accepted_from(opener.clone(), tcp, peer, port));
                }
                Err(_) => sleep(Duration::from_millis(200)).await,
            }
            while calls.try_join_next().is_some() {}
        }
    };
    let requests = async {
        let mut open = JoinSet::new();
        while let Some(stream) = streams.recv().await {
            open.spawn(request(own, stream));
            while open.try_join_next().is_some() {}
        }
        "closed".to_owned()
    };
    tokio::select! {
        why = from_phone => why,
        why = to_phone => why,
        why = requests => why,
        () = from_network => unreachable!("accepting does not end"),
    }
}

async fn receive(port: u16, sip: bool, socket: Arc<UdpSocket>, tx: mpsc::Sender<Datagram>) {
    let mut buf = vec![0; if sip { 65_535 } else { 2_048 }];
    loop {
        // An error is an ICMP answer to something sent earlier.
        let Ok((n, peer)) = socket.recv_from(&mut buf).await else {
            continue;
        };
        let d = Datagram {
            port: port.into(),
            peer_address: wire::address_bytes(peer.ip()),
            peer_port: peer.port().into(),
            payload: buf[..n].to_vec(),
        };
        if sip {
            if tx.send(d).await.is_err() {
                return;
            }
        } else {
            let _ = tx.try_send(d);
        }
    }
}

async fn accepted_from(opener: Opener, mut tcp: TcpStream, peer: SocketAddr, port: u16) {
    let Ok(mut stream) = opener.open().await else {
        return;
    };
    let open = Open {
        kind: Some(Kind::Accepted(Box::new(proto::Accepted {
            port: port.into(),
            peer_address: wire::address_bytes(peer.ip()),
            peer_port: peer.port().into(),
        }))),
    };
    if wire::write(&mut stream, &open).await.is_ok() {
        let _ = tokio::io::copy_bidirectional(&mut tcp, &mut stream).await;
    }
}

async fn lookup(host: &str, port: u16, own: IpAddr) -> Vec<SocketAddr> {
    match timeout(SETUP, tokio::net::lookup_host((host, port))).await {
        Ok(Ok(found)) => found.filter(|a| reachable(a.ip(), own)).collect(),
        _ => Vec::new(),
    }
}

async fn request(own: IpAddr, mut stream: Stream) -> io::Result<()> {
    let open = timeout(SETUP, wire::read::<Open>(&mut stream)).await??;
    match open.kind {
        Some(Kind::Resolve(r)) => {
            let addresses = lookup(&r.host, 0, own).await;
            let resolved = proto::Resolved {
                addresses: addresses
                    .iter()
                    .map(|a| wire::address_bytes(a.ip()))
                    .collect(),
            };
            wire::write(&mut stream, &resolved).await?;
            // The phone closes the stream.
            let _ = tokio::io::AsyncReadExt::read_u8(&mut stream).await;
        }
        Some(Kind::Connect(c)) => {
            let addresses = lookup(&c.host, c.port as u16, own).await;
            let tcp = if addresses.is_empty() {
                Err(format!("{} has no address to connect to", c.host))
            } else {
                match timeout(SETUP, TcpStream::connect(&addresses[..])).await {
                    Ok(Ok(tcp)) => Ok(tcp),
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(_) => Err("timed out".to_owned()),
                }
            };
            let connected = proto::Connected {
                error: tcp.as_ref().err().cloned().unwrap_or_default(),
            };
            wire::write(&mut stream, &connected).await?;
            if let Ok(mut tcp) = tcp {
                let _ = tcp.set_nodelay(true);
                tokio::io::copy_bidirectional(&mut tcp, &mut stream).await?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phone_reaches_the_network_but_not_this_hosts_loopback() {
        let lan: IpAddr = "192.0.2.10".parse().unwrap();
        let ok = |ip: &str, own| reachable(ip.parse().unwrap(), own);
        assert!(ok("192.0.2.10", lan));
        assert!(ok("198.51.100.7", lan));
        for ip in [
            "127.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "0.0.0.0",
            "169.254.169.254",
            "224.0.0.251",
            "255.255.255.255",
        ] {
            assert!(!ok(ip, lan), "{ip}");
        }
        assert!(ok("127.0.0.1", "127.0.0.1".parse().unwrap()));
    }
}
