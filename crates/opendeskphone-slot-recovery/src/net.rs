//! The web server's network on Linux sockets: its two listening ports, and
//! the address the state store has.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use embassy_time::Timer;
use opendeskphone_platform::{Background, Net, NetConfig, NetError, Service, TcpStream, UdpSocket};
use opendeskphone_state::{Network, Store};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// How long a closing connection may take to send what it has left.
const DRAIN: Duration = Duration::from_secs(2);

pub struct LinuxNet {
    pub store: Store,
    pub https: TcpListener,
    pub http: TcpListener,
}

impl LinuxNet {
    pub async fn bind(store: Store) -> std::io::Result<Self> {
        let any = |port| SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
        Ok(LinuxNet {
            store,
            https: TcpListener::bind(any(443)).await?,
            http: TcpListener::bind(any(80)).await?,
        })
    }
}

pub struct LinuxTcp(tokio::net::TcpStream);

impl TcpStream for LinuxTcp {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, NetError> {
        self.0.read(buf).await.map_err(|_| NetError::Reset)
    }

    async fn write_all(&mut self, data: &[u8]) -> Result<(), NetError> {
        self.0.write_all(data).await.map_err(|_| NetError::Reset)
    }

    /// Reads what the peer still sends after the shutdown, so that the
    /// kernel does not answer unread data with a reset.
    async fn close(&mut self) {
        let _ = self.0.shutdown().await;
        let mut buf = [0; 1024];
        let drain = async { while matches!(self.0.read(&mut buf).await, Ok(n) if n > 0) {} };
        let _ = tokio::time::timeout(DRAIN, drain).await;
    }

    fn remote_addr(&self) -> Option<SocketAddrV4> {
        match self.0.peer_addr() {
            Ok(SocketAddr::V4(a)) => Some(a),
            _ => None,
        }
    }
}

/// The socket type of a network without UDP, which has no values.
pub enum NoUdp {}

impl UdpSocket for NoUdp {
    async fn send_to(&self, _: &[u8], _: SocketAddrV4) -> Result<(), NetError> {
        match *self {}
    }
    async fn recv_from(&self, _: &mut [u8]) -> Result<(usize, SocketAddrV4), NetError> {
        match *self {}
    }
    fn local_addr(&self) -> SocketAddrV4 {
        match *self {}
    }
}

impl Net for LinuxNet {
    type Udp = NoUdp;
    type Tcp = LinuxTcp;

    async fn config(&self) -> NetConfig {
        loop {
            let ipv4 = self.store.read(|n: &Network| n.ipv4.clone());
            if let Some(address) = ipv4.address {
                return NetConfig {
                    address,
                    prefix_len: ipv4.prefix_len,
                    gateway: ipv4.gateway,
                    dns: heapless::Vec::new(),
                    ntp: None,
                    tftp_server_name: None,
                };
            }
            Timer::after_secs(1).await;
        }
    }

    fn link_up(&self) -> bool {
        self.store.read(|n: &Network| n.lan.up)
    }

    fn udp_bind(&self, _: u16) -> Result<NoUdp, NetError> {
        Err(NetError::Refused)
    }

    async fn tcp_connect(&self, _: SocketAddrV4) -> Result<LinuxTcp, NetError> {
        Err(NetError::Refused)
    }

    async fn tcp_accept(&self, port: u16) -> Result<LinuxTcp, NetError> {
        let listener = match port {
            443 => &self.https,
            80 => &self.http,
            _ => return Err(NetError::Refused),
        };
        let (tcp, _) = listener.accept().await.map_err(|_| NetError::Reset)?;
        Ok(LinuxTcp(tcp))
    }

    async fn resolve(&self, _: &str) -> Result<Ipv4Addr, NetError> {
        Err(NetError::NotFound)
    }

    async fn browse(&self, _: &str, _: embassy_time::Duration) -> heapless::Vec<Service, 4> {
        heapless::Vec::new()
    }

    fn unix_time(&self) -> Option<u64> {
        None
    }
}

/// Runs each computation on tokio's blocking threads.
pub struct Threads;

impl Background for Threads {
    async fn run<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R {
        match tokio::task::spawn_blocking(f).await {
            Ok(r) => r,
            Err(e) => std::panic::resume_unwind(e.into_panic()),
        }
    }
}
