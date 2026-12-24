//! The firmware package for the recovery program of a phone's boot loader,
//! which fetches the package by TFTP and installs it.

use std::io;
use std::net::{IpAddr, SocketAddrV4};
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll, ready};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use bytes::Bytes;
use opendeskphone_state::FirmwareVersion;
use sha2::{Digest, Sha256};
use tftp_rs::handler::{Handler, HandlerError, ReadRequest, WriteRequest};
use tftp_rs::server::ServerConfig;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::family::{Device, Family, Net, Progress};
use crate::migrate::{NoUpload, from_the_phone};
use crate::odp::OpenDeskPhone;
use crate::serve::local_address_for;

/// How long the phone may take to ask for the package, and from the last
/// progress of the transfer until the new firmware answers.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const POLL: Duration = Duration::from_secs(1);

/// The server, which stops when dropped.
pub struct Server {
    pub address: SocketAddrV4,
    pub size: u32,
    pub sha256: [u8; 32],
    file: String,
    /// The bytes of the package read for the phone's last request.
    sent: watch::Receiver<Option<usize>>,
    _stop: watch::Sender<bool>,
    tasks: [JoinHandle<()>; 2],
}

impl Drop for Server {
    fn drop(&mut self) {
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}

impl Server {
    /// Serves `package` to `device` as `file`, e.g., `B10.zip`, on the
    /// address of the interface that reaches `device`.
    pub fn start(device: IpAddr, file: String, package: Bytes) -> anyhow::Result<Server> {
        let local = local_address_for(device)
            .with_context(|| format!("finding the local address that reaches {device}"))?;
        let IpAddr::V4(local) = local else {
            bail!("the recovery takes the firmware over IPv4 only, and the phone is at {device}");
        };
        let socket =
            std::net::UdpSocket::bind((local, 0)).context("binding the recovery's TFTP server")?;
        let address = SocketAddrV4::new(local, socket.local_addr()?.port());
        let (size, sha256) = (package.len().try_into()?, Sha256::digest(&package).into());
        let (sending, sent) = watch::channel(None);
        let (stop, stopped) = watch::channel(false);
        let (transfers, mut log) = mpsc::unbounded_channel();
        let files = Files {
            device,
            file: file.clone(),
            package,
            sending,
        };
        let config = ServerConfig {
            enable_write: false,
            ..ServerConfig::default()
        };
        let serve = tokio::spawn(async move {
            if let Err(e) =
                tftp_rs::server::run_with_socket(socket, files, transfers, stopped, config).await
            {
                log::warn!("the recovery's TFTP server: {e:#}");
            }
        });
        let log = tokio::spawn(async move {
            while let Some(e) = log.recv().await {
                log::debug!("TFTP: {e:?}");
            }
        });
        log::info!("{device}: serving {file} to the recovery on TFTP {address}");
        Ok(Server {
            address,
            size,
            sha256,
            file,
            sent,
            _stop: stop,
            tasks: [serve, log],
        })
    }

    /// Follows the recovery on `device` until the phone runs `version`,
    /// which the answer repeats.
    pub async fn installed(
        &mut self,
        net: &Net,
        device: &Device,
        version: FirmwareVersion,
        progress: &Progress,
        cancel: &CancellationToken,
    ) -> anyhow::Result<String> {
        let target = device.target()?;
        let mut last = None;
        let mut since = Instant::now();
        progress.report("Restarting into the recovery", None);
        loop {
            tokio::select! {
                () = tokio::time::sleep(POLL) => {}
                () = cancel.cancelled() => bail!(
                    "canceled; the phone's recovery waits for {} from a TFTP server at \
                     192.168.0.23",
                    self.file
                ),
            }
            let sent = *self.sent.borrow_and_update();
            if sent != last {
                (last, since) = (sent, Instant::now());
                match sent {
                    Some(sent) if sent < self.size as usize => {
                        let done = sent as f64 / f64::from(self.size);
                        progress.report("Sending the firmware", Some(done));
                    }
                    _ => progress.report("Installing", None),
                }
            }
            if let Some(found) = OpenDeskPhone.detect(net, &target, &[]).await
                && let Some(running) = found.version
                && running.parse() == Ok(version)
            {
                return Ok(running);
            }
            let limit = match last {
                None => REQUEST_TIMEOUT,
                Some(_) => INSTALL_TIMEOUT,
            };
            if since.elapsed() >= limit {
                let minutes = limit.as_secs() / 60;
                return Err(match last {
                    None => anyhow!(
                        "the phone did not ask for the firmware within {minutes} minutes; the \
                         phone's display shows the state of the recovery, which also takes {} \
                         from a TFTP server at 192.168.0.23",
                        self.file
                    ),
                    Some(_) => anyhow!(
                        "the phone did not come back with {} within {minutes} minutes; the \
                         phone's display shows the state of the recovery",
                        version.dotted()
                    ),
                });
            }
        }
    }
}

struct Files {
    device: IpAddr,
    file: String,
    package: Bytes,
    sending: watch::Sender<Option<usize>>,
}

impl Handler for Files {
    type Reader = Sending;
    type Writer = NoUpload;

    async fn read(
        &self,
        request: ReadRequest<'_>,
    ) -> Result<(Self::Reader, Option<u64>), HandlerError> {
        from_the_phone(request.peer, self.device)?;
        if request.filename != self.file {
            return Err(HandlerError::not_found(anyhow!("not offered")));
        }
        let data = io::Cursor::new(self.package.clone());
        let size = self.package.len() as u64;
        let sending = self.sending.clone();
        Ok((Sending { data, sending }, Some(size)))
    }

    async fn write(&self, _: WriteRequest<'_>) -> Result<Self::Writer, HandlerError> {
        Err(HandlerError::access_violation(anyhow!("no uploads")))
    }
}

/// Reads the package, and tells how far the reads are.
struct Sending {
    data: io::Cursor<Bytes>,
    sending: watch::Sender<Option<usize>>,
}

impl AsyncRead for Sending {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        ready!(Pin::new(&mut self.data).poll_read(cx, buf))?;
        self.sending
            .send_replace(Some(self.data.position() as usize));
        Poll::Ready(Ok(()))
    }
}
