use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use crate::Udp;

/// The standard library's UDP socket, for one download.
pub(crate) struct Socket {
    socket: UdpSocket,
    server: IpAddr,
}

impl Socket {
    pub(crate) fn new(server: Ipv4Addr) -> io::Result<Socket> {
        Ok(Socket {
            socket: UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?,
            server: server.into(),
        })
    }
}

impl Udp for Socket {
    type Error = io::Error;

    fn send(&mut self, port: u16, packet: &[u8]) -> io::Result<()> {
        self.socket
            .send_to(packet, SocketAddr::new(self.server, port))
            .map(|_| ())
    }

    fn receive(&mut self, buf: &mut [u8], ms: u32) -> io::Result<Option<(usize, u16)>> {
        let end = Instant::now() + Duration::from_millis(ms.into());
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.socket.set_read_timeout(Some(left))?;
            match self.socket.recv_from(buf) {
                Ok((n, from)) if from.ip() == self.server => return Ok(Some((n, from.port()))),
                Ok(_) => {}
                Err(e) => match e.kind() {
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted => {}
                    _ => return Err(e),
                },
            }
        }
    }
}
