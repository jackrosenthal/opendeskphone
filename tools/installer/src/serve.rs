//! A small HTTP and TFTP server for devices that fetch their firmware from
//! the installer, which tells when a device fetches a file.

use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::StreamExt;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

#[derive(Debug)]
pub enum ServeError {
    /// Binding the port needs privileges the installer does not have.
    Privileged(SocketAddr),
    InUse(SocketAddr),
    /// No local address reaches the device.
    NoRoute(IpAddr, io::Error),
    Bind(SocketAddr, io::Error),
}

impl fmt::Display for ServeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServeError::Privileged(a) => write!(
                f,
                "serving files on {a} needs privileges: port {} is privileged.  Run the \
                 installer as root or Administrator, or on Linux grant it the capability \
                 (sudo setcap cap_net_bind_service=+ep odp-installer).",
                a.port()
            ),
            ServeError::InUse(a) => write!(f, "{a} is in use by another program"),
            ServeError::NoRoute(d, e) => write!(f, "no local address reaches {d}: {e}"),
            ServeError::Bind(a, e) => write!(f, "binding {a}: {e}"),
        }
    }
}

impl std::error::Error for ServeError {}

/// A request for an offered file, or for another file in its directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fetch {
    /// `sent` of the file's `total` bytes have gone to `peer`.
    Sending {
        peer: IpAddr,
        sent: usize,
        total: usize,
    },
    /// The whole file has gone to `peer`.
    Sent { peer: IpAddr },
    /// `peer` asked for `path`, which is not offered.
    Missing { peer: IpAddr, path: String },
}

struct Entry {
    data: Bytes,
    fetches: mpsc::UnboundedSender<Fetch>,
}

type Files = Arc<RwLock<HashMap<String, Entry>>>;

struct Listener {
    files: Files,
    addr: SocketAddr,
    tftp: SocketAddr,
    task: JoinHandle<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Listeners by the address they were asked for, each shared by every
/// file offered on it.
#[derive(Default)]
pub struct FileServer {
    listeners: Mutex<HashMap<SocketAddr, Arc<Listener>>>,
}

/// A file being served; dropping the offer stops serving the file.
pub struct Offer {
    /// Where a device fetches the file over HTTP.
    pub url: String,
    /// Where a device reads the file over TFTP.
    pub tftp: SocketAddr,
    path: String,
    listener: Arc<Listener>,
    sender: mpsc::UnboundedSender<Fetch>,
    fetches: mpsc::UnboundedReceiver<Fetch>,
}

impl Offer {
    /// Waits for the next request for the file, or for another file in its
    /// directory.
    pub async fn fetch(&mut self) -> Fetch {
        self.fetches.recv().await.expect("the offer holds a sender")
    }
}

impl Drop for Offer {
    fn drop(&mut self) {
        let mut files = self.listener.files.write().unwrap();
        if files
            .get(&self.path)
            .is_some_and(|e| e.fetches.same_channel(&self.sender))
        {
            files.remove(&self.path);
        }
    }
}

impl FileServer {
    /// Serves `data` at `path` (e.g., `/odp/ht502fw.bin`) over HTTP and TFTP
    /// on `port`, 0 for any free port, on the address of the interface that
    /// reaches `device`.  TFTP answers on another free port when no datagram
    /// can be read on `port`.
    pub async fn offer(
        &self,
        device: IpAddr,
        port: u16,
        path: &str,
        data: Bytes,
    ) -> Result<Offer, ServeError> {
        let local = local_address_for(device).map_err(|e| ServeError::NoRoute(device, e))?;
        let wanted = SocketAddr::new(local, port);
        let existing = self.listeners.lock().unwrap().get(&wanted).cloned();
        let listener = match existing {
            Some(l) => l,
            None => {
                let l = Arc::new(listen(wanted).await?);
                self.listeners
                    .lock()
                    .unwrap()
                    .entry(wanted)
                    .or_insert(l)
                    .clone()
            }
        };
        let (sender, fetches) = mpsc::unbounded_channel();
        let entry = Entry {
            data,
            fetches: sender.clone(),
        };
        listener.files.write().unwrap().insert(path.into(), entry);
        let host = match listener.addr.ip() {
            IpAddr::V6(v6) => format!("[{v6}]"),
            v4 => v4.to_string(),
        };
        Ok(Offer {
            url: format!("http://{host}:{}{path}", listener.addr.port()),
            tftp: listener.tftp,
            path: path.into(),
            listener,
            sender,
            fetches,
        })
    }
}

/// The local address that packets to `device` leave from.  Connecting a
/// UDP socket sends nothing; it only picks the route.
pub fn local_address_for(device: IpAddr) -> io::Result<IpAddr> {
    let any: SocketAddr = match device {
        IpAddr::V4(_) => ([0, 0, 0, 0], 0).into(),
        IpAddr::V6(_) => (std::net::Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let socket = std::net::UdpSocket::bind(any)?;
    socket.connect((device, 9))?;
    Ok(socket.local_addr()?.ip())
}

async fn listen(addr: SocketAddr) -> Result<Listener, ServeError> {
    let tcp = TcpListener::bind(addr).await.map_err(|e| match e.kind() {
        io::ErrorKind::PermissionDenied if addr.port() < 1024 => ServeError::Privileged(addr),
        io::ErrorKind::AddrInUse => ServeError::InUse(addr),
        _ => ServeError::Bind(addr, e),
    })?;
    let bound = tcp.local_addr().map_err(|e| ServeError::Bind(addr, e))?;
    let (udp, tftp) = listen_tftp(bound).await?;
    log::info!("serving files on {bound}, and over TFTP on {tftp}");
    let files = Files::default();
    let served = files.clone();
    let task = tokio::spawn(async move {
        // A device's TFTP client sends read requests and acknowledgments, which are short.
        let mut packet = [0; 1024];
        let mut readings: HashMap<SocketAddr, Reading> = HashMap::new();
        loop {
            tokio::select! {
                accepted = tcp.accept() => {
                    if let Ok((stream, peer)) = accepted {
                        let files = served.clone();
                        tokio::spawn(async move {
                            let service = hyper::service::service_fn(move |req| {
                                let files = files.clone();
                                async move { Ok::<_, Infallible>(respond(&files, peer, &req)) }
                            });
                            if let Err(e) = hyper::server::conn::http1::Builder::new()
                                .serve_connection(TokioIo::new(stream), service)
                                .await
                            {
                                log::debug!("file server connection from {peer}: {e}");
                            }
                        });
                    }
                }
                received = udp.recv_from(&mut packet) => {
                    if let Ok((len, peer)) = received {
                        readings.retain(|_, r| r.at.elapsed() < READING_IDLE);
                        answer(&udp, &served, &packet[..len], peer, &mut readings).await;
                    }
                }
            }
        }
    });
    Ok(Listener {
        files,
        addr: bound,
        tftp,
        task,
    })
}

async fn listen_tftp(http: SocketAddr) -> Result<(UdpSocket, SocketAddr), ServeError> {
    if let Ok(udp) = UdpSocket::bind(http).await {
        return Ok((udp, http));
    }
    let any = SocketAddr::new(http.ip(), 0);
    let udp = UdpSocket::bind(any)
        .await
        .map_err(|e| ServeError::Bind(any, e))?;
    let bound = udp.local_addr().map_err(|e| ServeError::Bind(any, e))?;
    Ok((udp, bound))
}

/// A TFTP read in progress: the file and the last block sent.
struct Reading {
    data: Bytes,
    fetches: mpsc::UnboundedSender<Fetch>,
    block: u16,
    at: Instant,
}

/// What a TFTP client falls back to when the server agrees to no option.
const BLOCK: usize = 512;
/// A read is forgotten once its reader has been quiet this long.
const READING_IDLE: Duration = Duration::from_secs(60);
/// TFTP's answer to a read request for a file that is not offered.
const NOT_FOUND: &[u8] = b"\x00\x05\x00\x01File not found\x00";

/// Answers a TFTP packet: a read request sends the first block of the file,
/// and the acknowledgment of a block sends the next.
async fn answer(
    udp: &UdpSocket,
    files: &Files,
    packet: &[u8],
    peer: SocketAddr,
    readings: &mut HashMap<SocketAddr, Reading>,
) {
    let Some([hi, lo]) = packet.first_chunk::<2>() else {
        return;
    };
    match u16::from_be_bytes([*hi, *lo]) {
        1 => {
            let name = packet[2..]
                .split(|byte| *byte == 0)
                .next()
                .unwrap_or_default();
            let path = String::from_utf8_lossy(name);
            let entry = {
                let files = files.read().unwrap();
                files
                    .get(&*path)
                    .map(|e| (e.data.clone(), e.fetches.clone()))
            };
            let Some((data, fetches)) = entry else {
                missing(files, peer.ip(), &path);
                let _ = udp.send_to(NOT_FOUND, peer).await;
                return;
            };
            log::info!("{peer} reads {path} over TFTP ({} bytes)", data.len());
            // A read request again is a reader whose first block went missing.
            let mut reading = Reading {
                data,
                fetches,
                block: 0,
                at: Instant::now(),
            };
            send_block(udp, &mut reading, peer).await;
            readings.insert(peer, reading);
        }
        4 => {
            let Some([hi, lo]) = packet[2..].first_chunk::<2>() else {
                return;
            };
            let block = u16::from_be_bytes([*hi, *lo]);
            let Some(reading) = readings.get_mut(&peer) else {
                return;
            };
            if reading.block != block {
                return;
            }
            reading.at = Instant::now();
            if usize::from(block) * BLOCK < reading.data.len() {
                send_block(udp, reading, peer).await;
            } else {
                readings.remove(&peer);
            }
        }
        _ => {}
    }
}

async fn send_block(udp: &UdpSocket, reading: &mut Reading, peer: SocketAddr) {
    reading.block = reading.block.wrapping_add(1);
    let start = usize::from(reading.block.wrapping_sub(1)) * BLOCK;
    let end = (start + BLOCK).min(reading.data.len());
    let mut packet = Vec::with_capacity(4 + end - start);
    packet.extend_from_slice(&3u16.to_be_bytes());
    packet.extend_from_slice(&reading.block.to_be_bytes());
    packet.extend_from_slice(&reading.data[start..end]);
    let total = reading.data.len();
    let _ = reading.fetches.send(Fetch::Sending {
        peer: peer.ip(),
        sent: end,
        total,
    });
    if end == total {
        let _ = reading.fetches.send(Fetch::Sent { peer: peer.ip() });
    }
    let _ = udp.send_to(&packet, peer).await;
}

fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Tells the offers in the directory of `path` that `peer` asked for it.
fn missing(files: &Files, peer: IpAddr, path: &str) {
    log::info!("{peer} asked for {path}, which is not offered");
    let files = files.read().unwrap();
    for (offered, e) in files.iter() {
        if directory(offered) == directory(path) {
            let _ = e.fetches.send(Fetch::Missing {
                peer,
                path: path.into(),
            });
        }
    }
}

fn respond(
    files: &Files,
    peer: SocketAddr,
    req: &Request<Incoming>,
) -> Response<BoxBody<Bytes, Infallible>> {
    let status = |s: StatusCode| {
        let mut r = Response::new(Full::new(Bytes::new()).boxed());
        *r.status_mut() = s;
        r
    };
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return status(StatusCode::METHOD_NOT_ALLOWED);
    }
    let path = req.uri().path();
    let entry = {
        let files = files.read().unwrap();
        files.get(path).map(|e| (e.data.clone(), e.fetches.clone()))
    };
    let Some((data, fetches)) = entry else {
        missing(files, peer.ip(), path);
        return status(StatusCode::NOT_FOUND);
    };
    let total = data.len();
    log::info!("{peer} fetches {path} ({total} bytes)");
    let body = if req.method() == Method::HEAD {
        Full::new(Bytes::new()).boxed()
    } else {
        const CHUNK: usize = 64 * 1024;
        let peer = peer.ip();
        let mut sent = 0;
        let chunks = (0..total).step_by(CHUNK).map(move |start| {
            let end = (start + CHUNK).min(total);
            data.slice(start..end)
        });
        let stream = futures::stream::iter(chunks).map(move |chunk| {
            sent += chunk.len();
            let _ = fetches.send(Fetch::Sending { peer, sent, total });
            if sent == total {
                let _ = fetches.send(Fetch::Sent { peer });
            }
            Ok::<_, Infallible>(Frame::data(chunk))
        });
        BodyExt::boxed(StreamBody::new(stream))
    };
    let mut r = Response::new(body);
    r.headers_mut().insert(CONTENT_LENGTH, total.into());
    r.headers_mut()
        .insert(CONTENT_TYPE, "application/octet-stream".parse().unwrap());
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads `path` from the TFTP server as a client that names no option
    /// does; answers the file with its number of blocks, or the error code.
    async fn tftp(server: SocketAddr, path: &str) -> Result<(usize, Vec<u8>), u16> {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        udp.connect(server).await.unwrap();
        let mut request = 1u16.to_be_bytes().to_vec();
        request.extend_from_slice(format!("{path}\0octet\0").as_bytes());
        udp.send(&request).await.unwrap();
        let mut file = Vec::new();
        for block in 1.. {
            let mut packet = [0; 4 + BLOCK];
            let (len, _) = udp.recv_from(&mut packet).await.unwrap();
            let (kind, number) = (
                u16::from_be_bytes([packet[0], packet[1]]),
                u16::from_be_bytes([packet[2], packet[3]]),
            );
            if kind == 5 {
                return Err(number);
            }
            assert_eq!(kind, 3, "the answer's kind: 3 is a block of data");
            assert_eq!(number, block, "the blocks come in order");
            file.extend_from_slice(&packet[4..len]);
            let mut ack = 4u16.to_be_bytes().to_vec();
            ack.extend_from_slice(&number.to_be_bytes());
            udp.send(&ack).await.unwrap();
            // The last block is short; an empty file's only block is empty.
            if len < packet.len() {
                return Ok((block as usize, file));
            }
        }
        unreachable!("a TFTP read ends with a short block")
    }

    #[tokio::test]
    async fn serves_offered_files() {
        let server = FileServer::default();
        let local = IpAddr::from([127, 0, 0, 1]);
        let mut offer = server
            .offer(local, 0, "/odp/fw.bin", Bytes::from_static(b"image"))
            .await
            .unwrap();
        let client = reqwest::Client::new();
        let body = client
            .get(&offer.url)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(&body[..], b"image");
        assert_eq!(
            offer.fetch().await,
            Fetch::Sending {
                peer: local,
                sent: 5,
                total: 5
            }
        );
        assert_eq!(offer.fetch().await, Fetch::Sent { peer: local });

        let other = offer.url.replace("/fw.bin", "/other.bin");
        let r = client.get(&other).send().await.unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::NOT_FOUND);
        assert_eq!(
            offer.fetch().await,
            Fetch::Missing {
                peer: local,
                path: "/odp/other.bin".into()
            }
        );

        // TFTP answers on the HTTP port, and reports as HTTP does.
        assert!(
            offer
                .url
                .contains(&format!(":{}/odp/fw.bin", offer.tftp.port()))
        );
        assert_eq!(
            tftp(offer.tftp, "/odp/fw.bin").await,
            Ok((1, b"image".to_vec()))
        );
        assert_eq!(
            offer.fetch().await,
            Fetch::Sending {
                peer: local,
                sent: 5,
                total: 5
            }
        );
        assert_eq!(offer.fetch().await, Fetch::Sent { peer: local });
        assert_eq!(tftp(offer.tftp, "/odp/none.bin").await, Err(1));
        assert_eq!(
            offer.fetch().await,
            Fetch::Missing {
                peer: local,
                path: "/odp/none.bin".into()
            }
        );

        let url = offer.url.clone();
        drop(offer);
        let r = client.get(&url).send().await.unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn serves_whole_blocks_and_empty_files_over_tftp() {
        let server = FileServer::default();
        let local = IpAddr::from([127, 0, 0, 1]);
        let data = Bytes::from(
            (0..3 * BLOCK as u16 + 1)
                .map(|i| i as u8)
                .collect::<Vec<_>>(),
        );
        let offer = server
            .offer(local, 0, "/t/file", data.clone())
            .await
            .unwrap();
        let mut empty = server
            .offer(local, 0, "/t/empty", Bytes::new())
            .await
            .unwrap();
        assert_eq!(empty.tftp, offer.tftp);
        assert_eq!(tftp(offer.tftp, "/t/file").await, Ok((4, data.to_vec())));
        assert_eq!(tftp(empty.tftp, "/t/empty").await, Ok((1, Vec::new())));
        assert_eq!(
            empty.fetch().await,
            Fetch::Sending {
                peer: local,
                sent: 0,
                total: 0
            }
        );
        assert_eq!(empty.fetch().await, Fetch::Sent { peer: local });
    }
}
