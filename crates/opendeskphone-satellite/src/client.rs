//! The phone's end of the tunnel.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, Weak};

use rustls::client::Resumption;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::sign::SingleCertAndKey;
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{interval, timeout};

use crate::mux::{self, Opener, Stream};
use crate::proto::__buffa::oneof::open::Kind;
use crate::proto::{self, Datagram, Open};
use crate::{BoxIo, Credentials, SETUP, SILENCE, Url, pq, wire, ws};

/// How often a side that hears nothing else is sent a keepalive, below the
/// 60 seconds after which common proxies close an idle connection.
const KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(15);

/// Datagrams that wait in one direction; media beyond them is dropped.
const QUEUE: usize = 64;

/// Accepts one certificate only.
#[derive(Debug)]
struct Pinned(CertificateDer<'static>);

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if *certificate == self.0 {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::CertificateError::ApplicationVerificationFailure.into())
        }
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.3 only".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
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

/// A TCP connection that arrived at one of the phone's lent ports.
pub struct Incoming {
    /// At [`Tunnel::sips_port`], so TLS; else at [`Tunnel::sip_port`].
    pub tls: bool,
    pub peer: SocketAddr,
    pub io: BoxIo,
}

/// The sockets that stand in for the other ends of calls' media, by the
/// phone's lent port.
type Routes = Arc<Mutex<HashMap<u16, Arc<UdpSocket>>>>;

/// An open tunnel.  It closes when dropped.
pub struct Tunnel {
    address: IpAddr,
    sip_port: u16,
    sips_port: u16,
    server: String,
    opener: Opener,
    out: mpsc::Sender<Datagram>,
    sip: AsyncMutex<mpsc::Receiver<(Vec<u8>, SocketAddr)>>,
    incoming: AsyncMutex<mpsc::Receiver<Incoming>>,
    free: Mutex<Vec<u16>>,
    routes: Routes,
    runtime: tokio::runtime::Handle,
    closed: watch::Receiver<Option<String>>,
    task: tokio::task::AbortHandle,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Opens a tunnel to `url`.  `dial` makes a connection to the URL's host, and
/// `tls` is how the web server there is checked.  Asks for `media_ports`
/// pairs of media ports.
pub async fn connect<F: Future<Output = std::io::Result<TcpStream>>>(
    dial: impl FnOnce() -> F,
    url: &Url,
    tls: Arc<ClientConfig>,
    credentials: &Credentials,
    media_ports: u32,
) -> Result<Tunnel, String> {
    let mut tls = (*tls).clone();
    // Common proxies take WebSockets over HTTP/1.1 only.
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    let tls = tokio_rustls::TlsConnector::from(Arc::new(tls));
    let at = |e| format!("connecting to {}: {e}", url.host());
    let name = ServerName::try_from(url.host().to_owned()).map_err(|e| e.to_string())?;
    let asked = async {
        let tcp = dial().await?;
        crate::tune(&tcp);
        ws::request(tls.connect(name, tcp).await?, url).await
    };
    let outer = timeout(SETUP, asked)
        .await
        .map_err(|_| at(std::io::ErrorKind::TimedOut.into()))?
        .map_err(at)?
        .map_err(|status| {
            format!(
                "{} refused the tunnel with HTTP status {status}",
                url.host()
            )
        })?;
    timeout(SETUP, open(outer, credentials, media_ports))
        .await
        .map_err(|_| "timed out".to_owned())?
}

async fn open(outer: BoxIo, credentials: &Credentials, media_ports: u32) -> Result<Tunnel, String> {
    let mut config = ClientConfig::builder_with_provider(Arc::new(pq::only()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned(credentials.server.clone())))
        .with_client_cert_resolver(Arc::new(SingleCertAndKey::from(
            credentials.certified.clone(),
        )));
    config.resumption = Resumption::disabled();
    config.enable_sni = false;
    let inner = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("open-dpma").expect("a name"), outer)
        .await
        .map_err(|e| format!("the handshake with Open DPMA failed: {e}"))?;

    let (opener, streams, run) = mux::start(inner, yamux::Mode::Client);
    let mut run = Box::pin(run);
    let begin = async {
        let mut stream = opener.open().await?;
        let start = Open {
            kind: Some(Kind::Start(Box::new(proto::Start { media_ports }))),
        };
        let refused = |e| format!("Open DPMA did not accept the phone: {e}");
        wire::write(&mut stream, &start).await.map_err(refused)?;
        let session: proto::Session = wire::read(&mut stream).await.map_err(refused)?;
        Ok::<_, String>((stream, session))
    };
    let (stream, session) = tokio::select! {
        why = &mut run => return Err(format!("Open DPMA did not accept the phone: {why}")),
        begun = begin => begun?,
    };
    let port = |p: u32| u16::try_from(p).ok().filter(|p| *p != 0);
    let (Some(address), Some(sip_port), Some(sips_port)) = (
        wire::address(&session.address),
        port(session.sip_port),
        port(session.sips_port),
    ) else {
        return Err("Open DPMA's answer makes no sense".into());
    };

    let (out, to_server) = mpsc::channel(QUEUE);
    let (sip_tx, sip) = mpsc::channel(QUEUE);
    let (incoming_tx, incoming) = mpsc::channel(8);
    let (closed_tx, closed) = watch::channel(None);
    let routes = Routes::default();
    let served = serve(
        stream,
        streams,
        to_server,
        sip_port,
        sips_port,
        sip_tx,
        incoming_tx,
        routes.clone(),
    );
    let task = tokio::spawn(async move {
        let why = tokio::select! {
            why = run => why,
            why = served => why,
        };
        let _ = closed_tx.send(Some(why));
    });
    Ok(Tunnel {
        address,
        sip_port,
        sips_port,
        server: session.server,
        opener,
        out,
        sip: AsyncMutex::new(sip),
        incoming: AsyncMutex::new(incoming),
        free: Mutex::new(session.media_ports.into_iter().filter_map(port).collect()),
        routes,
        runtime: tokio::runtime::Handle::current(),
        closed,
        task: task.abort_handle(),
    })
}

#[allow(clippy::too_many_arguments)]
async fn serve(
    stream: Stream,
    mut streams: mpsc::Receiver<Stream>,
    mut to_server: mpsc::Receiver<Datagram>,
    sip_port: u16,
    sips_port: u16,
    sip: mpsc::Sender<(Vec<u8>, SocketAddr)>,
    incoming: mpsc::Sender<Incoming>,
    routes: Routes,
) -> String {
    let (mut read, mut write) = tokio::io::split(stream);
    let writes = async {
        let mut keepalive = interval(KEEPALIVE);
        loop {
            let d = tokio::select! {
                d = to_server.recv() => match d {
                    Some(d) => d,
                    None => return "closed".to_owned(),
                },
                _ = keepalive.tick() => Datagram::default(),
            };
            if let Err(e) = wire::write(&mut write, &d).await {
                return e.to_string();
            }
        }
    };
    let reads = async {
        loop {
            let d = match timeout(SILENCE, wire::read::<Datagram>(&mut read)).await {
                Ok(Ok(d)) => d,
                Ok(Err(e)) => return e.to_string(),
                Err(_) => return "the server went silent".to_owned(),
            };
            if d.port == u32::from(sip_port) {
                if let Some(peer) = wire::socket_address(&d.peer_address, d.peer_port) {
                    let _ = sip.send((d.payload, peer)).await;
                }
            } else if let Some(socket) = routes.lock().unwrap().get(&(d.port as u16)) {
                let _ = socket.try_send(&d.payload);
            }
        }
    };
    let accepts = async {
        let mut opening = JoinSet::new();
        while let Some(mut stream) = streams.recv().await {
            let incoming = incoming.clone();
            opening.spawn(async move {
                let open = timeout(SETUP, wire::read::<Open>(&mut stream)).await;
                if let Ok(Ok(Open {
                    kind: Some(Kind::Accepted(a)),
                })) = open
                    && let Some(peer) = wire::socket_address(&a.peer_address, a.peer_port)
                {
                    let _ = incoming.try_send(Incoming {
                        tls: a.port == u32::from(sips_port),
                        peer,
                        io: Box::new(stream),
                    });
                }
            });
            while opening.try_join_next().is_some() {}
        }
        "closed".to_owned()
    };
    tokio::select! {
        why = writes => why,
        why = reads => why,
        why = accepts => why,
    }
}

impl Tunnel {
    /// The phone's address at the server's network.
    pub fn address(&self) -> IpAddr {
        self.address
    }

    /// The phone's port for SIP over UDP and TCP.
    pub fn sip_port(&self) -> u16 {
        self.sip_port
    }

    /// The phone's port for SIP over TLS.
    pub fn sips_port(&self) -> u16 {
        self.sips_port
    }

    /// The DPMA server, as a SIP URI.
    pub fn server(&self) -> &str {
        &self.server
    }

    /// Waits for the tunnel to close; returns why.
    pub async fn closed(&self) -> String {
        let mut closed = self.closed.clone();
        match closed.wait_for(Option::is_some).await {
            Ok(why) => why.clone().unwrap_or_default(),
            Err(_) => "closed".to_owned(),
        }
    }

    /// Sends a datagram from [`Tunnel::sip_port`].
    pub async fn send_sip(&self, payload: &[u8], peer: SocketAddr) -> Result<(), String> {
        self.out
            .send(datagram(self.sip_port, payload, peer))
            .await
            .map_err(|_| "the tunnel is down".to_owned())
    }

    /// The next datagram at [`Tunnel::sip_port`]; `None` when the tunnel
    /// has closed.
    pub async fn recv_sip(&self) -> Option<(Vec<u8>, SocketAddr)> {
        self.sip.lock().await.recv().await
    }

    /// The next TCP connection to the phone; `None` when the tunnel has
    /// closed.
    pub async fn accept(&self) -> Option<Incoming> {
        self.incoming.lock().await.recv().await
    }

    /// The addresses of `host` at the server's network.
    pub async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, String> {
        let kind = Kind::Resolve(Box::new(proto::Resolve {
            host: host.to_owned(),
        }));
        let (_, resolved): (_, proto::Resolved) = self.ask(kind).await?;
        Ok(resolved
            .addresses
            .iter()
            .filter_map(|a| wire::address(a))
            .collect())
    }

    /// A TCP connection from the server's network to `host`.
    pub async fn connect(&self, host: &str, port: u16) -> Result<BoxIo, String> {
        let kind = Kind::Connect(Box::new(proto::Connect {
            host: host.to_owned(),
            port: port.into(),
        }));
        let (stream, connected): (_, proto::Connected) = self.ask(kind).await?;
        if connected.error.is_empty() {
            Ok(Box::new(stream))
        } else {
            Err(connected.error)
        }
    }

    async fn ask<M: buffa::Message + Default>(&self, kind: Kind) -> Result<(Stream, M), String> {
        let asked = async {
            let mut stream = self.opener.open().await?;
            let down = |e| format!("the tunnel is down: {e}");
            wire::write(&mut stream, &Open { kind: Some(kind) })
                .await
                .map_err(down)?;
            let answer = wire::read(&mut stream).await.map_err(down)?;
            Ok((stream, answer))
        };
        timeout(2 * SETUP, asked)
            .await
            .map_err(|_| "timed out".to_owned())?
    }

    /// Carries the media of a call whose sockets are on this device's
    /// loopback interface: RTP on `local`, and RTCP on the port after it.
    pub fn media(self: &Arc<Self>, local: u16) -> Result<Media, String> {
        let port = self
            .free
            .lock()
            .unwrap()
            .pop()
            .ok_or("all of the tunnel's media ports are in use")?;
        let mut media = Media {
            port,
            stand_ins: [SocketAddr::from((Ipv4Addr::LOCALHOST, 0)); 2],
            peers: Default::default(),
            tunnel: Arc::downgrade(self),
            tasks: Vec::new(),
        };
        for i in 0..2 {
            let socket = self.stand_in(local + i).map_err(|e| e.to_string())?;
            media.stand_ins[usize::from(i)] = socket.local_addr().map_err(|e| e.to_string())?;
            let peer = media.peers[usize::from(i)].clone();
            self.routes.lock().unwrap().insert(port + i, socket.clone());
            let out = self.out.clone();
            let task = self.runtime.spawn(async move {
                let mut buf = [0; 2048];
                loop {
                    // An error is loopback's answer to something sent
                    // while the call's socket was not open.
                    let Ok(n) = socket.recv(&mut buf).await else {
                        continue;
                    };
                    let peer = *peer.lock().unwrap();
                    if let Some(peer) = peer {
                        let _ = out.try_send(datagram(port + i, &buf[..n], peer));
                    }
                }
            });
            media.tasks.push(task.abort_handle());
        }
        Ok(media)
    }

    fn stand_in(&self, local: u16) -> std::io::Result<Arc<UdpSocket>> {
        let _runtime = self.runtime.enter();
        let socket = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        socket.connect((Ipv4Addr::LOCALHOST, local))?;
        socket.set_nonblocking(true)?;
        Ok(Arc::new(UdpSocket::from_std(socket)?))
    }
}

fn datagram(port: u16, payload: &[u8], peer: SocketAddr) -> Datagram {
    Datagram {
        port: port.into(),
        peer_address: wire::address_bytes(peer.ip()),
        peer_port: peer.port().into(),
        payload: payload.to_vec(),
    }
}

/// A call's media ports in the tunnel, held until dropped.
pub struct Media {
    port: u16,
    stand_ins: [SocketAddr; 2],
    peers: [Arc<Mutex<Option<SocketAddr>>>; 2],
    tunnel: Weak<Tunnel>,
    tasks: Vec<tokio::task::AbortHandle>,
}

impl Media {
    /// The RTP port to give to the other end, at [`Tunnel::address`].
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Sets the other end: RTP at `rtp`, and RTCP at the port after it.
    /// Returns the addresses to use in their place on this device.
    pub fn set_peer(&self, rtp: SocketAddr) -> [SocketAddr; 2] {
        let rtcp = SocketAddr::new(rtp.ip(), rtp.port().wrapping_add(1));
        *self.peers[0].lock().unwrap() = Some(rtp);
        *self.peers[1].lock().unwrap() = Some(rtcp);
        self.stand_ins
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
        if let Some(tunnel) = self.tunnel.upgrade() {
            {
                let mut routes = tunnel.routes.lock().unwrap();
                routes.remove(&self.port);
                routes.remove(&(self.port + 1));
            }
            tunnel.free.lock().unwrap().push(self.port);
        }
    }
}
