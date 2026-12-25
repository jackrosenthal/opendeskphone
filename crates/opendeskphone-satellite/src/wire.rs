//! Messages on a stream, each preceded by its length.

use std::io;
use std::net::{IpAddr, SocketAddr};

use buffa::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The largest message: a UDP datagram and what goes with it.
const MAX: usize = 66 * 1024;

fn invalid(e: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

pub async fn write<M: Message>(io: &mut (impl AsyncWrite + Unpin), m: &M) -> io::Result<()> {
    let body = m.encode_to_vec();
    let mut frame = Vec::with_capacity(body.len() + 4);
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&body);
    io.write_all(&frame).await?;
    io.flush().await
}

pub async fn read<M: Message + Default>(io: &mut (impl AsyncRead + Unpin)) -> io::Result<M> {
    let len = io.read_u32().await? as usize;
    if len > MAX {
        return Err(invalid("a message is too long"));
    }
    let mut body = vec![0; len];
    io.read_exact(&mut body).await?;
    M::decode_from_slice(&body).map_err(invalid)
}

pub fn address_bytes(ip: IpAddr) -> Vec<u8> {
    match ip.to_canonical() {
        IpAddr::V4(a) => a.octets().to_vec(),
        IpAddr::V6(a) => a.octets().to_vec(),
    }
}

pub fn address(bytes: &[u8]) -> Option<IpAddr> {
    if let Ok(a) = <[u8; 4]>::try_from(bytes) {
        return Some(a.into());
    }
    <[u8; 16]>::try_from(bytes).ok().map(IpAddr::from)
}

pub fn socket_address(ip: &[u8], port: u32) -> Option<SocketAddr> {
    Some(SocketAddr::new(address(ip)?, port.try_into().ok()?))
}
