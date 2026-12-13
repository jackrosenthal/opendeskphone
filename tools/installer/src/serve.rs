//! A small HTTP server for devices that fetch their firmware from the
//! installer.

use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, RwLock};

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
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

type Files = Arc<RwLock<HashMap<String, Bytes>>>;

struct Listener {
    files: Files,
    addr: SocketAddr,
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
    pub url: String,
    path: String,
    listener: Arc<Listener>,
}

impl Drop for Offer {
    fn drop(&mut self) {
        self.listener.files.write().unwrap().remove(&self.path);
    }
}

impl FileServer {
    /// Serves `data` at `path` (e.g., `/ht502fw.bin`) on `port`, 0 for any
    /// free port, on the address of the interface that reaches `device`.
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
        listener.files.write().unwrap().insert(path.into(), data);
        let host = match listener.addr.ip() {
            IpAddr::V6(v6) => format!("[{v6}]"),
            v4 => v4.to_string(),
        };
        Ok(Offer {
            url: format!("http://{host}:{}{path}", listener.addr.port()),
            path: path.into(),
            listener,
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
    log::info!("serving files on {bound}");
    let files = Files::default();
    let served = files.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, peer)) = tcp.accept().await else {
                continue;
            };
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
    });
    Ok(Listener {
        files,
        addr: bound,
        task,
    })
}

fn respond(files: &Files, peer: SocketAddr, req: &Request<Incoming>) -> Response<Full<Bytes>> {
    let status = |s: StatusCode| {
        let mut r = Response::new(Full::new(Bytes::new()));
        *r.status_mut() = s;
        r
    };
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return status(StatusCode::METHOD_NOT_ALLOWED);
    }
    let Some(data) = files.read().unwrap().get(req.uri().path()).cloned() else {
        log::info!(
            "{peer} asked for {}, which is not offered",
            req.uri().path()
        );
        return status(StatusCode::NOT_FOUND);
    };
    log::info!("{peer} fetches {} ({} bytes)", req.uri().path(), data.len());
    let len = data.len();
    let body = if req.method() == Method::HEAD {
        Bytes::new()
    } else {
        data
    };
    let mut r = Response::new(Full::new(body));
    r.headers_mut().insert(CONTENT_LENGTH, len.into());
    r.headers_mut()
        .insert(CONTENT_TYPE, "application/octet-stream".parse().unwrap());
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serves_offered_files() {
        let server = FileServer::default();
        let local = IpAddr::from([127, 0, 0, 1]);
        let offer = server
            .offer(local, 0, "/fw.bin", Bytes::from_static(b"image"))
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

        let other = offer.url.replace("/fw.bin", "/other.bin");
        let r = client.get(&other).send().await.unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::NOT_FOUND);

        let url = offer.url.clone();
        drop(offer);
        let r = client.get(&url).send().await.unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::NOT_FOUND);
    }
}
