//! The desk phone's transports on tokio: the UDP socket with QoS marking,
//! the TCP and TLS listeners, TCP to a registrar, and the system resolver.

// The phone service builds its user agent from these.
#![cfg_attr(not(feature = "phone"), allow(dead_code))]

use super::Job;
use super::Transports;
use crate::config::{TlsConfig, UaConfig};
use crate::{Resolver, Transport};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use core::sync::atomic::{AtomicBool, Ordering};
use rsipstack::transaction::endpoint::EndpointInnerRef;
use rsipstack::transport::udp::UdpConnection;
use rsipstack::transport::{SipAddr, SipConnection};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

/// Applies the network's QoS marking (DSCP, socket priority) to a SIP
/// socket.  The integrator supplies it from the network subsystem.
pub type SocketMarker = Arc<dyn Fn(std::os::fd::BorrowedFd<'_>) + Send + Sync>;

static MARKER: std::sync::Mutex<Option<SocketMarker>> = std::sync::Mutex::new(None);

/// Sets how SIP sockets are marked.  It applies to sockets made from now
/// on, and to the UDP socket again at every reconfiguration.
///
/// Marked: the UDP socket; TCP connections this crate opens toward a
/// registrar; TLS connections in both directions.  Not marked: TCP
/// connections the stack accepts or opens by itself (it creates those
/// sockets internally and offers no hook), which in practice means
/// accepted TCP connections and TCP to targets other than a registrar.
pub fn set_socket_marker(marker: SocketMarker) {
    *MARKER.lock().unwrap() = Some(marker);
}

pub(crate) fn mark(socket: &impl std::os::fd::AsFd) {
    let marker = MARKER.lock().unwrap().clone();
    if let Some(m) = marker {
        m(socket.as_fd());
    }
}

/// Lets threads share a [`crate::Ua`].
pub struct StdRawMutex(std::sync::Mutex<()>);

impl embassy_sync::blocking_mutex::raw::ConstInit for StdRawMutex {
    #[allow(clippy::declare_interior_mutable_const)]
    const INIT: Self = StdRawMutex(std::sync::Mutex::new(()));
}

// SAFETY: `with_lock` and `try_with_lock` hold the mutex for the length of
// `f`.
unsafe impl embassy_sync::blocking_mutex::raw::ScopedRawMutex for StdRawMutex {
    fn try_with_lock<R>(&self, f: impl FnOnce() -> R) -> Option<R> {
        let _guard = match self.0.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        Some(f())
    }

    fn with_lock<R>(&self, f: impl FnOnce() -> R) -> R {
        let _guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        f()
    }

    fn is_locked(&self) -> bool {
        matches!(self.0.try_lock(), Err(std::sync::TryLockError::WouldBlock))
    }
}

pub(crate) struct SystemResolver;

#[async_trait::async_trait]
impl Resolver for SystemResolver {
    async fn resolve(
        &self,
        host: &str,
        port: u16,
        _transport: Transport,
    ) -> Result<SocketAddr, String> {
        tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| format!("cannot resolve {host}: {e}"))?
            .next()
            .ok_or_else(|| format!("{host} has no address"))
    }
}

pub(crate) struct Tokio {
    /// The UDP signaling socket, kept to mark it again.
    pub udp: Arc<tokio::net::UdpSocket>,
    /// SIP over UDP is on.
    pub udp_on: Arc<AtomicBool>,
}

impl Tokio {
    /// The UDP transport, advertising `ip`.
    pub async fn udp_transport(&self, ip: IpAddr, port: u16) -> Result<UdpConnection, String> {
        super::udp_transport(
            self.udp.clone(),
            self.udp_on.clone(),
            SocketAddr::new(ip, port),
        )
        .await
    }
}

#[async_trait::async_trait]
impl Transports for Tokio {
    fn configure(&self, cfg: &UaConfig) {
        self.udp_on.store(cfg.udp, Ordering::Relaxed);
        // The marks in force may have changed with the network.
        mark(&*self.udp);
        #[cfg(feature = "tls")]
        super::tls::install(cfg.tls.clone());
        #[cfg(not(feature = "tls"))]
        let _ = cfg;
    }

    async fn readdress(
        &self,
        inner: &EndpointInnerRef,
        ip: IpAddr,
        udp_port: u16,
        tcp_port: Option<u16>,
    ) -> Result<(), String> {
        let layer = &inner.transport_layer;
        // The listeners' entries are replaced in their order: the first
        // one is the stack's default.  The new entries only carry the
        // address and are not served: the old entries' tasks keep
        // receiving, on the same UDP socket and TCP port.
        for addr in layer.get_listen_addrs() {
            layer.del_transport(&addr);
        }
        layer.add_transport(self.udp_transport(ip, udp_port).await?.into());
        if let Some(port) = tcp_port {
            use rsipstack::transport::tcp_listener::TcpListenerConnection;
            let external = SocketAddr::new(ip, port);
            let listener = TcpListenerConnection::new(external, Some(external))
                .await
                .map_err(|e| e.to_string())?;
            layer.add_transport(SipConnection::TcpListener(listener));
        }
        Ok(())
    }

    fn listen(
        &self,
        inner: &EndpointInnerRef,
        t: Transport,
        bind: SocketAddr,
        external: SocketAddr,
        tls: &TlsConfig,
    ) -> Option<Job> {
        let inner = inner.clone();
        let port = bind.port();
        match t {
            Transport::Tcp => Some(Box::pin(async move {
                use rsipstack::transport::tcp_listener::TcpListenerConnection;
                // The stack's own TCP listener.
                let listener = match TcpListenerConnection::new(bind, Some(external)).await {
                    Ok(l) => l,
                    Err(e) => return log::error!("sip: TCP listener: {e}"),
                };
                inner
                    .transport_layer
                    .add_transport(SipConnection::TcpListener(listener.clone()));
                match listener
                    .serve_listener(inner.transport_layer.inner.clone())
                    .await
                {
                    Ok(()) => log::info!("sip: accepting TCP on port {port}"),
                    Err(e) => log::error!("sip: cannot accept TCP on port {port}: {e}"),
                }
            })),
            #[cfg(feature = "tls")]
            Transport::Tls => {
                if tls.server_cert_der.is_empty() || tls.server_key_der.is_empty() {
                    log::info!("sip: no certificate for the TLS listener yet; not accepting TLS");
                    return None;
                }
                let (cert, key) = (tls.server_cert_der.clone(), tls.server_key_der.clone());
                Some(Box::pin(async move {
                    if let Err(e) = super::tls::listen(bind, cert, key, inner).await {
                        log::error!("sip: cannot accept TLS on port {port}: {e}");
                    }
                }))
            }
            _ => {
                let _ = tls;
                None
            }
        }
    }

    /// The stack opens TCP connections itself and gives no access to the
    /// socket, but it uses a connection it is handed.  So the connection
    /// is opened and marked here.
    async fn dial(&self, addr: SocketAddr) -> Option<SipConnection> {
        let dial = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::net::TcpStream::connect(addr),
        )
        .await;
        let Ok(Ok(stream)) = dial else { return None };
        mark(&stream);
        let local = stream.local_addr().unwrap_or(addr);
        let local = SipAddr {
            r#type: Some(rsipstack::sip::Transport::Tcp),
            addr: local.into(),
        };
        rsipstack::transport::tcp::TcpConnection::from_stream(stream, local, None)
            .ok()
            .map(SipConnection::Tcp)
    }
}
