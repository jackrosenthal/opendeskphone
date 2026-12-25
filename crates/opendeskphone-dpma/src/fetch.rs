//! The download client: HTTP/1.1 GET over the platform's TCP and TLS
//! streams ([`Connect`]), handing the response body to a [`Receiver`] as
//! it arrives, so that a firmware image goes from the socket to flash
//! without being held in memory.  It follows redirects, as curl does with
//! `-L`.  curl's other schemes (FTP, TFTP) are not supported.
//!
//! How an `https://` server is checked is the [`Connect`] implementation's
//! choice; [`Trust`] is the policy both firmwares apply: every download,
//! firmware included, is checked against the trusted certificates unless
//! `sip.allow_insecure_tls` is set.  (Stock does so for the files a
//! configuration names by URL, through `core`'s own client, but fetches
//! firmware with `curl --insecure -L`.)

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use embedded_io_async::{ErrorKind, ErrorType, Read, Write};
use opendeskphone_platform::{NetError, NoStream, TcpStream};
use reqwless::request::Method;
use reqwless::response::{BodyReader, Response};

#[cfg(feature = "std")]
mod host;
#[cfg(feature = "std")]
pub use host::{Io, Lookup, TokioNet, TokioTcp, TrustPolicy, Tunnel};

/// Redirects followed before giving up.
const MAX_REDIRECTS: usize = 5;
/// The status line and headers must fit.
const HEADER_LEN: usize = 4096;

/// Opens connections for downloads.
pub trait Connect {
    type Tcp: TcpStream;
    type Tls: TcpStream;
    /// A TCP connection to `host`, a name or an address.
    async fn tcp(&self, host: &str, port: u16) -> Result<Self::Tcp, String>;
    /// A TLS connection to `host`, its certificate checked as the device's
    /// policy ([`Trust`]) says; the handshake is complete, so that a
    /// refused certificate is reported as such.
    async fn tls(&self, host: &str, port: u16) -> Result<Self::Tls, String>;
}

/// No network: every connection fails.
pub struct NoNet;

impl Connect for NoNet {
    type Tcp = NoStream;
    type Tls = NoStream;
    async fn tcp(&self, _: &str, _: u16) -> Result<NoStream, String> {
        Err("no network for downloads".into())
    }
    async fn tls(&self, _: &str, _: u16) -> Result<NoStream, String> {
        Err("no network for downloads".into())
    }
}

/// How an `https://` server is checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trust {
    /// Not at all (`curl --insecure`): any certificate, but a real
    /// handshake.
    Any,
    /// The certificate must chain to one of these roots (PEM) and be valid
    /// for the server's name.
    Roots(Vec<u8>),
}

impl Trust {
    /// The policy of the configuration: `roots` unless
    /// `sip.allow_insecure_tls` is set.
    pub fn of(allow_insecure_tls: bool, roots: impl FnOnce() -> Vec<u8>) -> Trust {
        if allow_insecure_tls {
            Trust::Any
        } else {
            Trust::Roots(roots())
        }
    }

    /// Runs `f` with the policy in `opendeskphone_tls`'s terms.
    #[cfg(feature = "tls")]
    pub fn with_verify<R>(&self, f: impl FnOnce(opendeskphone_tls::Verify<'_>) -> R) -> R {
        use opendeskphone_tls::Verify;
        match self {
            Trust::Any => f(Verify::Any),
            Trust::Roots(pem) => f(Verify::Roots {
                roots: &[pem],
                wildcards: true,
            }),
        }
    }
}

/// Why a download could not start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchError {
    /// HTTP status, when the server answered.
    pub status: Option<u16>,
    pub message: String,
}

impl core::fmt::Display for FetchError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.message)
    }
}

fn err(message: impl Into<String>) -> FetchError {
    FetchError {
        status: None,
        message: message.into(),
    }
}

/// What takes a response body.
pub trait Receiver {
    type Output;
    /// Reads what it needs of `body`.  A body that ends before its stated
    /// length reads as an error, so a truncated image is never mistaken for
    /// a whole one.
    async fn receive<R: Read>(self, body: &mut R) -> Self::Output;
}

/// Reads the whole body, refusing one longer than the limit.
pub struct ReadAll(pub usize);

impl Receiver for ReadAll {
    type Output = Result<Vec<u8>, String>;
    async fn receive<R: Read>(self, body: &mut R) -> Self::Output {
        let max = self.0;
        let mut data = Vec::new();
        let mut buf = vec![0; 4096];
        loop {
            let n = body.read(&mut buf).await.map_err(io_message)?;
            if n == 0 {
                return Ok(data);
            }
            if data.len() + n > max {
                return Err(format!("more than the {max} bytes allowed"));
            }
            data.extend_from_slice(&buf[..n]);
        }
    }
}

/// An error of a stream, for people.
pub fn io_message<E: embedded_io_async::Error>(e: E) -> String {
    match e.kind() {
        ErrorKind::ConnectionAborted => "the download ended early".into(),
        ErrorKind::TimedOut => "the server stopped sending".into(),
        ErrorKind::ConnectionReset => "the connection was reset".into(),
        _ => format!("{e:?}"),
    }
}

/// GETs `url`, handing a 200 response's body to `receiver`.
pub async fn get<C: Connect, F: Receiver>(
    net: &C,
    url: &str,
    user_agent: &str,
    mut receiver: F,
) -> Result<F::Output, FetchError> {
    let mut url = url.to_string();
    let mut header = vec![0u8; HEADER_LEN];
    for _ in 0..=MAX_REDIRECTS {
        let u = parse(&url).map_err(err)?;
        let mut conn = if u.tls {
            Stream::Tls(net.tls(u.host, u.port).await.map_err(err)?)
        } else {
            Stream::Plain(net.tcp(u.host, u.port).await.map_err(err)?)
        };
        let step = exchange(&mut conn, &u, user_agent, &mut header, receiver).await;
        conn.close().await;
        match step? {
            Step::Done(out) => return Ok(out),
            Step::Redirect(to, r) => {
                url = redirect(&url, &to);
                receiver = r;
            }
        }
    }
    Err(err("too many redirects"))
}

enum Step<F: Receiver> {
    Done(F::Output),
    /// To the location, with the receiver back.
    Redirect(String, F),
}

/// Sends the request and reads the response.
async fn exchange<A: TcpStream, B: TcpStream, F: Receiver>(
    conn: &mut Stream<A, B>,
    u: &Url<'_>,
    user_agent: &str,
    header: &mut [u8],
    receiver: F,
) -> Result<Step<F>, FetchError> {
    let default_port = if u.tls { 443 } else { 80 };
    let host = if u.port == default_port {
        u.host.to_string()
    } else {
        format!("{}:{}", u.host, u.port)
    };
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {user_agent}\r\nAccept: */*\r\nConnection: close\r\n\r\n",
        u.path
    );
    conn.write_all(request.as_bytes())
        .await
        .map_err(|e| err(format!("cannot send the request: {}", io_message(e))))?;
    let response = Response::read(conn, Method::GET, header)
        .await
        .map_err(|e| err(format!("no HTTP response: {e:?}")))?;
    match response.status.0 {
        200 => {
            let mut body = Checked(response.body().reader());
            Ok(Step::Done(receiver.receive(&mut body).await))
        }
        301 | 302 | 303 | 307 | 308 => {
            let location = response
                .headers()
                .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                .map(|(_, v)| String::from_utf8_lossy(v).trim().to_string())
                .ok_or_else(|| err("redirect without a Location"))?;
            Ok(Step::Redirect(location, receiver))
        }
        status => Err(FetchError {
            status: Some(status),
            message: format!("{}: HTTP {status}", u.full),
        }),
    }
}

/// The redirect target `to` of `from`, a URL or a path on the same server.
fn redirect(from: &str, to: &str) -> String {
    if to.starts_with("http://") || to.starts_with("https://") {
        return to.to_string();
    }
    let end = from
        .find("://")
        .map(|i| i + 3)
        .and_then(|i| from[i..].find('/').map(|j| i + j));
    format!(
        "{}{}{to}",
        &from[..end.unwrap_or(from.len())],
        if to.starts_with('/') { "" } else { "/" }
    )
}

struct Url<'a> {
    full: &'a str,
    tls: bool,
    host: &'a str,
    port: u16,
    path: &'a str,
}

fn parse(url: &str) -> Result<Url<'_>, String> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else {
        return Err(format!(
            "unsupported URL scheme in {url} (http and https are supported)"
        ));
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let default = if tls { 443 } else { 80 };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => match p.parse() {
            Ok(p) => (h, p),
            Err(_) => (authority, default),
        },
        _ => (authority, default),
    };
    if host.is_empty() {
        return Err(format!("no host in {url}"));
    }
    Ok(Url {
        full: url,
        tls,
        host: host.trim_matches(|c| c == '[' || c == ']'),
        port,
        path,
    })
}

/// A response body that errors when the connection closes before
/// `Content-Length` bytes.
struct Checked<B>(BodyReader<B>);

impl<B> ErrorType for Checked<B> {
    type Error = reqwless::Error;
}

impl<B> Read for Checked<B>
where
    BodyReader<B>: Read<Error = reqwless::Error>,
{
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, reqwless::Error> {
        let n = self.0.read(buf).await?;
        match &self.0 {
            BodyReader::FixedLength(r) if n == 0 && r.remaining > 0 && !buf.is_empty() => {
                Err(reqwless::Error::ConnectionAborted)
            }
            _ => Ok(n),
        }
    }
}

/// A plain or TLS connection.
enum Stream<A, B> {
    Plain(A),
    Tls(B),
}

impl<A: TcpStream, B: TcpStream> Stream<A, B> {
    async fn close(&mut self) {
        match self {
            Stream::Plain(s) => s.close().await,
            Stream::Tls(s) => s.close().await,
        }
    }
}

/// A [`NetError`] as an `embedded-io` error.
#[derive(Debug)]
pub struct IoError(pub NetError);

impl core::fmt::Display for IoError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

impl core::error::Error for IoError {}

impl embedded_io_async::Error for IoError {
    fn kind(&self) -> ErrorKind {
        match self.0 {
            NetError::Timeout => ErrorKind::TimedOut,
            NetError::Refused => ErrorKind::ConnectionRefused,
            NetError::Reset => ErrorKind::ConnectionReset,
            NetError::NoMemory => ErrorKind::OutOfMemory,
            NetError::NoRoute | NetError::NotFound => ErrorKind::NotConnected,
        }
    }
}

impl<A, B> ErrorType for Stream<A, B> {
    type Error = IoError;
}

impl<A: TcpStream, B: TcpStream> Read for Stream<A, B> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, IoError> {
        match self {
            Stream::Plain(s) => s.read(buf).await,
            Stream::Tls(s) => s.read(buf).await,
        }
        .map_err(IoError)
    }
}

impl<A: TcpStream, B: TcpStream> Write for Stream<A, B> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, IoError> {
        match self {
            Stream::Plain(s) => s.write_all(buf).await,
            Stream::Tls(s) => s.write_all(buf).await,
        }
        .map_err(IoError)?;
        Ok(buf.len())
    }

    async fn flush(&mut self) -> Result<(), IoError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let u = parse("https://user@pbx.example:8443/fw/ht502fw.bin?x=1").unwrap();
        assert_eq!(
            (u.tls, u.host, u.port, u.path),
            (true, "pbx.example", 8443, "/fw/ht502fw.bin?x=1")
        );
        let u = parse("http://10.0.0.1").unwrap();
        assert_eq!((u.host, u.port, u.path), ("10.0.0.1", 80, "/"));
        assert!(parse("ftp://x/y").is_err());
        assert_eq!(redirect("http://a:81/x/y", "/z"), "http://a:81/z");
        assert_eq!(redirect("http://a/x", "https://b/c"), "https://b/c");
    }
}
