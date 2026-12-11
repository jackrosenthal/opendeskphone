//! The flash side of a provisioned firmware update, over
//! `opendeskphone-update`.

use crate::fetch::{Receiver, io_message};
use crate::firmware::{FirmwareInstaller, ImageChecksum, ImageInfo, InstallError};
use embedded_io_async::Read;
use opendeskphone_hal::Mtd;
use opendeskphone_state::{Command, Model, Store};
use opendeskphone_update::{UpdateError, Updater, bank, ctrl};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// The checksum of the image whose OTA header (or `ctrl` record) is `h`.
pub fn checksum_of(h: &eff::AppHeader) -> ImageChecksum {
    ImageChecksum {
        kernel_crc: h.kernel_crc,
        kernel_size: h.kernel_size,
        rootfs_crc: h.rootfs_crc,
        rootfs_size: h.rootfs_size,
    }
}

/// What [`dpma_proto::firmware::Image::read`] reads of an `.eff` file, a
/// D80's included.
const PEEK_LEN: usize = 676 + 512;

/// Installs through the updater: into the bank that is not running, with a
/// trial boot, or on a D80 for its recovery.
pub struct MtdInstaller {
    pub mtd: Arc<Mutex<Box<dyn Mtd>>>,
    pub model: Model,
    /// The kernel command line (`/proc/cmdline`): which bank is running.
    pub cmdline: String,
    /// `/nvdata/opendeskphone`, where the trial-boot record lives.
    pub own_dir: PathBuf,
    pub store: Store,
}

impl MtdInstaller {
    /// The running bank's header in `ctrl`.  That record is CRC-protected
    /// and is what boot2 itself goes by; this updater writes it only after
    /// reading the whole image back from flash, so it is trusted without
    /// reading 45 MiB of flash at every check.  A D80 has no `ctrl`: its
    /// recovery records the checksum of the image it installed.
    fn running_image(&self) -> Result<ImageChecksum, String> {
        #[cfg(feature = "d80")]
        if self.model.is_touch() {
            let places = opendeskphone_update::d80::Places::for_own_dir(&self.own_dir);
            let checksum = opendeskphone_update::d80::installed(&places)
                .ok_or("the recovery has recorded no image that it installed")?;
            return checksum.parse().map_err(|()| {
                format!(
                    "the recovery's record of the image it installed is not a checksum: {checksum}"
                )
            });
        }
        let mut mtd = self
            .mtd
            .lock()
            .map_err(|_| "flash lock poisoned".to_string())?;
        let parts = mtd.partitions().map_err(|e| e.to_string())?;
        let running = bank::running_bank(&self.cmdline, &parts)
            .ok_or("not running from either firmware bank")?;
        let mut part = mtd.open(ctrl::CTRL_PART).map_err(|e| e.to_string())?;
        let record = ctrl::read(part.as_mut()).map_err(|e| e.to_string())?;
        let header = record.sides[running.index() as usize]
            .header()
            .ok_or("the running bank has no valid header in ctrl")?;
        Ok(checksum_of(&header))
    }
}

impl FirmwareInstaller for MtdInstaller {
    async fn installed(&self) -> Result<Vec<ImageChecksum>, String> {
        Ok(vec![self.running_image()?])
    }

    async fn peek<R: Read>(&self, image: &mut R) -> Result<ImageInfo, String> {
        let mut head = vec![0; PEEK_LEN];
        let mut len = 0;
        while len < head.len() {
            match image.read(&mut head[len..]).await.map_err(io_message)? {
                0 => break,
                n => len += n,
            }
        }
        let image = dpma_proto::firmware::Image::read(&head[..len])?;
        Ok(ImageInfo {
            model: image.model,
            version: image.version,
            sum: image.checksum,
        })
    }

    async fn install<R: Read>(&self, image: &mut R) -> Result<String, InstallError> {
        let (pipe, reader) = pipe();
        let (mtd, model, cmdline, own_dir, store) = (
            self.mtd.clone(),
            self.model,
            self.cmdline.clone(),
            self.own_dir.clone(),
            self.store.clone(),
        );
        // The download goes straight into the spare bank, one erase block
        // at a time (or a D80's nvdata); the updater records the trial when
        // it selects the bank.
        let writer = tokio::task::spawn_blocking(move || {
            let mut mtd = mtd
                .lock()
                .map_err(|_| InstallError::Failed("flash lock poisoned".into()))?;
            Updater::new(mtd.as_mut(), model, &cmdline, &own_dir)
                .store(store)
                .install_eff(reader)
                .map_err(|e| match e {
                    UpdateError::WrongModel { .. } => InstallError::Refused(e.to_string()),
                    other => InstallError::Failed(other.to_string()),
                })
        });
        let ((), installed) = embassy_futures::join::join(pipe.feed(image), writer).await;
        let installed = installed.map_err(|e| InstallError::Failed(e.to_string()))??;
        log::info!(
            "update: installed {} {}",
            installed.version,
            installed.target
        );
        Ok(installed.version)
    }

    async fn reboot(&self, reason: String) {
        self.store.post(Command::Reboot { reason });
    }
}

/// Hands an async stream to blocking code on another thread: the sending
/// end.
pub struct Pipe(tokio::sync::mpsc::Sender<std::io::Result<Vec<u8>>>);

/// The receiving end of a [`Pipe`], for blocking code.
pub struct PipeReader {
    rx: tokio::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    chunk: Vec<u8>,
    pos: usize,
}

/// A pipe with a few chunks of slack; the sender waits when the reader is
/// the slower.
pub fn pipe() -> (Pipe, PipeReader) {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    (
        Pipe(tx),
        PipeReader {
            rx,
            chunk: Vec::new(),
            pos: 0,
        },
    )
}

impl Pipe {
    /// Sends `stream` until it ends, fails, or the reader is gone.
    pub async fn feed<R: Read>(self, stream: &mut R) {
        let mut buf = vec![0; 64 * 1024];
        loop {
            let item = match stream.read(&mut buf).await {
                Ok(0) => return,
                Ok(n) => Ok(buf[..n].to_vec()),
                Err(e) => Err(std::io::Error::other(io_message(e))),
            };
            let end = item.is_err();
            if self.0.send(item).await.is_err() || end {
                return;
            }
        }
    }
}

impl Receiver for Pipe {
    type Output = ();
    async fn receive<R: Read>(self, body: &mut R) {
        self.feed(body).await
    }
}

impl std::io::Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.pos == self.chunk.len() {
            match self.rx.blocking_recv() {
                Some(chunk) => (self.chunk, self.pos) = (chunk?, 0),
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.chunk.len() - self.pos);
        buf[..n].copy_from_slice(&self.chunk[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}
