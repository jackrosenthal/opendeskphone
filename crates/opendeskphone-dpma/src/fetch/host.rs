//! [`Connect`] over tokio's sockets, for Linux.

use super::{Connect, Trust};
use alloc::format;
use alloc::string::{String, ToString};
use core::net::SocketAddrV4;
use opendeskphone_platform::{NetError, TcpStream};
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Resolves a host name.  The default uses the system resolver.  Called on
/// a blocking thread.
pub type Lookup = dyn Fn(&str, u16) -> std::io::Result<SocketAddr> + Send + Sync;

/// Asked at every `https://` connection, so that the answer follows the
/// configuration.
pub type TrustPolicy = dyn Fn() -> Trust + Send + Sync;

/// Downloads over the host's network.
pub struct TokioNet {
    lookup: Arc<Lookup>,
    trust: Option<Box<TrustPolicy>>,
    /// Connection and per-read timeout.
    pub timeout: Duration,
}

impl Default for TokioNet {
    fn default() -> Self {
        TokioNet::new()
    }
}

impl TokioNet {
    pub fn new() -> Self {
        TokioNet::with_lookup(Box::new(|host, port| {
            (host, port)
                .to_socket_addrs()?
                .next()
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no address"))
        }))
    }

    /// With the device's resolver (the one fed by DHCP).
    pub fn with_lookup(lookup: Box<Lookup>) -> Self {
        TokioNet {
            lookup: Arc::from(lookup),
            trust: None,
            timeout: Duration::from_secs(30),
        }
    }

    /// Checks `https://` servers as `policy` says.  Without this, none is
    /// checked ([`Trust::Any`]).
    pub fn with_trust(mut self, policy: Box<TrustPolicy>) -> Self {
        self.trust = Some(policy);
        self
    }
}

/// A TCP connection of [`TokioNet`].
pub struct TokioTcp {
    stream: tokio::net::TcpStream,
    timeout: Duration,
}

fn net_error(e: std::io::Error) -> NetError {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::TimedOut => NetError::Timeout,
        ErrorKind::ConnectionRefused => NetError::Refused,
        ErrorKind::OutOfMemory => NetError::NoMemory,
        ErrorKind::NotFound => NetError::NotFound,
        _ => NetError::Reset,
    }
}

impl TcpStream for TokioTcp {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, NetError> {
        tokio::time::timeout(self.timeout, self.stream.read(buf))
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(net_error)
    }

    async fn write_all(&mut self, data: &[u8]) -> Result<(), NetError> {
        tokio::time::timeout(self.timeout, self.stream.write_all(data))
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(net_error)
    }

    async fn close(&mut self) {
        let _ = self.stream.shutdown().await;
    }

    fn remote_addr(&self) -> Option<SocketAddrV4> {
        match self.stream.peer_addr().ok()? {
            SocketAddr::V4(a) => Some(a),
            SocketAddr::V6(_) => None,
        }
    }
}

impl Connect for TokioNet {
    type Tcp = TokioTcp;
    #[cfg(feature = "https")]
    type Tls = opendeskphone_tls::TlsStream<TokioTcp>;
    #[cfg(not(feature = "https"))]
    type Tls = opendeskphone_platform::NoStream;

    async fn tcp(&self, host: &str, port: u16) -> Result<TokioTcp, String> {
        let addr = match host.parse::<std::net::IpAddr>() {
            Ok(ip) => SocketAddr::new(ip, port),
            Err(_) => {
                let (lookup, name) = (self.lookup.clone(), host.to_string());
                tokio::task::spawn_blocking(move || lookup(&name, port))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| format!("cannot resolve {host}: {e}"))?
            }
        };
        let stream = tokio::time::timeout(self.timeout, tokio::net::TcpStream::connect(addr))
            .await
            .map_err(|_| format!("cannot connect to {addr}: timed out"))?
            .map_err(|e| format!("cannot connect to {addr}: {e}"))?;
        Ok(TokioTcp {
            stream,
            timeout: self.timeout,
        })
    }

    #[cfg(feature = "https")]
    async fn tls(&self, host: &str, port: u16) -> Result<Self::Tls, String> {
        use rustls::time_provider::DefaultTimeProvider;
        let tcp = self.tcp(host, port).await?;
        let trust = self.trust.as_ref().map_or(Trust::Any, |policy| policy());
        let config = trust
            .with_verify(|verify| {
                opendeskphone_tls::client_config(
                    Arc::new(rustls_rustcrypto::provider()),
                    Arc::new(DefaultTimeProvider),
                    verify,
                )
            })
            .map_err(|e| format!("TLS handshake with {host} failed: {e}"))?;
        tokio::time::timeout(
            self.timeout,
            opendeskphone_tls::TlsStream::connect(
                tcp,
                Arc::new(config),
                host,
                &opendeskphone_platform::Inline,
            ),
        )
        .await
        .map_err(|_| format!("TLS handshake with {host} timed out"))?
        .map_err(|e| format!("TLS handshake with {host} failed: {}", tls_error(e)))
    }

    #[cfg(not(feature = "https"))]
    async fn tls(&self, _: &str, _: u16) -> Result<Self::Tls, String> {
        Err("https is not built in".into())
    }
}

#[cfg(feature = "https")]
fn tls_error(e: opendeskphone_tls::TlsError) -> String {
    use opendeskphone_tls::TlsError;
    match e {
        TlsError::Tls(e) => e.to_string(),
        TlsError::Net(e) => format!("{e:?}"),
        TlsError::BadName => "not a host name".into(),
        TlsError::Eof => "the server closed the connection".into(),
    }
}
