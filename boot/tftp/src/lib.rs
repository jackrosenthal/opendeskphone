//! Recovery over TFTP: the fixed addresses that every phone uses
//! ([`Source::default`]), and the download of one file through any UDP
//! socket ([`Udp`]), e.g., smoltcp's.

#![no_std]

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod socket;
#[cfg(test)]
mod tests;

use core::ffi::CStr;
use core::fmt;
use core::net::Ipv4Addr;

use ttftp::client::TransferError;
use ttftp::client::download::{self, BlockReceived};
use ttftp::{ErrorCode, Mode, PACKET_SIZE};

pub const PHONE: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 100);
pub const PREFIX_LEN: u8 = 16;
pub const SERVER: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 23);
pub const PORT: u16 = 69;

/// A server, and the addresses with which the phone reaches the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub phone: Ipv4Addr,
    pub prefix_len: u8,
    pub gateway: Option<Ipv4Addr>,
    pub server: Ipv4Addr,
    pub port: u16,
}

impl Default for Source {
    fn default() -> Self {
        Source {
            phone: PHONE,
            prefix_len: PREFIX_LEN,
            gateway: None,
            server: SERVER,
            port: PORT,
        }
    }
}

/// How long to wait for a packet before sending the request again, for which
/// a server would start another transfer.
const REQUEST_MS: u32 = if cfg!(test) { 100 } else { 1000 };
/// The same for an answer to a block, which a server may take as a sign to
/// send the next block again.
const ANSWER_MS: u32 = REQUEST_MS / 5;
const GIVE_UP_MS: u32 = 10 * REQUEST_MS;

/// A UDP socket that talks to the server.
pub trait Udp {
    type Error;

    fn send(&mut self, port: u16, packet: &[u8]) -> Result<(), Self::Error>;

    /// Waits up to `ms` for a packet from the server: the packet's length
    /// and source port, or `None` when no packet came.  A packet longer
    /// than `buf` is cut.
    fn receive(&mut self, buf: &mut [u8], ms: u32) -> Result<Option<(usize, u16)>, Self::Error>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error<N, S> {
    /// The [`Udp`] failed.
    Net(N),
    /// The server did not answer, or stopped sending.
    NoAnswer,
    /// The server refused the request or gave up.
    Server(ErrorCode),
    /// The server sent something other than TFTP.
    BadPacket,
    /// The request does not fit a packet.
    FileName,
    /// `sink` failed.
    Sink(S),
}

impl<N: fmt::Display, S: fmt::Display> fmt::Display for Error<N, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Net(e) => write!(f, "network: {e}"),
            Error::NoAnswer => f.write_str("no answer from the TFTP server"),
            Error::Server(ErrorCode::FileNotFound) => {
                f.write_str("the TFTP server does not have the file")
            }
            Error::Server(code) => {
                write!(f, "the TFTP server gave up with error {}", *code as u16)
            }
            Error::BadPacket => f.write_str("malformed answer from the TFTP server"),
            Error::FileName => f.write_str("the file name is too long"),
            Error::Sink(e) => e.fmt(f),
        }
    }
}

/// Downloads `file` from the server at `port`, [`PORT`] on a real one, and
/// passes the content to `sink` in order.  The server waits while `sink`
/// runs, for as long as the server's retries last.
pub fn fetch<U: Udp, S>(
    net: &mut U,
    port: u16,
    file: &CStr,
    mut sink: impl FnMut(&[u8]) -> Result<(), S>,
) -> Result<(), Error<U::Error, S>> {
    let mut tx = [0; PACKET_SIZE];
    // A byte more than a packet, so that a longer one fails to parse.
    let mut rx = [0; PACKET_SIZE + 1];
    let (mut state, mut len) =
        download::new(&mut tx, file, Mode::Octect).map_err(|_| Error::FileName)?;
    // The server answers from a port of its own.
    let mut peer = None;
    loop {
        net.send(peer.unwrap_or(port), &tx[..len])
            .map_err(Error::Net)?;
        let wait = if peer.is_some() {
            ANSWER_MS
        } else {
            REQUEST_MS
        };
        let mut waited = 0;
        let mut repeated = false;
        loop {
            let Some((n, from)) = net.receive(&mut rx, wait).map_err(Error::Net)? else {
                waited += wait;
                if waited >= GIVE_UP_MS {
                    return Err(Error::NoAnswer);
                }
                net.send(peer.unwrap_or(port), &tx[..len])
                    .map_err(Error::Net)?;
                continue;
            };
            if *peer.get_or_insert(from) != from {
                continue;
            }
            let mut answer = [0; PACKET_SIZE];
            let (result, answer_len) = state.process(&rx[..n], &mut answer);
            let last = match result {
                Ok(BlockReceived::Intermediate(next, block)) => {
                    sink(block).map_err(Error::Sink)?;
                    state = next;
                    false
                }
                Ok(BlockReceived::Final(block)) => {
                    sink(block).map_err(Error::Sink)?;
                    true
                }
                // An answer to each block that came twice would double every
                // later packet.  A block that came three times shows that
                // the server lost the answer, and may come too often for
                // `receive` to time out.
                Ok(BlockReceived::Retransmission(same)) => {
                    state = same;
                    if repeated {
                        net.send(from, &tx[..len]).map_err(Error::Net)?;
                    }
                    repeated = true;
                    continue;
                }
                Err(TransferError::Peer(e)) => return Err(Error::Server(e.code)),
                Err(_) => return Err(Error::BadPacket),
            };
            (tx, len) = (answer, answer_len.unwrap_or(0));
            if last {
                return net.send(from, &tx[..len]).map_err(Error::Net);
            }
            break;
        }
    }
}
