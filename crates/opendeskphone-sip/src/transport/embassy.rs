//! The user agent's network over `opendeskphone_platform::Net`, for
//! embassy executors.
//!
//! rsipstack runs part of its work in tasks of its own and wants `Send`
//! sockets, streams, and resolvers; the platform's are not `Send`.  So the
//! seams here only pass messages over channels, and [`Network::run`] does
//! the I/O on the platform.  The platform's network is IPv4 only.
//!
//! The stack adopts a stream only by dialing it through its connector
//! seam, so an accepted connection joins the stack as a dial to the peer
//! that the connector answers with the accepted stream.

use super::{Job, Transports};
use crate::config::{TlsConfig, UaConfig};
use crate::{Resolver, Transport, Ua};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::future::Future;
use core::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::Poll;
use embassy_futures::select::{Either, Either3, select, select3};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::{CriticalSectionRawMutex, RawMutex};
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer, with_timeout};
use opendeskphone_platform::{Net, NetError, TcpStream, UdpSocket};
pub use opendeskphone_platform::{NoTls, TlsAcceptor, TlsConnector};
pub use rsipstack::platform::embassy_impl::SpawnFn;
use rsipstack::platform::tls::{TlsClientConfig, TlsConnector as StackConnector, TlsStream};
use rsipstack::transaction::endpoint::EndpointInnerRef;
use rsipstack::transport::channel::ChannelConnection;
use rsipstack::transport::{PlatformTlsConnection, SipAddr, SipConnection};

type M = CriticalSectionRawMutex;
type Reply<T> = Arc<Signal<M, T>>;

/// Datagrams and stream chunks are at most this long.
const MTU: usize = 2048;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
/// Accepted connections open at once, over TCP and TLS together.
const MAX_INBOUND: usize = 8;

fn stack_error(e: impl core::fmt::Debug) -> rsipstack::Error {
    rsipstack::Error::Error(format!("{e:?}"))
}

fn v4(addr: SocketAddr) -> Option<SocketAddrV4> {
    match addr {
        SocketAddr::V4(a) => Some(a),
        SocketAddr::V6(a) => a
            .ip()
            .to_ipv4_mapped()
            .map(|ip| SocketAddrV4::new(ip, a.port())),
    }
}

struct Dial {
    tls: bool,
    server_name: String,
    to: SocketAddrV4,
    reply: Reply<Result<Arc<Pipe>, NetError>>,
}

enum Out {
    Data(Vec<u8>),
    Close,
}

/// One stream's two directions.  An empty chunk toward the stack is the
/// end of the stream.
struct Pipe {
    rx: Channel<M, Vec<u8>, 4>,
    tx: Channel<M, Out, 4>,
    local: SocketAddr,
}

/// The channels between the seams and the platform.
struct Hub {
    /// SIP over UDP is on.
    udp: Arc<AtomicBool>,
    udp_in: Channel<M, (Vec<u8>, SocketAddr), 8>,
    udp_out: Channel<M, (Vec<u8>, SocketAddr), 8>,
    dial: Channel<M, Dial, 4>,
    resolve: Channel<M, (String, Reply<Result<Ipv4Addr, NetError>>), 4>,
    /// Listeners to start: TLS or TCP, and the port.
    listen: Channel<M, (bool, u16), 2>,
    /// Accepted streams, TLS or TCP, by peer, until the stack adopts them.
    accepted: Mutex<M, RefCell<Vec<(bool, SocketAddr, Arc<Pipe>)>>>,
}

impl Hub {
    fn take_accepted(&self, tls: bool, from: SocketAddr) -> Option<Arc<Pipe>> {
        self.accepted.lock(|a| {
            let mut a = a.borrow_mut();
            let i = a.iter().position(|(t, f, _)| (*t, *f) == (tls, from))?;
            Some(a.swap_remove(i).2)
        })
    }

    // rsipstack's error type, which its seams return.
    #[allow(clippy::result_large_err)]
    async fn dial(
        &self,
        tls: bool,
        server_name: &str,
        to: SocketAddr,
    ) -> rsipstack::Result<Box<dyn TlsStream>> {
        let to = v4(to).ok_or_else(|| stack_error("IPv6 is not supported"))?;
        let reply = Arc::new(Signal::new());
        self.dial
            .send(Dial {
                tls,
                server_name: server_name.to_string(),
                to,
                reply: reply.clone(),
            })
            .await;
        let pipe = reply.wait().await.map_err(stack_error)?;
        Ok(Box::new(PipeStream(pipe)))
    }
}

/// The UDP socket rsipstack sees.
struct HubUdp {
    hub: Arc<Hub>,
    local: SocketAddr,
}

#[async_trait::async_trait]
impl rsipstack::platform::net::UdpSocket for HubUdp {
    async fn recv_from(&self, buf: &mut [u8]) -> rsipstack::Result<(usize, SocketAddr)> {
        let (data, from) = self.hub.udp_in.receive().await;
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        Ok((n, from))
    }

    async fn send_to(&self, buf: &[u8], addr: SocketAddr) -> rsipstack::Result<usize> {
        self.hub.udp_out.send((buf.to_vec(), addr)).await;
        Ok(buf.len())
    }

    fn local_addr(&self) -> rsipstack::Result<SocketAddr> {
        Ok(self.local)
    }
}

/// Dials TCP (`tls == false`) or TLS for rsipstack.
struct HubConnector {
    hub: Arc<Hub>,
    tls: bool,
}

#[async_trait::async_trait]
impl StackConnector for HubConnector {
    async fn connect(
        &self,
        config: &TlsClientConfig,
        addr: SocketAddr,
    ) -> rsipstack::Result<Box<dyn TlsStream>> {
        if let Some(pipe) = self.hub.take_accepted(self.tls, addr) {
            return Ok(Box::new(PipeStream(pipe)));
        }
        self.hub.dial(self.tls, &config.server_name, addr).await
    }
}

struct PipeStream(Arc<Pipe>);

#[async_trait::async_trait]
impl TlsStream for PipeStream {
    async fn recv(&self) -> rsipstack::Result<Vec<u8>> {
        Ok(self.0.rx.receive().await)
    }

    async fn send_all(&self, data: Vec<u8>) -> rsipstack::Result<()> {
        self.0.tx.send(Out::Data(data)).await;
        Ok(())
    }

    async fn shutdown(&self) -> rsipstack::Result<()> {
        self.0.tx.send(Out::Close).await;
        Ok(())
    }

    fn local_addr(&self) -> rsipstack::Result<SocketAddr> {
        Ok(self.0.local)
    }
}

/// Resolves host names (A records) through `Net::resolve`.
struct HubResolver(Arc<Hub>);

#[async_trait::async_trait]
impl Resolver for HubResolver {
    async fn resolve(&self, host: &str, port: u16, _: Transport) -> Result<SocketAddr, String> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(SocketAddr::new(ip, port));
        }
        let reply = Arc::new(Signal::new());
        self.0.resolve.send((host.to_string(), reply.clone())).await;
        let ip = reply
            .wait()
            .await
            .map_err(|e| format!("cannot resolve {host}: {e:?}"))?;
        Ok(SocketAddr::new(IpAddr::V4(ip), port))
    }
}

struct HubTransports(Arc<Hub>);

/// A listener entry that only carries our TCP address: the stack's Via
/// for requests over TCP names it.
async fn tcp_entry(addr: SocketAddr) -> Result<SipConnection, String> {
    let (_, rx) = rsipstack::platform::mpsc::unbounded_channel();
    let (tx, _) = rsipstack::platform::mpsc::unbounded_channel();
    let addr = SipAddr {
        r#type: Some(rsipstack::sip::Transport::Tcp),
        addr: addr.into(),
    };
    ChannelConnection::create_connection(rx, tx, addr, None)
        .await
        .map(SipConnection::Channel)
        .map_err(|e| e.to_string())
}

#[async_trait::async_trait]
impl Transports for HubTransports {
    fn configure(&self, cfg: &UaConfig) {
        self.0.udp.store(cfg.udp, Ordering::Relaxed);
    }

    async fn readdress(
        &self,
        inner: &EndpointInnerRef,
        ip: IpAddr,
        udp_port: u16,
        tcp_port: Option<u16>,
    ) -> Result<(), String> {
        let layer = &inner.transport_layer;
        // The stack keeps receiving through the entry it started with.
        for addr in layer.get_listen_addrs() {
            layer.del_transport(&addr);
        }
        let local = SocketAddr::new(ip, udp_port);
        let socket = Arc::new(HubUdp {
            hub: self.0.clone(),
            local,
        });
        let udp = super::udp_transport(socket, self.0.udp.clone(), local).await?;
        layer.add_transport(udp.into());
        if let Some(port) = tcp_port {
            layer.add_transport(tcp_entry(SocketAddr::new(ip, port)).await?);
        }
        Ok(())
    }

    /// The certificate is the [`TlsAcceptor`]'s, not `TlsConfig`'s.
    fn listen(
        &self,
        inner: &EndpointInnerRef,
        t: Transport,
        bind: SocketAddr,
        external: SocketAddr,
        _: &TlsConfig,
    ) -> Option<Job> {
        let tls = match t {
            Transport::Tcp => false,
            Transport::Tls => true,
            Transport::Udp => return None,
        };
        let (hub, inner) = (self.0.clone(), inner.clone());
        Some(Box::pin(async move {
            if !tls {
                match tcp_entry(external).await {
                    Ok(entry) => inner.transport_layer.add_transport(entry),
                    Err(e) => log::error!("sip: TCP listener: {e}"),
                }
            }
            hub.listen.send((tls, bind.port())).await;
        }))
    }

    async fn dial(&self, _: SocketAddr) -> Option<SipConnection> {
        None
    }
}

/// A user agent's network: UDP on one port, TCP and TLS in and out, and
/// name resolution, all through `net`, `tls`, and `accept_tls`.
pub struct Network<N: Net, T: TlsConnector, A: TlsAcceptor<N::Tcp> = NoTls> {
    net: N,
    tls: T,
    accept_tls: A,
    hub: Arc<Hub>,
    port: u16,
    /// Our address and SIP port, which the streams' Via headers carry.
    local: Cell<SocketAddrV4>,
    /// Accepted connections open.
    inbound: Cell<usize>,
}

impl<N: Net, T: TlsConnector> Network<N, T> {
    /// SIP on UDP `port`.  `fill_random` must be a CSPRNG; it makes tags,
    /// branches, Call-IDs, and SRTP keys.  rsipstack keeps `spawn`,
    /// `fill_random`, and the connectors in globals, so a program has one
    /// `Network`.
    pub fn new(net: N, tls: T, port: u16, spawn: SpawnFn, fill_random: fn(&mut [u8])) -> Self {
        rsipstack::platform::set_spawn_fn(spawn);
        rsipstack::platform::rng::set_fill_fn(fill_random);
        let hub = Arc::new(Hub {
            udp: Arc::new(AtomicBool::new(true)),
            udp_in: Channel::new(),
            udp_out: Channel::new(),
            dial: Channel::new(),
            resolve: Channel::new(),
            listen: Channel::new(),
            accepted: Mutex::new(RefCell::new(Vec::new())),
        });
        rsipstack::platform::tls::set_client_connector(Arc::new(HubConnector {
            hub: hub.clone(),
            tls: true,
        }));
        rsipstack::platform::tls::set_tcp_connector(Arc::new(HubConnector {
            hub: hub.clone(),
            tls: false,
        }));
        Network {
            net,
            tls,
            accept_tls: NoTls,
            hub,
            port,
            local: Cell::new(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)),
            inbound: Cell::new(0),
        }
    }

    /// Accepts SIP over TLS through `accept_tls`; without it, every TLS
    /// connection that arrives fails.
    pub fn accept_tls<A: TlsAcceptor<N::Tcp>>(self, accept_tls: A) -> Network<N, T, A> {
        Network {
            net: self.net,
            tls: self.tls,
            accept_tls,
            hub: self.hub,
            port: self.port,
            local: self.local,
            inbound: self.inbound,
        }
    }
}

impl<N: Net, T: TlsConnector, A: TlsAcceptor<N::Tcp>> Network<N, T, A> {
    /// For [`Ua::new`].
    pub fn transports(&self) -> Arc<dyn Transports> {
        Arc::new(HubTransports(self.hub.clone()))
    }

    /// For [`Ua::new`].
    pub fn resolver(&self) -> Arc<dyn Resolver> {
        Arc::new(HubResolver(self.hub.clone()))
    }

    /// Serves the stack and runs `ua` on the network, at the network's
    /// address as it changes.  Call once.
    pub async fn run<R: RawMutex>(&self, ua: &Ua<R>) -> ! {
        let udp = loop {
            match self.net.udp_bind(self.port) {
                Ok(u) => break u,
                Err(e) => {
                    log::error!("sip: cannot bind port {}: {e:?}", self.port);
                    Timer::after_secs(5).await;
                }
            }
        };
        // The stack serves the listeners it has when it starts, so the
        // first one is made before.
        let first = self.net.config().await.address;
        self.local.set(SocketAddrV4::new(first, self.port));
        let inner = ua.endpoint().inner.clone();
        let transports = HubTransports(self.hub.clone());
        if let Err(e) = transports
            .readdress(&inner, first.into(), self.port, None)
            .await
        {
            log::error!("sip: {e}");
        }
        ua.set_address(first.into()).await;
        let serve = async {
            let _ = inner.serve().await;
            log::error!("sip: the stack stopped");
            core::future::pending().await
        };
        match select3(
            select(self.pumps(&udp, &inner), serve),
            self.follow_address(ua),
            ua.run(),
        )
        .await
        {
            Either3::First(Either::First(n) | Either::Second(n)) => n,
            Either3::Second(n) | Either3::Third(n) => n,
        }
    }

    async fn follow_address<R: RawMutex>(&self, ua: &Ua<R>) -> ! {
        loop {
            let ip = self.net.config().await.address;
            if ip != *self.local.get().ip() {
                log::info!("sip: the address is now {ip}");
                self.local.set(SocketAddrV4::new(ip, self.port));
                ua.set_address(ip.into()).await;
            } else {
                // `config` may resolve at once when nothing changed.
                Timer::after_secs(1).await;
            }
        }
    }

    async fn pumps(&self, udp: &N::Udp, inner: &EndpointInnerRef) -> ! {
        let udp_in = async {
            let mut buf = [0u8; MTU];
            loop {
                match udp.recv_from(&mut buf).await {
                    Ok((n, from)) => {
                        self.hub
                            .udp_in
                            .send((buf[..n].to_vec(), SocketAddr::V4(from)))
                            .await
                    }
                    Err(e) => log::warn!("sip: UDP receive: {e:?}"),
                }
            }
        };
        let udp_out = async {
            loop {
                let (data, to) = self.hub.udp_out.receive().await;
                let Some(to) = v4(to) else { continue };
                if let Err(e) = udp.send_to(&data, to).await {
                    log::debug!("sip: UDP send to {to}: {e:?}");
                }
            }
        };
        let resolve = async {
            loop {
                let (name, reply) = self.hub.resolve.receive().await;
                let r = with_timeout(RESOLVE_TIMEOUT, self.net.resolve(&name))
                    .await
                    .unwrap_or(Err(NetError::Timeout));
                reply.signal(r);
            }
        };
        match select3(udp_in, udp_out, select(resolve, self.streams(inner))).await {
            Either3::First(n) | Either3::Second(n) => n,
            Either3::Third(Either::First(n) | Either::Second(n)) => n,
        }
    }

    /// Accepts on the listeners and carries every stream, polled with
    /// this task's waker, which embassy-time's timer queue needs.
    async fn streams(&self, inner: &EndpointInnerRef) -> ! {
        type Accept<'a, S> = Pin<Box<dyn Future<Output = Result<S, NetError>> + 'a>>;
        let mut live: Vec<Pin<Box<dyn Future<Output = ()> + '_>>> = Vec::new();
        let mut listeners: Vec<(bool, u16, Accept<'_, N::Tcp>)> = Vec::new();
        core::future::poll_fn(|cx| {
            while let Poll::Ready(dial) = self.hub.dial.poll_receive(cx) {
                live.push(Box::pin(self.stream(dial)));
            }
            while let Poll::Ready((tls, port)) = self.hub.listen.poll_receive(cx) {
                if !listeners.iter().any(|l| (l.0, l.1) == (tls, port)) {
                    log::info!("sip: accepting {} on port {port}", tls_or_tcp(tls));
                    listeners.push((tls, port, Box::pin(self.accept(port))));
                }
            }
            for (tls, port, accept) in &mut listeners {
                while let Poll::Ready(r) = accept.as_mut().poll(cx) {
                    *accept = Box::pin(self.accept(*port));
                    if let Ok(tcp) = r {
                        live.push(Box::pin(self.inbound(*tls, *port, tcp, inner)));
                    }
                }
            }
            live.retain_mut(|f| f.as_mut().poll(cx).is_pending());
            Poll::Pending
        })
        .await
    }

    /// The next connection on `port`, once there is room for one; it
    /// counts as open until [`Network::inbound`] is done with it.
    async fn accept(&self, port: u16) -> Result<N::Tcp, NetError> {
        while self.inbound.get() >= MAX_INBOUND {
            Timer::after_secs(1).await;
        }
        let r = self.net.tcp_accept(port).await;
        match &r {
            Ok(_) => self.inbound.set(self.inbound.get() + 1),
            Err(e) => {
                log::warn!("sip: accepting on port {port}: {e:?}");
                Timer::after_secs(1).await;
            }
        }
        r
    }

    /// Hands an accepted connection to the stack, then carries it until
    /// either side ends it.
    async fn inbound(&self, tls: bool, port: u16, tcp: N::Tcp, inner: &EndpointInnerRef) {
        let _open = Open(&self.inbound);
        let Some(from) = tcp.remote_addr() else {
            return;
        };
        let stream = if tls {
            match with_timeout(HANDSHAKE_TIMEOUT, self.accept_tls.accept(tcp)).await {
                Ok(Ok(s)) => Either::Second(s),
                Ok(Err(e)) => return log::debug!("sip: TLS handshake from {from}: {e:?}"),
                Err(_) => return log::debug!("sip: TLS handshake from {from} timed out"),
            }
        } else {
            Either::First(tcp)
        };
        let pipe = Arc::new(Pipe {
            rx: Channel::new(),
            tx: Channel::new(),
            local: SocketAddr::V4(SocketAddrV4::new(*self.local.get().ip(), port)),
        });
        let from = SocketAddr::V4(from);
        self.hub
            .accepted
            .lock(|a| a.borrow_mut().push((tls, from, pipe.clone())));
        let target = SipAddr {
            r#type: Some(if tls {
                rsipstack::sip::Transport::Tls
            } else {
                rsipstack::sip::Transport::Tcp
            }),
            addr: from.into(),
        };
        // The stack cancels the token when the connection closes.
        let token = Some(rsipstack::platform::CancellationToken::new());
        let conn = if tls {
            PlatformTlsConnection::connect(&target, None, token).await
        } else {
            PlatformTlsConnection::connect_tcp(&target, token).await
        };
        match conn {
            Ok(c) => inner
                .transport_layer
                .add_connection(SipConnection::TlsPlatform(c)),
            Err(e) => {
                self.hub.take_accepted(tls, from);
                return log::warn!("sip: cannot take the connection from {from}: {e}");
            }
        }
        match stream {
            Either::First(s) => carry(s, &pipe).await,
            Either::Second(s) => carry(s, &pipe).await,
        }
    }

    /// Dials, then carries one stream until either side ends it.
    async fn stream(&self, dial: Dial) {
        let r = if dial.tls {
            match with_timeout(
                CONNECT_TIMEOUT,
                self.tls.connect(&dial.server_name, dial.to),
            )
            .await
            {
                Ok(Ok(s)) => Ok(Either::Second(s)),
                Ok(Err(e)) => Err(e),
                Err(_) => Err(NetError::Timeout),
            }
        } else {
            match with_timeout(CONNECT_TIMEOUT, self.net.tcp_connect(dial.to)).await {
                Ok(Ok(s)) => Ok(Either::First(s)),
                Ok(Err(e)) => Err(e),
                Err(_) => Err(NetError::Timeout),
            }
        };
        let stream = match r {
            Ok(s) => s,
            Err(e) => {
                log::warn!("sip: cannot connect to {}: {e:?}", dial.to);
                dial.reply.signal(Err(e));
                return;
            }
        };
        let pipe = Arc::new(Pipe {
            rx: Channel::new(),
            tx: Channel::new(),
            local: SocketAddr::V4(self.local.get()),
        });
        dial.reply.signal(Ok(pipe.clone()));
        match stream {
            Either::First(s) => carry(s, &pipe).await,
            Either::Second(s) => carry(s, &pipe).await,
        }
    }
}

fn tls_or_tcp(tls: bool) -> &'static str {
    if tls { "TLS" } else { "TCP" }
}

/// Counts an accepted connection as closed when dropped.
struct Open<'a>(&'a Cell<usize>);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

/// Moves bytes between `stream` and `pipe`.  `TcpStream::read` must be
/// cancel-safe: a read is dropped whenever there is something to write.
async fn carry<S: TcpStream>(mut stream: S, pipe: &Pipe) {
    let mut buf = [0u8; MTU];
    loop {
        match select(stream.read(&mut buf), pipe.tx.receive()).await {
            Either::First(Ok(0)) | Either::First(Err(_)) => break,
            Either::First(Ok(n)) => pipe.rx.send(buf[..n].to_vec()).await,
            Either::Second(Out::Data(data)) => {
                if stream.write_all(&data).await.is_err() {
                    break;
                }
            }
            Either::Second(Out::Close) => {
                stream.close().await;
                return;
            }
        }
    }
    stream.close().await;
    pipe.rx.send(Vec::new()).await;
}
