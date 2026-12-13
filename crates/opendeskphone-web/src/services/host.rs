//! The request context as the [`Host`] of opendeskphone-web-services'
//! handlers.

use super::{COMMAND_TIMEOUT, uploaded_firmware};
use crate::auth::Session;
use crate::http::Ctx;
use crate::rpc::{Code, ConnectError};
use http::{HeaderValue, header};
use opendeskphone_config::nvdata::{WEB_REALM, htdigest_ha1};
use opendeskphone_config::nvstore;
use opendeskphone_state::{Command, CommandError, Reply, Store};
use opendeskphone_web_services::services::command_error;
use opendeskphone_web_services::services::system::upload_expired;
use opendeskphone_web_services::{Error, Host, pb};
use std::net::IpAddr;
use std::time::Duration;

/// A handler's error as a Connect error.
pub(crate) fn connect_error(e: Error) -> ConnectError {
    use opendeskphone_web_services::Code as C;
    let code = match e.code {
        C::Canceled => Code::Canceled,
        C::Unknown => Code::Unknown,
        C::InvalidArgument => Code::InvalidArgument,
        C::DeadlineExceeded => Code::DeadlineExceeded,
        C::NotFound => Code::NotFound,
        C::AlreadyExists => Code::AlreadyExists,
        C::PermissionDenied => Code::PermissionDenied,
        C::ResourceExhausted => Code::ResourceExhausted,
        C::FailedPrecondition => Code::FailedPrecondition,
        C::Aborted => Code::Aborted,
        C::OutOfRange => Code::OutOfRange,
        C::Unimplemented => Code::Unimplemented,
        C::Internal => Code::Internal,
        C::Unavailable => Code::Unavailable,
        C::DataLoss => Code::DataLoss,
        C::Unauthenticated => Code::Unauthenticated,
    };
    ConnectError::new(code, e.message)
}

impl Host for Ctx {
    type Peer = IpAddr;

    fn store(&self) -> &Store {
        &self.app.store
    }

    fn peer(&self) -> IpAddr {
        self.peer
    }

    fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    fn sessions<R>(
        &self,
        f: impl FnOnce(&mut opendeskphone_web_auth::Sessions<IpAddr>, u64) -> R,
    ) -> R {
        self.app.sessions.with(f)
    }

    fn set_cookie(&self, cookie: String) {
        if let Ok(v) = HeaderValue::from_str(&cookie) {
            self.headers.add(header::SET_COOKIE, v);
        }
    }

    fn secure(&self) -> bool {
        self.secure
    }

    fn web_enabled(&self) -> bool {
        self.app.switch.enabled()
    }

    fn capabilities(&self) -> &'static [pb::Capability] {
        use pb::Capability as C;
        // The first only on a model with a serial EHS port.
        const ALL: &[C] = &[
            C::SerialConsole,
            C::FirmwarePolicy,
            C::RenewDhcp,
            C::SetTime,
            C::WebSwitch,
            C::Mcp,
            C::Ssh,
            C::Shell,
            C::Backup,
        ];
        if self.app.store.model().serial_ehs() {
            ALL
        } else {
            &ALL[1..]
        }
    }

    fn fill_random(&self, buf: &mut [u8]) {
        getrandom::fill(buf).expect("the kernel random source");
    }

    async fn sleep_ms(&self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }

    async fn command(&self, command: Command) -> Result<Reply, Error> {
        match tokio::time::timeout(COMMAND_TIMEOUT, self.app.store.send(command)).await {
            Ok(r) => r.map_err(command_error),
            Err(_) => Err(command_error(CommandError::Timeout)),
        }
    }

    fn read_settings<R>(&self, f: impl FnOnce(&nvstore::ConfigStore, u64) -> R) -> R {
        let c = self.app.config.lock().unwrap_or_else(|p| p.into_inner());
        let generation = c.config().generation();
        c.shared().lock(|s| f(s, generation))
    }

    /// Runs off the reactor thread (writes fsync on flash).  With `apply`,
    /// the configuration owner is told to republish.
    async fn change<R: Send + 'static>(
        &self,
        apply: bool,
        f: impl FnOnce(&mut nvstore::ConfigStore) -> Result<R, Error> + Send + 'static,
    ) -> Result<(R, u64), Error> {
        let config = self.app.config.clone();
        let out = tokio::task::spawn_blocking(move || {
            let mut c = config.lock().unwrap_or_else(|p| p.into_inner());
            if apply {
                let (r, view) = c.change(f);
                r.map(|r| (r, view.generation()))
            } else {
                let r = c.shared().lock(f);
                r.map(|r| (r, c.config().generation()))
            }
        })
        .await
        .map_err(|e| {
            Error::new(
                opendeskphone_web_services::Code::Internal,
                format!("configuration task failed: {e}"),
            )
        })??;
        if apply {
            // Nobody handling Config commands (the simulator, early boot)
            // is fine: the write itself has already been merged.
            self.app.store.post(Command::ReloadConfig);
        }
        Ok(out)
    }

    fn stock_digest(&self, user: &str, password: &str) -> Option<String> {
        Some(htdigest_ha1(user, WEB_REALM, password))
    }

    fn uptime_secs(&self) -> u64 {
        self.app.started.elapsed().as_secs()
    }

    fn uploaded_firmware(&self) -> Option<pb::UploadedFirmware> {
        let uploads = self.app.uploads.lock().unwrap();
        uploads.iter().find_map(|(id, u)| {
            u.firmware
                .as_ref()
                .map(|info| uploaded_firmware(id, u.size, info))
        })
    }

    /// Answers when the install ends, which can take minutes; the reboot
    /// follows the answer.
    async fn install_upload(&self, id: &str) -> Result<(), Error> {
        let (path, info) = {
            let uploads = self.app.uploads.lock().unwrap();
            let u = uploads.get(id).ok_or_else(upload_expired)?;
            let info = u.firmware.clone().ok_or_else(upload_expired)?;
            (u.path.to_string_lossy().into_owned(), info)
        };
        let store = self.app.store.clone();
        let reason = format!(
            "firmware updated to {} from the web interface",
            info.version
        );
        // A task of its own, so that the reboot follows even when the
        // browser goes away before the install ends.
        let task = tokio::spawn(async move {
            store
                .send(Command::InstallFirmware {
                    path,
                    allow_stock: info.is_stock,
                })
                .await?;
            store.post(Command::Reboot { reason });
            Ok::<(), CommandError>(())
        });
        task.await
            .map_err(|e| {
                Error::new(
                    opendeskphone_web_services::Code::Internal,
                    format!("firmware install task failed: {e}"),
                )
            })?
            .map_err(command_error)?;
        self.app.uploads.lock().unwrap().remove(id);
        Ok(())
    }

    async fn discard_upload(&self, id: &str) {
        if let Some(u) = self.app.uploads.lock().unwrap().remove(id) {
            if u.firmware.is_some() {
                self.app.firmware.discard(&u.path);
            } else {
                let _ = std::fs::remove_file(&u.path);
            }
        }
    }

    fn metrics_switched(&self, on: bool) {
        self.app.switch.set_metrics(on);
    }
}
