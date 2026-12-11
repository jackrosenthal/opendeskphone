//! The interfaces a platform implements for the board-independent crates:
//! the network stack ([`Net`]), TLS connections ([`TlsConnector`],
//! [`TlsAcceptor`]), long computations ([`Background`]), and board services
//! ([`Board`]).
//!
//! Time is `embassy_time` everywhere, flash is the `embedded_storage` NOR
//! traits, and FXS lines are `opendeskphone_fxs::Fxs`, so this crate has
//! no traits for them.

#![no_std]
// Implementations and callers run on one single-threaded executor, so the
// futures need no `Send`.
#![allow(async_fn_in_trait)]

use core::net::{Ipv4Addr, SocketAddrV4};

#[derive(Clone, Debug)]
pub struct NetConfig {
    pub address: Ipv4Addr,
    pub prefix_len: u8,
    pub gateway: Option<Ipv4Addr>,
    pub dns: heapless::Vec<Ipv4Addr, 3>,
    pub ntp: Option<Ipv4Addr>,
    /// DHCP option 66, verbatim.
    pub tftp_server_name: Option<heapless::String<128>>,
}

#[derive(Debug)]
pub enum NetError {
    NoRoute,
    Timeout,
    Refused,
    Reset,
    NoMemory,
    NotFound,
}

pub trait UdpSocket {
    async fn send_to(&self, data: &[u8], to: SocketAddrV4) -> Result<(), NetError>;
    async fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddrV4), NetError>;
    fn local_addr(&self) -> SocketAddrV4;
}

pub trait TcpStream {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, NetError>;
    async fn write_all(&mut self, data: &[u8]) -> Result<(), NetError>;
    async fn close(&mut self);
    /// The peer's address, where the stack tells.
    fn remote_addr(&self) -> Option<SocketAddrV4> {
        None
    }
}

/// Opens TLS client connections.  The server name is for SNI and
/// certificate checks.
pub trait TlsConnector {
    type Stream: TcpStream;
    async fn connect(&self, server_name: &str, to: SocketAddrV4) -> Result<Self::Stream, NetError>;
}

/// Accepts TLS connections over `T` as a server, with the platform's
/// certificate.
pub trait TlsAcceptor<T: TcpStream> {
    type Stream: TcpStream;
    async fn accept(&self, tcp: T) -> Result<Self::Stream, NetError>;
}

/// A [`TlsConnector`] and [`TlsAcceptor`] for platforms without TLS: every
/// connection fails.
pub struct NoTls;

/// The stream type of [`NoTls`], which has no values.
pub enum NoStream {}

impl TcpStream for NoStream {
    async fn read(&mut self, _: &mut [u8]) -> Result<usize, NetError> {
        match *self {}
    }
    async fn write_all(&mut self, _: &[u8]) -> Result<(), NetError> {
        match *self {}
    }
    async fn close(&mut self) {
        match *self {}
    }
}

impl TlsConnector for NoTls {
    type Stream = NoStream;
    async fn connect(&self, _: &str, _: SocketAddrV4) -> Result<NoStream, NetError> {
        Err(NetError::Refused)
    }
}

impl<T: TcpStream> TlsAcceptor<T> for NoTls {
    type Stream = NoStream;
    async fn accept(&self, _: T) -> Result<NoStream, NetError> {
        Err(NetError::Refused)
    }
}

#[derive(Clone, Debug)]
pub struct Service {
    /// The instance name, e.g., `Office PBX`.
    pub instance: heapless::String<64>,
    pub host: heapless::String<64>,
    pub addr: Ipv4Addr,
    pub port: u16,
}

pub trait Net {
    type Udp: UdpSocket + 'static;
    type Tcp: TcpStream;
    /// Resolves once an address is configured; again after each change.
    async fn config(&self) -> NetConfig;
    fn link_up(&self) -> bool;
    fn udp_bind(&self, port: u16) -> Result<Self::Udp, NetError>;
    async fn tcp_connect(&self, to: SocketAddrV4) -> Result<Self::Tcp, NetError>;
    /// Waits for one inbound connection on `port`.
    async fn tcp_accept(&self, port: u16) -> Result<Self::Tcp, NetError>;
    async fn resolve(&self, name: &str) -> Result<Ipv4Addr, NetError>;
    /// mDNS-SD browse, e.g., "_digiumproxy._udp.local".
    async fn browse(
        &self,
        service: &str,
        timeout: embassy_time::Duration,
    ) -> heapless::Vec<Service, 4>;
    fn unix_time(&self) -> Option<u64>;
}

/// Runs long computations, such as a TLS handshake's, apart from the
/// tasks, so that the tasks keep their timing.
pub trait Background {
    /// Runs `f` and returns its result.  Dropping the future may leave `f`
    /// running.
    async fn run<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R;
}

/// Runs each computation in the calling task.
pub struct Inline;

impl Background for Inline {
    async fn run<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R {
        f()
    }
}

/// Board services the application needs beyond lines and network.
pub trait Board: Background {
    fn mac(&self) -> [u8; 6];
    fn fill_random(&self, buf: &mut [u8]);
    fn reset_button(&self) -> bool;
    fn reboot(&self) -> !;
    /// Allows one long blocking computation without a watchdog reset.
    fn blocking<R>(&self, f: impl FnOnce() -> R) -> R;
}
