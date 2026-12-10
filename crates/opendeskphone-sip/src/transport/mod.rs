//! What the core asks of the transports of the runtime it runs on.

#[cfg(feature = "embassy")]
pub mod embassy;
#[cfg(feature = "tls")]
pub mod tls;
#[cfg(feature = "tokio")]
pub(crate) mod tokio;

use crate::Transport;
use crate::config::{TlsConfig, UaConfig};
pub use crate::jobs::Job;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use core::net::{IpAddr, SocketAddr};
use core::sync::atomic::{AtomicBool, Ordering};
use rsipstack::platform::net::UdpSocket;
use rsipstack::transaction::endpoint::EndpointInnerRef;
use rsipstack::transport::SipConnection;
use rsipstack::transport::udp::UdpConnection;

#[async_trait::async_trait]
pub trait Transports: Send + Sync + 'static {
    /// Applies a new configuration, [`UaConfig::udp`] among it.
    fn configure(&self, cfg: &UaConfig);

    /// Replaces the stack's listener entries with ones that advertise
    /// `ip`: UDP on `udp_port`, and TCP on `tcp_port` when listening.
    async fn readdress(
        &self,
        inner: &EndpointInnerRef,
        ip: IpAddr,
        udp_port: u16,
        tcp_port: Option<u16>,
    ) -> Result<(), String>;

    /// The job that accepts connections over `t` on `bind`, advertised as
    /// `external`; `None` when it cannot.
    fn listen(
        &self,
        inner: &EndpointInnerRef,
        t: Transport,
        bind: SocketAddr,
        external: SocketAddr,
        tls: &TlsConfig,
    ) -> Option<Job>;

    /// A TCP connection to `addr` for the stack to use, when the transport
    /// opens its own.
    async fn dial(&self, addr: SocketAddr) -> Option<SipConnection>;
}

/// Sends a keepalive, a double CRLF, on a TCP or TLS connection.
pub(crate) async fn ping(conn: &SipConnection) {
    use rsipstack::transport::connection::KEEPALIVE_REQUEST;
    let sent = match conn {
        SipConnection::TlsPlatform(c) => c.send_raw(KEEPALIVE_REQUEST).await,
        #[cfg(feature = "tokio")]
        SipConnection::Tcp(c) => {
            use rsipstack::transport::stream::StreamConnection;
            c.send_raw(KEEPALIVE_REQUEST).await
        }
        _ => Ok(()),
    };
    if let Err(e) = sent {
        log::debug!("sip: keepalive: {e}");
    }
}

/// The stack's UDP transport on `socket`, advertising `local`, while `on`
/// is set: off, datagrams that arrive are dropped and sending fails.
pub(crate) async fn udp_transport(
    socket: Arc<dyn UdpSocket>,
    on: Arc<AtomicBool>,
    local: SocketAddr,
) -> Result<UdpConnection, String> {
    UdpConnection::from_socket(Arc::new(Switched { socket, on }), Some(local), None)
        .await
        .map_err(|e| format!("cannot use the SIP socket: {e}"))
}

struct Switched {
    socket: Arc<dyn UdpSocket>,
    on: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl UdpSocket for Switched {
    async fn recv_from(&self, buf: &mut [u8]) -> rsipstack::Result<(usize, SocketAddr)> {
        loop {
            let r = self.socket.recv_from(buf).await?;
            if self.on.load(Ordering::Relaxed) {
                return Ok(r);
            }
        }
    }

    async fn send_to(&self, buf: &[u8], addr: SocketAddr) -> rsipstack::Result<usize> {
        if !self.on.load(Ordering::Relaxed) {
            return Err(rsipstack::Error::Error("SIP over UDP is off".into()));
        }
        self.socket.send_to(buf, addr).await
    }

    fn local_addr(&self) -> rsipstack::Result<SocketAddr> {
        self.socket.local_addr()
    }
}
