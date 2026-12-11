//! TLS connections over any [`TcpStream`], on rustls's unbuffered API.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use opendeskphone_platform::{Background, NetError, TcpStream};
use rustls::client::{ClientConnectionData, UnbufferedClientConnection};
use rustls::pki_types::ServerName;
use rustls::server::{ServerConnectionData, UnbufferedServerConnection};
use rustls::unbuffered::{ConnectionState, EncodeError, EncryptError, UnbufferedStatus};
use rustls::{ClientConfig, ServerConfig};

/// The largest TLS record on the wire: 16 KiB of plaintext plus the TLS 1.2
/// expansion allowance and the header.
const MAX_RECORD: usize = 16384 + 2048 + 5;
/// Plaintext bytes encrypted per write.
const WRITE_CHUNK: usize = 4096;

#[derive(Debug)]
pub enum TlsError {
    Tls(rustls::Error),
    Net(NetError),
    /// The server name is neither a DNS name nor an IP address.
    BadName,
    /// The peer closed the TCP connection mid-handshake.
    Eof,
}

impl From<rustls::Error> for TlsError {
    fn from(e: rustls::Error) -> Self {
        TlsError::Tls(e)
    }
}

impl From<NetError> for TlsError {
    fn from(e: NetError) -> Self {
        TlsError::Net(e)
    }
}

/// The client or server end of an unbuffered rustls connection.
pub trait Side {
    type Data;
    fn process<'c, 'i>(
        &'c mut self,
        incoming: &'i mut [u8],
    ) -> UnbufferedStatus<'c, 'i, Self::Data>;
}

impl Side for UnbufferedClientConnection {
    type Data = ClientConnectionData;
    fn process<'c, 'i>(
        &'c mut self,
        incoming: &'i mut [u8],
    ) -> UnbufferedStatus<'c, 'i, Self::Data> {
        self.process_tls_records(incoming)
    }
}

impl Side for UnbufferedServerConnection {
    type Data = ServerConnectionData;
    fn process<'c, 'i>(
        &'c mut self,
        incoming: &'i mut [u8],
    ) -> UnbufferedStatus<'c, 'i, Self::Data> {
        self.process_tls_records(incoming)
    }
}

/// A TLS connection, by default a client's.  As a [`TcpStream`], TLS
/// failures after the handshake read as `NetError::Reset`, and `read` is
/// cancel-safe.
pub struct TlsStream<T, C = UnbufferedClientConnection> {
    tcp: T,
    /// Boxed so that a handshake step moves cheaply to a [`Background`].
    core: Box<Core<C>>,
}

/// The connection and its buffers: everything but the I/O.
struct Core<C> {
    conn: C,
    incoming: Vec<u8>,
    incoming_len: usize,
    outgoing: Vec<u8>,
    /// Records rustls produced during a read (e.g., a KeyUpdate reply),
    /// sent before the next write so that a cancelled read loses none.
    queued: Vec<u8>,
    plaintext: Vec<u8>,
    plaintext_pos: usize,
    peer_closed: bool,
}

#[derive(Clone, Copy)]
enum Goal<'a> {
    Handshake,
    Read,
    /// The data not yet sent.
    Write(&'a [u8]),
    Close,
}

/// The I/O a [`Core::step`] asks for.
enum Next {
    Step,
    Done,
    /// Read into `incoming[incoming_len..]`.
    Read,
    /// Send `queued`, then `outgoing[..n]`, which holds the first `written`
    /// bytes of the data to write; `done` when that meets the goal.
    Send {
        n: usize,
        written: usize,
        done: bool,
    },
}

impl<T: TcpStream> TlsStream<T> {
    /// Runs the handshake over `tcp`, its cryptography on `background`.
    /// `server_name` is the DNS name or IP address the certificate must
    /// match.
    pub async fn connect(
        tcp: T,
        config: Arc<ClientConfig>,
        server_name: &str,
        background: &impl Background,
    ) -> Result<Self, TlsError> {
        let name = ServerName::try_from(server_name)
            .map_err(|_| TlsError::BadName)?
            .to_owned();
        let conn = UnbufferedClientConnection::new(config, name)?;
        TlsStream::handshake(tcp, conn, background).await
    }
}

/// The server's side of a TLS connection.
pub type ServerTlsStream<T> = TlsStream<T, UnbufferedServerConnection>;

impl<T: TcpStream> ServerTlsStream<T> {
    /// Runs the server's side of the handshake over `tcp`, its
    /// cryptography on `background`.
    pub async fn accept(
        tcp: T,
        config: Arc<ServerConfig>,
        background: &impl Background,
    ) -> Result<Self, TlsError> {
        let conn = UnbufferedServerConnection::new(config)?;
        TlsStream::handshake(tcp, conn, background).await
    }
}

impl<T: TcpStream, C: Side + Send + 'static> TlsStream<T, C> {
    async fn handshake(
        mut tcp: T,
        conn: C,
        background: &impl Background,
    ) -> Result<Self, TlsError> {
        let mut core = Box::new(Core {
            conn,
            incoming: vec![0; MAX_RECORD],
            incoming_len: 0,
            outgoing: vec![0; MAX_RECORD],
            queued: Vec::new(),
            plaintext: Vec::new(),
            plaintext_pos: 0,
            peer_closed: false,
        });
        loop {
            let next;
            (core, next) = background
                .run(move || {
                    let next = core.step(Goal::Handshake);
                    (core, next)
                })
                .await;
            if io(&mut tcp, &mut core, next?, &mut Goal::Handshake).await? {
                return Ok(TlsStream { tcp, core });
            }
        }
    }
}

impl<T: TcpStream, C: Side> TlsStream<T, C> {
    /// Advances the connection until `goal` is met.
    async fn drive(&mut self, mut goal: Goal<'_>) -> Result<(), TlsError> {
        loop {
            let next = self.core.step(goal)?;
            if io(&mut self.tcp, &mut self.core, next, &mut goal).await? {
                return Ok(());
            }
        }
    }

    /// The TCP stream underneath.
    pub fn get_ref(&self) -> &T {
        &self.tcp
    }
}

impl<C: Side> Core<C> {
    /// Processes the input and acts on the connection's state, short of
    /// I/O.
    fn step(&mut self, goal: Goal<'_>) -> Result<Next, TlsError> {
        let Core {
            conn,
            incoming,
            incoming_len,
            outgoing,
            queued,
            plaintext,
            peer_closed,
            ..
        } = self;
        let UnbufferedStatus { mut discard, state } = conn.process(&mut incoming[..*incoming_len]);
        let next = match state? {
            ConnectionState::ReadTraffic(mut traffic) => {
                while let Some(record) = traffic.next_record() {
                    let record = record?;
                    discard += record.discard;
                    plaintext.extend_from_slice(record.payload);
                }
                done_if(matches!(goal, Goal::Read))
            }
            ConnectionState::PeerClosed => {
                *peer_closed = true;
                done_if(matches!(goal, Goal::Read))
            }
            ConnectionState::Closed => {
                *peer_closed = true;
                if matches!(goal, Goal::Write(_)) {
                    return Err(TlsError::Net(NetError::Reset));
                }
                Next::Done
            }
            ConnectionState::EncodeTlsData(mut encode) => {
                let n = loop {
                    match encode.encode(outgoing) {
                        Ok(n) => break n,
                        Err(EncodeError::InsufficientSize(e)) => {
                            outgoing.resize(e.required_size, 0)
                        }
                        Err(EncodeError::AlreadyEncoded) => unreachable!(),
                    }
                };
                if matches!(goal, Goal::Read) {
                    queued.extend_from_slice(&outgoing[..n]);
                    Next::Step
                } else {
                    Next::Send {
                        n,
                        written: 0,
                        done: false,
                    }
                }
            }
            ConnectionState::TransmitTlsData(transmit) => {
                transmit.done();
                Next::Step
            }
            ConnectionState::BlockedHandshake => Next::Read,
            ConnectionState::WriteTraffic(mut traffic) => match goal {
                Goal::Handshake => Next::Done,
                Goal::Read => Next::Read,
                Goal::Write([]) => Next::Done,
                Goal::Write(data) => {
                    let chunk = &data[..data.len().min(WRITE_CHUNK)];
                    let n = loop {
                        match traffic.encrypt(chunk, outgoing) {
                            Ok(n) => break n,
                            Err(EncryptError::InsufficientSize(e)) => {
                                outgoing.resize(e.required_size, 0)
                            }
                            Err(e) => {
                                return Err(TlsError::Tls(rustls::Error::General(alloc::format!(
                                    "{e}"
                                ))));
                            }
                        }
                    };
                    Next::Send {
                        n,
                        written: chunk.len(),
                        done: chunk.len() == data.len(),
                    }
                }
                Goal::Close => match traffic.queue_close_notify(outgoing) {
                    Ok(n) => Next::Send {
                        n,
                        written: 0,
                        done: true,
                    },
                    Err(_) => Next::Done,
                },
            },
            _ => Next::Step,
        };
        if discard > 0 {
            incoming.copy_within(discard..*incoming_len, 0);
            *incoming_len -= discard;
        }
        if let Next::Read = next {
            if *peer_closed {
                return Ok(Next::Done);
            }
            if *incoming_len == incoming.len() {
                incoming.resize(incoming.len() + MAX_RECORD, 0);
            }
        }
        Ok(next)
    }
}

fn done_if(done: bool) -> Next {
    if done { Next::Done } else { Next::Step }
}

/// Does the I/O `next` asks for; true when the goal is met.
async fn io<T: TcpStream, C>(
    tcp: &mut T,
    core: &mut Core<C>,
    next: Next,
    goal: &mut Goal<'_>,
) -> Result<bool, TlsError> {
    match next {
        Next::Step => Ok(false),
        Next::Done => Ok(true),
        Next::Send { n, written, done } => {
            send(tcp, &mut core.queued, &core.outgoing[..n]).await?;
            if let Goal::Write(data) = goal {
                *data = &data[written..];
            }
            Ok(done)
        }
        Next::Read => {
            let n = tcp.read(&mut core.incoming[core.incoming_len..]).await?;
            if n == 0 {
                return match goal {
                    Goal::Read | Goal::Close => {
                        core.peer_closed = true;
                        Ok(true)
                    }
                    _ => Err(TlsError::Eof),
                };
            }
            core.incoming_len += n;
            Ok(false)
        }
    }
}

impl<T: TcpStream, C: Side> TcpStream for TlsStream<T, C> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, NetError> {
        if self.core.plaintext_pos == self.core.plaintext.len() {
            self.core.plaintext.clear();
            self.core.plaintext_pos = 0;
            while self.core.plaintext.is_empty() && !self.core.peer_closed {
                self.drive(Goal::Read).await.map_err(net_error)?;
            }
        }
        let core = &mut *self.core;
        let available = &core.plaintext[core.plaintext_pos..];
        let n = available.len().min(buf.len());
        buf[..n].copy_from_slice(&available[..n]);
        core.plaintext_pos += n;
        Ok(n)
    }

    async fn write_all(&mut self, data: &[u8]) -> Result<(), NetError> {
        self.drive(Goal::Write(data)).await.map_err(net_error)
    }

    /// Sends close_notify, then closes the TCP stream.
    async fn close(&mut self) {
        let _ = self.drive(Goal::Close).await;
        self.tcp.close().await;
    }

    fn remote_addr(&self) -> Option<core::net::SocketAddrV4> {
        self.tcp.remote_addr()
    }
}

async fn send<T: TcpStream>(
    tcp: &mut T,
    queued: &mut Vec<u8>,
    data: &[u8],
) -> Result<(), NetError> {
    if !queued.is_empty() {
        tcp.write_all(queued).await?;
        queued.clear();
    }
    tcp.write_all(data).await
}

fn net_error(e: TlsError) -> NetError {
    match e {
        TlsError::Net(e) => e,
        e => {
            log::warn!("net: TLS: {e:?}");
            NetError::Reset
        }
    }
}
