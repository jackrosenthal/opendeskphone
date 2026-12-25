//! Satellite phones: a phone away from its server's network reaches Open
//! DPMA through a WebSocket at an `https` URL, which an ordinary HTTP proxy
//! can forward to Asterisk.
//!
//! That proxy ends the outer TLS, so it can neither be trusted with the
//! phone's traffic nor show Open DPMA the phone's certificate.  Inside the
//! WebSocket, the phone and Open DPMA therefore have a TLS 1.3 session of
//! their own, post-quantum in both its key exchange (X25519MLKEM768) and
//! its certificates (ML-DSA-65): each side accepts only the certificate it
//! was given for the other ([`Credentials`]).
//!
//! In that session, the server lends the phone ports on the server's
//! network ([`proto::Session`]), as a TURN server does, and opens TCP
//! connections and resolves names for the phone.

pub mod credentials;
pub mod pq;

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "server")]
pub mod server;

mod mux;
mod url;
mod wire;
mod ws;

pub use credentials::Credentials;
pub use url::Url;

/// The messages of `proto/opendeskphone/satellite/v1/satellite.proto`.
#[allow(clippy::all, unused, non_camel_case_types)]
pub(crate) mod proto {
    include!(concat!(env!("OUT_DIR"), "/opendeskphone.satellite.v1.rs"));
}

/// A two-way byte stream.
pub trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin> Io for T {}

pub type BoxIo = Box<dyn Io>;

/// The silence after which the other side is taken for gone.
const SILENCE: std::time::Duration = std::time::Duration::from_secs(40);
/// How long each step of setting up a tunnel may take.
const SETUP: std::time::Duration = std::time::Duration::from_secs(20);
/// Unsent bytes a socket holds before it takes no more: what waits here is
/// late audio.
const UNSENT: u32 = 8 * 1024;

/// Keeps `socket` prompt: small writes leave at once, and few bytes queue.
fn tune(socket: &tokio::net::TcpStream) {
    let _ = socket.set_nodelay(true);
    let _ = socket2::SockRef::from(socket).set_tcp_notsent_lowat(UNSENT);
}
