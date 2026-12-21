//! What the web server asks of the recovery: firmware uploads go into a
//! slot as they arrive, or a stock firmware file into memory, and are
//! committed when the user installs them.  Settings are read-only.

use std::cell::RefCell;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use embassy_time::with_timeout;
use opendeskphone_config::nvstore::ConfigStore;
use opendeskphone_hal::Mtd;
use opendeskphone_platform::TcpStream;
use opendeskphone_state::{Command, Model, Reply, Store};
use opendeskphone_tls::ServerTlsStream;
use opendeskphone_update::{ChunkReader, Fault, Options, Staged, UpdateError, Updater, slots};
use opendeskphone_web_services::server::{App, Recovery as Services};
use opendeskphone_web_services::{Code, Error, metrics};
use tokio::sync::mpsc;

use crate::data::Volumes;
use crate::net::Threads;

/// The update lock's directory.
pub const OWN_DIR: &str = "/tmp/opendeskphone";
const HANDSHAKE_TIMEOUT: embassy_time::Duration = embassy_time::Duration::from_secs(20);
/// Upload chunks in flight to the updater's thread.
const CHUNKS: usize = 8;
const CHUNK: usize = 16 * 1024;

pub type Flash = Arc<Mutex<Box<dyn Mtd>>>;

pub struct Recovery {
    pub store: Store,
    pub flash: Flash,
    pub model: Model,
    pub cmdline: String,
    pub dry_run: bool,
    pub volumes: Volumes,
    pub settings: RefCell<ConfigStore>,
    pub tls: Option<Arc<rustls::ServerConfig>>,
    pub staged: RefCell<Option<Staged>>,
}

impl Recovery {
    /// Runs `f` on an updater, on a blocking thread; the updater takes an
    /// image for another model with `allow_other_model`.
    async fn update<R: Send + 'static>(
        &self,
        allow_other_model: bool,
        f: impl FnOnce(&mut Updater<'_>) -> R + Send + 'static,
    ) -> Result<R, Error> {
        let flash = self.flash.clone();
        let (store, model, cmdline) = (self.store.clone(), self.model, self.cmdline.clone());
        let options = Options {
            dry_run: self.dry_run,
            allow_other_model,
            ..Default::default()
        };
        tokio::task::spawn_blocking(move || {
            let mut mtd = flash.lock().unwrap_or_else(|p| p.into_inner());
            // The runtime feeds the watchdog while the updater runs here.
            let mut updater = Updater::new(mtd.as_mut(), model, &cmdline, Path::new(OWN_DIR))
                .options(options)
                .store(store)
                .watchdog(|| {});
            f(&mut updater)
        })
        .await
        .map_err(|e| Error::new(Code::Internal, format!("the updater failed: {e}")))
    }

    /// On an Edge B or a VVX, returns the phone to stock with the stock firmware file
    /// that a slot staged, if any, and restarts into stock.
    pub async fn return_staged(&self) {
        // Restarting while the flash is held keeps a waiting upload from
        // writing over stock's UBI.
        let returned = self
            .update(false, |u| match u.return_staged() {
                Ok(Some(version)) => {
                    log::info!("returned to stock {version}; restarting into stock");
                    restart()
                }
                Ok(None) => Ok(()),
                Err(e) => Err(e.to_string()),
            })
            .await;
        if let Ok(Err(e)) | Err(Error { message: e, .. }) = returned {
            log::error!("the return to stock: {e}");
        }
    }

    async fn flash<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut dyn Mtd) -> R + Send + 'static,
    ) -> Result<R, Error> {
        let flash = self.flash.clone();
        tokio::task::spawn_blocking(move || {
            f(flash.lock().unwrap_or_else(|p| p.into_inner()).as_mut())
        })
        .await
        .map_err(|e| Error::new(Code::Internal, format!("the flash thread failed: {e}")))
    }
}

/// An update's failure: a client error for a refused image.
fn update_error(e: UpdateError) -> Error {
    let code = match e.fault() {
        Fault::Image => Code::InvalidArgument,
        Fault::Refusal => Code::FailedPrecondition,
        Fault::Phone => Code::Internal,
    };
    Error::new(code, e.to_string())
}

/// Writes what is on disk, and restarts the phone.
pub fn restart() -> ! {
    rustix::fs::sync();
    if let Err(e) = rustix::system::reboot(rustix::system::RebootCommand::Restart) {
        log::error!("reboot: {e}");
    }
    // The kernel restarts when init ends (`panic=` on the command line).
    std::process::exit(1)
}

impl App for Recovery {
    type Tls<T: TcpStream> = ServerTlsStream<T>;
    type Services = Services;

    async fn tls<T: TcpStream>(&self, tcp: T) -> Option<ServerTlsStream<T>> {
        let accept = ServerTlsStream::accept(tcp, self.tls.clone()?, &Threads);
        with_timeout(HANDSHAKE_TIMEOUT, accept).await.ok()?.ok()
    }

    fn store(&self) -> &Store {
        &self.store
    }

    fn fill_random(&self, buf: &mut [u8]) {
        getrandom::fill(buf).expect("the kernel's random numbers")
    }

    async fn command(&self, command: Command) -> Result<Reply, Error> {
        match command {
            Command::RequestRecovery => {
                self.flash(|mtd| slots::request_recovery(mtd))
                    .await?
                    .map_err(|e| Error::new(Code::Internal, e.to_string()))?;
                Ok(Reply::Done)
            }
            _ => Err(Error::unimplemented()),
        }
    }

    fn read_settings<R>(&self, f: impl FnOnce(&ConfigStore, u64) -> R) -> R {
        f(&self.settings.borrow(), 0)
    }

    async fn change<R>(
        &self,
        _: bool,
        _: impl FnOnce(&mut ConfigStore) -> Result<R, Error>,
    ) -> Result<(R, u64), Error> {
        Err(Error::new(
            Code::FailedPrecondition,
            "The recovery system does not change settings.",
        ))
    }

    async fn receive_firmware<R: embedded_io_async::Read>(
        &self,
        image: &mut R,
        allow_other_model: bool,
    ) -> Result<(String, bool), Error> {
        self.staged.borrow_mut().take();
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(CHUNKS);
        let staging = self.update(allow_other_model, move |u| {
            u.stage_eff(ChunkReader::new(move || rx.blocking_recv()))
        });
        let feeding = async move {
            let mut buf = vec![0; CHUNK];
            loop {
                match image.read(&mut buf).await {
                    Ok(0) => return Ok(()),
                    Ok(n) => {
                        // A closed channel: the updater stopped, and says why.
                        if tx.send(buf[..n].to_vec()).await.is_err() {
                            return Ok(());
                        }
                    }
                    Err(_) => return Err(Error::new(Code::Aborted, "The upload was cut off.")),
                }
            }
        };
        let (staged, fed) = tokio::join!(staging, feeding);
        let staged = staged?;
        fed?;
        let staged = staged.map_err(update_error)?;
        let result = (staged.version.trim().to_string(), staged.is_stock);
        self.staged.replace(Some(staged));
        Ok(result)
    }

    async fn install_upload(&self) -> Result<(), Error> {
        let staged = self
            .staged
            .borrow_mut()
            .take()
            .ok_or_else(|| Error::new(Code::FailedPrecondition, "Upload an image first."))?;
        let installed = self
            .update(false, move |u| u.commit(&staged))
            .await?
            .map_err(update_error)?;
        log::info!(
            "installed {} {}",
            installed.version.trim(),
            installed.target
        );
        Ok(())
    }

    async fn discard_upload(&self) {
        self.staged.borrow_mut().take();
    }

    async fn scrape(&self) -> metrics::Scrape {
        metrics::Scrape::default()
    }

    async fn reboot(&self, reason: &'static str) {
        log::warn!("restarting: {reason}");
        // The response is on its way out.
        tokio::time::sleep(Duration::from_millis(500)).await;
        restart()
    }

    async fn factory_reset(&self) {
        let volumes = self.volumes;
        match volumes.keep {
            Some(why) => log::warn!("factory reset: {why}; the data volume stays as is"),
            None => match self
                .flash(move |mtd| crate::data::erase(mtd, &volumes))
                .await
            {
                Ok(Ok(())) => log::warn!("factory reset: the data volume is empty"),
                Ok(Err(e)) | Err(Error { message: e, .. }) => log::error!("factory reset: {e}"),
            },
        }
        restart()
    }
}
