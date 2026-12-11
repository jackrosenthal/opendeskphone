//! `Net` over the host's sockets, on one address of the host, so several
//! simulators share the host with the same ports (127.0.0.2, 127.0.0.3,
//! and so on).

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, ToSocketAddrs};
use std::time::{SystemTime, UNIX_EPOCH};

use embassy_time::Timer;
use opendeskphone_platform::{Net, NetConfig, NetError, Service, TcpStream, UdpSocket};

pub struct HostNet {
    pub ip: Ipv4Addr,
    /// Where the web UI's port 80 listens on the host.
    pub web_port: u16,
    /// Where the web UI's port 443 listens on the host.
    pub https_port: u16,
    listeners: RefCell<HashMap<u16, TcpListener>>,
}

impl HostNet {
    pub fn new(ip: Ipv4Addr, web_port: u16, https_port: u16) -> Self {
        HostNet {
            ip,
            web_port,
            https_port,
            listeners: RefCell::default(),
        }
    }
}

pub struct HostUdp(std::net::UdpSocket);

pub struct HostTcp(std::net::TcpStream);

/// Polls a non-blocking socket call until it does not block.
async fn poll<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    loop {
        match f() {
            Err(e) if e.kind() == ErrorKind::WouldBlock => Timer::after_millis(1).await,
            r => return r,
        }
    }
}

impl UdpSocket for HostUdp {
    async fn send_to(&self, data: &[u8], to: SocketAddrV4) -> Result<(), NetError> {
        poll(|| self.0.send_to(data, to))
            .await
            .map(|_| ())
            .map_err(|_| NetError::NoRoute)
    }

    async fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddrV4), NetError> {
        loop {
            match poll(|| self.0.recv_from(buf)).await {
                Ok((n, SocketAddr::V4(from))) => return Ok((n, from)),
                Ok(_) => {}
                Err(_) => return Err(NetError::Reset),
            }
        }
    }

    fn local_addr(&self) -> SocketAddrV4 {
        match self.0.local_addr() {
            Ok(SocketAddr::V4(a)) => a,
            _ => SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0),
        }
    }
}

impl TcpStream for HostTcp {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, NetError> {
        poll(|| self.0.read(buf)).await.map_err(|_| NetError::Reset)
    }

    async fn write_all(&mut self, mut data: &[u8]) -> Result<(), NetError> {
        while !data.is_empty() {
            let n = poll(|| self.0.write(data))
                .await
                .map_err(|_| NetError::Reset)?;
            data = &data[n..];
        }
        Ok(())
    }

    async fn close(&mut self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }

    fn remote_addr(&self) -> Option<SocketAddrV4> {
        match self.0.peer_addr() {
            Ok(SocketAddr::V4(a)) => Some(a),
            _ => None,
        }
    }
}

fn nonblocking(s: std::net::TcpStream) -> Result<HostTcp, NetError> {
    s.set_nonblocking(true).map_err(|_| NetError::Reset)?;
    let _ = s.set_nodelay(true);
    Ok(HostTcp(s))
}

impl Net for &'static HostNet {
    type Udp = HostUdp;
    type Tcp = HostTcp;

    async fn config(&self) -> NetConfig {
        NetConfig {
            address: self.ip,
            prefix_len: 8,
            gateway: None,
            dns: heapless::Vec::new(),
            ntp: None,
            tftp_server_name: None,
        }
    }

    fn link_up(&self) -> bool {
        true
    }

    fn udp_bind(&self, port: u16) -> Result<HostUdp, NetError> {
        let s = std::net::UdpSocket::bind((self.ip, port)).map_err(|e| match e.kind() {
            ErrorKind::AddrInUse => NetError::Refused,
            _ => NetError::NoMemory,
        })?;
        s.set_nonblocking(true).map_err(|_| NetError::NoMemory)?;
        Ok(HostUdp(s))
    }

    async fn tcp_connect(&self, to: SocketAddrV4) -> Result<HostTcp, NetError> {
        // Blocking: loopback connects at once or fails.
        let s = std::net::TcpStream::connect(to).map_err(|_| NetError::Refused)?;
        nonblocking(s)
    }

    async fn tcp_accept(&self, port: u16) -> Result<HostTcp, NetError> {
        let port = match port {
            80 => self.web_port,
            443 => self.https_port,
            p => p,
        };
        if !self.listeners.borrow().contains_key(&port) {
            let l = TcpListener::bind((self.ip, port)).map_err(|_| NetError::Refused)?;
            l.set_nonblocking(true).map_err(|_| NetError::Refused)?;
            self.listeners.borrow_mut().insert(port, l);
        }
        loop {
            let r = self.listeners.borrow()[&port].accept();
            match r {
                Ok((s, _)) => return nonblocking(s),
                Err(e) if e.kind() == ErrorKind::WouldBlock => Timer::after_millis(5).await,
                Err(_) => return Err(NetError::Reset),
            }
        }
    }

    async fn resolve(&self, name: &str) -> Result<Ipv4Addr, NetError> {
        (name, 0)
            .to_socket_addrs()
            .map_err(|_| NetError::NotFound)?
            .find_map(|a| match a {
                SocketAddr::V4(a) => Some(*a.ip()),
                _ => None,
            })
            .ok_or(NetError::NotFound)
    }

    async fn browse(&self, _: &str, _: embassy_time::Duration) -> heapless::Vec<Service, 4> {
        heapless::Vec::new()
    }

    fn unix_time(&self) -> Option<u64> {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs())
    }
}
