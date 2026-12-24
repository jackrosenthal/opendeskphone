use std::io;
use std::net::UdpSocket;
use std::string::String;
use std::vec::Vec;

use tftp_rs::handler::FsHandler;
use tftp_rs::server::{ServerConfig, run_with_socket};
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, watch};

use super::*;
use crate::socket::Socket;

/// A TFTP server on loopback with one file, `phone.zip`.
struct Server {
    port: u16,
    _dir: tempfile::TempDir,
    _stop: watch::Sender<bool>,
    _runtime: Runtime,
}

fn serve(content: &[u8]) -> Server {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("phone.zip"), content).unwrap();
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = socket.local_addr().unwrap().port();
    let (stop, stopped) = watch::channel(false);
    let runtime = Runtime::new().unwrap();
    runtime.spawn(run_with_socket(
        socket,
        FsHandler::new(dir.path().to_path_buf()),
        mpsc::unbounded_channel().0,
        stopped,
        ServerConfig::default(),
    ));
    Server {
        port,
        _dir: dir,
        _stop: stop,
        _runtime: runtime,
    }
}

type Failure = Error<io::Error, String>;

fn get(net: &mut impl Udp<Error = io::Error>, port: u16, file: &CStr) -> Result<Vec<u8>, Failure> {
    let mut got = Vec::new();
    fetch(net, port, file, |b| {
        got.extend_from_slice(b);
        Ok(())
    })?;
    Ok(got)
}

fn content(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

fn socket() -> Socket {
    Socket::new(Ipv4Addr::LOCALHOST).unwrap()
}

#[test]
fn downloads_any_length() {
    // The last is past 65,535 blocks, where the block number wraps.
    for len in [0, 511, 512, 513, 65_537 * 512 + 9] {
        let data = content(len);
        let server = serve(&data);
        let got = get(&mut socket(), server.port, c"phone.zip").unwrap();
        assert!(got == data, "{len} bytes");
    }
}

/// Loses every seventh packet and doubles every fifth, in each direction.
struct Lossy {
    socket: Socket,
    count: u32,
    twice: Option<(Vec<u8>, u16)>,
}

impl Udp for Lossy {
    type Error = io::Error;

    fn send(&mut self, port: u16, packet: &[u8]) -> io::Result<()> {
        self.count += 1;
        if self.count.is_multiple_of(7) {
            return Ok(());
        }
        if self.count.is_multiple_of(5) {
            self.socket.send(port, packet)?;
        }
        self.socket.send(port, packet)
    }

    fn receive(&mut self, buf: &mut [u8], ms: u32) -> io::Result<Option<(usize, u16)>> {
        if let Some((packet, port)) = self.twice.take() {
            buf[..packet.len()].copy_from_slice(&packet);
            return Ok(Some((packet.len(), port)));
        }
        let Some((n, port)) = self.socket.receive(buf, ms)? else {
            return Ok(None);
        };
        self.count += 1;
        if self.count.is_multiple_of(7) {
            return Ok(None);
        }
        if self.count.is_multiple_of(5) {
            self.twice = Some((buf[..n].to_vec(), port));
        }
        Ok(Some((n, port)))
    }
}

#[test]
fn survives_lost_and_doubled_packets() {
    let data = content(20 * 512 + 100);
    let server = serve(&data);
    let mut net = Lossy {
        socket: socket(),
        count: 0,
        twice: None,
    };
    assert_eq!(get(&mut net, server.port, c"phone.zip").unwrap(), data);
}

/// Loses the answer to the first block.
struct LosesAnswer {
    socket: Socket,
    sends: u32,
}

impl Udp for LosesAnswer {
    type Error = io::Error;

    fn send(&mut self, port: u16, packet: &[u8]) -> io::Result<()> {
        self.sends += 1;
        match self.sends {
            2 => Ok(()),
            _ => self.socket.send(port, packet),
        }
    }

    fn receive(&mut self, buf: &mut [u8], ms: u32) -> io::Result<Option<(usize, u16)>> {
        self.socket.receive(buf, ms)
    }
}

#[test]
fn answers_a_server_that_repeats_a_block_quickly() {
    let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = server.local_addr().unwrap().port();
    let data = content(700);
    let blocks = data.clone();
    std::thread::spawn(move || {
        let mut buf = [0; PACKET_SIZE];
        let (_, client) = server.recv_from(&mut buf).unwrap();
        let interval = std::time::Duration::from_millis(u64::from(ANSWER_MS) / 2);
        server.set_read_timeout(Some(interval)).unwrap();
        for (block, number) in blocks.chunks(512).zip(1..) {
            let packet = [&[0, 3, 0, number], block].concat();
            let answered = (0..10).any(|_| {
                server.send_to(&packet, client).unwrap();
                server.recv(&mut buf).is_ok() && buf[..4] == [0, 4, 0, number]
            });
            if !answered {
                return;
            }
        }
    });
    let mut net = LosesAnswer {
        socket: socket(),
        sends: 0,
    };
    assert_eq!(get(&mut net, port, c"phone.zip").unwrap(), data);
}

#[test]
fn reports_why_a_download_failed() {
    let server = serve(&content(5000));
    assert!(matches!(
        get(&mut socket(), server.port, c"other.zip"),
        Err(Error::Server(ErrorCode::FileNotFound))
    ));
    assert!(matches!(
        fetch(&mut socket(), server.port, c"phone.zip", |_| Err("full")),
        Err(Error::Sink("full"))
    ));
    // Bound, and silent.
    let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = silent.local_addr().unwrap().port();
    assert!(matches!(
        get(&mut socket(), port, c"phone.zip"),
        Err(Error::NoAnswer)
    ));
}
