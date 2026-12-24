//! The flash side of a provisioned firmware update, over
//! `opendeskphone-update`.

use crate::fetch::{Receiver, io_message};
use crate::firmware::{FirmwareInstaller, ImageChecksum, ImageInfo, InstallError};
use embedded_io_async::Read;
use opendeskphone_hal::Mtd;
use opendeskphone_state::{Command, Model, Store};
use opendeskphone_update::slots::{self, SlotFamily};
use opendeskphone_update::{UpdateError, Updater, bank, ctrl, edge_b, t5x, vvx};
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

/// A slot's firmware image in the terms of [`ImageChecksum`]: the first
/// four bytes of each component's SHA-256, big-endian, as its CRC.
fn slot_checksum(image: &slots::SlotImage) -> Result<ImageChecksum, String> {
    let crc = |sha: &[u8; 32]| u32::from_be_bytes([sha[0], sha[1], sha[2], sha[3]]);
    let size = |n: u64| u32::try_from(n).map_err(|_| format!("an image of {n} bytes"));
    Ok(ImageChecksum {
        kernel_crc: crc(&image.kernel_sha256),
        kernel_size: size(image.kernel_size)?,
        rootfs_crc: crc(&image.rootfs_sha256),
        rootfs_size: size(image.rootfs_size)?,
    })
}

/// A stock firmware file in the terms of [`ImageChecksum`]: the first eight
/// bytes of `hash`, big-endian, as the CRCs, and the file's size as both
/// sizes.  The hash is the MD5 that an Edge B's file has in the header, or
/// the SHA-256 of the header of a Yealink T5's.
fn stock_checksum(hash: &[u8], size: u32) -> ImageChecksum {
    let word = |at: usize| u32::from_be_bytes(hash[at..at + 4].try_into().unwrap());
    ImageChecksum {
        kernel_crc: word(0),
        kernel_size: size,
        rootfs_crc: word(4),
        rootfs_size: size,
    }
}

/// What [`dpma_proto::firmware::Image::read`] reads of an `.eff` file, a
/// D80's included.
const PEEK_LEN: usize = 676 + 512;

/// What is read of a slot's image: room for a firmware package's manifest,
/// and a stock firmware file's header.
const SLOT_PEEK_LEN: usize = 4096;

/// More than the program before the manifest in a Yealink T5's `.rom` has.
const MANIFEST_OFFSET_MAX: usize = 4 << 20;

/// Installs through the updater: into the bank or slot that is not
/// running, with a trial boot, or for the recovery: a D80's image, and an
/// Edge B's stock firmware file, which returns the phone to stock.  A
/// Yealink T5's stock firmware file goes into the bank that is not running.
pub struct MtdInstaller {
    mtd: Arc<Mutex<Box<dyn Mtd>>>,
    model: Model,
    cmdline: String,
    own_dir: PathBuf,
    store: Store,
    feed_watchdog: fn(),
    /// The running slot's image, once read: a slot does not change
    /// while it runs.
    slot_image: tokio::sync::OnceCell<ImageChecksum>,
}

impl MtdInstaller {
    /// `cmdline` is the kernel command line (`/proc/cmdline`), which tells
    /// the running bank or slot; `own_dir` is `/nvdata/opendeskphone`,
    /// where the trial-boot record lives; and `feed_watchdog` feeds the
    /// watchdog while an Edge B writes mtd0.
    pub fn new(
        mtd: Arc<Mutex<Box<dyn Mtd>>>,
        model: Model,
        cmdline: String,
        own_dir: PathBuf,
        store: Store,
        feed_watchdog: fn(),
    ) -> Self {
        MtdInstaller {
            mtd,
            model,
            cmdline,
            own_dir,
            store,
            feed_watchdog,
            slot_image: tokio::sync::OnceCell::new(),
        }
    }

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

    /// The running slot's image.  A phone with kernel slots has no `ctrl`,
    /// and nothing records what a slot holds, so the slot is read and
    /// hashed.
    async fn slot_image(&self) -> Result<ImageChecksum, String> {
        let running = slots::running(self.model, &self.cmdline).ok_or(
            "the kernel command line names no slot or bank: the loader did not start this kernel",
        )?;
        let mtd = self.mtd.clone();
        let read = || async move {
            let image = tokio::task::spawn_blocking(move || {
                let mut mtd = mtd.lock().map_err(|_| "flash lock poisoned".to_string())?;
                slots::running_image(mtd.as_mut(), &running).map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())??;
            slot_checksum(&image)
        };
        self.slot_image.get_or_try_init(read).await.copied()
    }

    /// What the start of a firmware package, or of a stock firmware file,
    /// says.
    fn slot_peek(&self, head: &[u8]) -> Result<ImageInfo, String> {
        let phone = self.model.name();
        if SlotFamily::of(self.model) == Some(SlotFamily::EdgeB) && edge_b::is_stock_file(head) {
            let file = edge_b::stock_info(head).map_err(|e| e.to_string())?;
            return Ok(ImageInfo {
                // A stock file names no model: the updater compares the
                // file's preloader with the phone's.
                model: phone.into(),
                sum: stock_checksum(&file.md5, file.size),
                version: file.version,
            });
        }
        if SlotFamily::of(self.model) == Some(SlotFamily::T5x) && t5x::is_stock_file(head) {
            let file = t5x::stock_info(head, phone).map_err(|e| e.to_string())?;
            return Ok(ImageInfo {
                model: phone.into(),
                sum: stock_checksum(&file.sha256, file.size),
                version: file.version,
            });
        }
        let variant = match SlotFamily::of(self.model) {
            Some(SlotFamily::Vvx) => {
                let mut mtd = self
                    .mtd
                    .lock()
                    .map_err(|_| "flash lock poisoned".to_string())?;
                vvx::variant(mtd.as_mut())
            }
            _ => "",
        };
        let p = slots::package_info(self.model, head, variant).map_err(|e| e.to_string())?;
        Ok(ImageInfo {
            // A package names every model it installs on.
            model: match p.models.iter().any(|m| m == phone) {
                true => phone.into(),
                false => p.models.join(", "),
            },
            version: p.version,
            sum: slot_checksum(&p.image)?,
        })
    }
}

/// Reads as much of `buf` as `image` has.
async fn read_full<R: Read>(image: &mut R, buf: &mut [u8]) -> Result<usize, String> {
    let mut len = 0;
    while len < buf.len() {
        match image.read(&mut buf[len..]).await.map_err(io_message)? {
            0 => break,
            n => len += n,
        }
    }
    Ok(len)
}

impl FirmwareInstaller for MtdInstaller {
    async fn installed(&self) -> Result<Vec<ImageChecksum>, String> {
        match SlotFamily::of(self.model) {
            Some(_) => Ok(vec![self.slot_image().await?]),
            None => Ok(vec![self.running_image()?]),
        }
    }

    async fn peek<R: Read>(&self, image: &mut R) -> Result<ImageInfo, String> {
        let slotted = SlotFamily::of(self.model).is_some();
        let mut head = vec![0; if slotted { SLOT_PEEK_LEN } else { PEEK_LEN }];
        let mut len = read_full(image, &mut head).await?;
        if SlotFamily::of(self.model) == Some(SlotFamily::T5x) {
            let offset = t5x::manifest_offset(&head[..len]).min(MANIFEST_OFFSET_MAX);
            head.resize(offset + SLOT_PEEK_LEN, 0);
            len += read_full(image, &mut head[len..]).await?;
        }
        if slotted {
            return self.slot_peek(&head[..len]);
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
        let (mtd, model, cmdline, own_dir, store, feed_watchdog) = (
            self.mtd.clone(),
            self.model,
            self.cmdline.clone(),
            self.own_dir.clone(),
            self.store.clone(),
            self.feed_watchdog,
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
                .watchdog(feed_watchdog)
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
