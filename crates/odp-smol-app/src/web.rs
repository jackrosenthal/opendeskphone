//! The web UI: opendeskphone-web-services' server over a [`Role`], with a
//! self-signed certificate kept in the settings' identity record, which
//! SIP over TLS presents too.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_time::{Duration, Timer, with_timeout};
use embedded_io_async::Read;
use odp_smol_net::tls::server_config;
use opendeskphone_config::nvstore::ConfigStore;
use opendeskphone_logs::LogRing;
use opendeskphone_platform::{Background, Board, TcpStream};
use opendeskphone_state::{Command, Reply, Store, Subsystem, SubsystemHealth};
use opendeskphone_tls::ServerTlsStream;
use opendeskphone_tls::certificate::{Identity, stored_or_new};
use opendeskphone_web_services::server::{self, App};
use opendeskphone_web_services::{Code, Error, pb};
use rustls::ServerConfig;

use crate::Platform;
use crate::base::{Base, Core, Role, change_settings};
use crate::metrics;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

fn failed(message: String) -> Error {
    Error::new(Code::FailedPrecondition, message)
}

/// A role as the web UI and the console drive it.
pub struct Backend<R: Role>(pub &'static R);

impl<R: Role> Backend<R> {
    pub fn store(&self) -> &opendeskphone_config::nvstore::SharedStore<NoopRawMutex> {
        self.0.core().store
    }

    /// Changes the settings with `f`, all or none, and applies what
    /// changed.
    pub async fn change<T, E>(
        &self,
        f: impl FnOnce(&mut ConfigStore) -> Result<T, E>,
    ) -> Result<T, E> {
        change_settings(self.0, f).await
    }

    /// Reboots for `reason`; need not return.
    pub async fn reboot(&self, reason: &str) {
        Timer::after_millis(200).await;
        self.0.core().reboot(reason).await
    }

    /// Erases the settings and reboots for `reason`; need not return.
    pub async fn factory_reset(&self, reason: &str) {
        self.0.core().factory_reset(reason).await
    }
}

/// Serves the web UI; never returns.
pub async fn serve<R: Role>(role: &'static R) {
    let web = Web {
        backend: Backend(role),
    };
    server::serve(&role.core().net, &web).await
}

struct Web<R: Role> {
    backend: Backend<R>,
}

impl<R: Role> Web<R> {
    fn core(&self) -> &'static Core<R::K> {
        self.backend.0.core()
    }
}

impl<K: Base> Core<K> {
    /// The TLS server configuration, made on first use; `None` when no
    /// certificate can be made.
    pub async fn server_config(&self) -> Option<Arc<ServerConfig>> {
        let mut current = self.certificate.lock().await;
        if let Some(config) = current.as_ref() {
            return Some(config.clone());
        }
        let stored = self.store.lock(|s| {
            s.identity().map(|i| Identity {
                key: i.web_key_der.clone(),
                certificate: i.web_certificate_der.clone(),
            })
        });
        let hostname = opendeskphone_state::hostname(self.model, self.board.mac());
        let fill_random = self.fill_random;
        let fill = move |b: &mut [u8]| {
            fill_random(b);
            Ok(())
        };
        let (config, new) = Background::run(self.board, move || {
            stored_or_new(stored.as_ref(), &hostname, fill, |i| {
                server_config(&i.certificate, &i.key).ok()
            })
        })
        .await?;
        if let Some(Identity { key, certificate }) = new {
            self.store.lock(|s| {
                let mut i = s.identity().cloned().unwrap_or_default();
                i.web_key_der = key;
                i.web_certificate_der = certificate;
                i.web_certificate_address.clear();
                s.set_identity(i);
            });
        }
        *current = Some(config.clone());
        Some(config)
    }
}

impl<R: Role> App for Web<R> {
    type Tls<T: TcpStream> = ServerTlsStream<T>;
    type Services = R::Services;

    async fn tls<T: TcpStream>(&self, tcp: T) -> Option<Self::Tls<T>> {
        let config = self.core().server_config().await?;
        with_timeout(
            HANDSHAKE_TIMEOUT,
            ServerTlsStream::accept(tcp, config, self.core().board),
        )
        .await
        .ok()?
        .ok()
    }

    fn store(&self) -> &Store {
        &self.core().state
    }

    fn fill_random(&self, buf: &mut [u8]) {
        (self.core().fill_random)(buf)
    }

    async fn command(&self, command: Command) -> Result<Reply, Error> {
        match command {
            Command::ConfirmTrial => self.core().confirm_trial().await,
            Command::Rollback => self.core().rollback().await,
            command => self.backend.0.command(command).await,
        }
    }

    fn read_settings<T>(&self, f: impl FnOnce(&ConfigStore, u64) -> T) -> T {
        let core = self.core();
        core.store.lock(|s| f(s, core.generation.get()))
    }

    async fn change<T>(
        &self,
        _apply: bool,
        f: impl FnOnce(&mut ConfigStore) -> Result<T, Error>,
    ) -> Result<(T, u64), Error> {
        let r = self.backend.change(f).await?;
        Ok((r, self.core().generation.get()))
    }

    async fn receive_firmware<I: Read>(
        &self,
        image: &mut I,
        // A slot starts only when its header names this board, so another
        // board's image is refused all the same.
        _allow_other_model: bool,
    ) -> Result<(String, bool), Error> {
        self.core().receive(image).await.map_err(failed)
    }

    async fn install_upload(&self) -> Result<(), Error> {
        self.core().install_upload().await.map_err(failed)
    }

    async fn discard_upload(&self) {
        self.core().discard_upload()
    }

    fn setting_choices(&self, id: &str) -> Vec<pb::SettingChoice> {
        match id {
            "region.line_country" => self
                .core()
                .board
                .countries()
                .iter()
                .map(|c| pb::SettingChoice {
                    value: c.code.into(),
                    label: c.name.into(),
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    fn logs(&self) -> &LogRing {
        &crate::LOGS
    }

    fn fxs_lines(&self) -> Vec<pb::FxsLineStatus> {
        self.backend.0.fxs_lines()
    }

    async fn scrape(&self) -> metrics::Scrape {
        let core = self.core();
        let mut s = metrics::Scrape {
            links: core.board.links(),
            process_cpu_ms: core.board.cpu_ms(),
            ..Default::default()
        };
        // No swap, and no cache to reclaim: what is free is available.
        if let Some((used, free)) = core.board.heap() {
            s.memory_total = Some((used + free) as u64);
            s.memory_available = Some(free as u64);
            s.memory_free = Some(free as u64);
        }
        self.backend.0.call_metrics(&mut s);
        s
    }

    fn memory_kib(&self) -> Option<(u32, u32)> {
        let (used, free) = self.core().board.heap()?;
        Some((((used + free) / 1024) as u32, (free / 1024) as u32))
    }

    fn user_agent(&self) -> Option<String> {
        Some(self.backend.0.user_agent())
    }

    fn subsystems(&self) -> &'static [Subsystem] {
        R::SUBSYSTEMS
    }

    fn health(&self) -> Option<Vec<SubsystemHealth>> {
        Some(self.backend.0.health())
    }

    async fn reboot(&self, reason: &'static str) {
        self.backend.reboot(reason).await
    }

    async fn factory_reset(&self) {
        self.backend
            .factory_reset("factory reset from the web interface")
            .await
    }
}
