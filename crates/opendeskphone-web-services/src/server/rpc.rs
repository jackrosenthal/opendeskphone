//! The unary RPCs: the shared handlers over one request's [`Host`].

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::net::Ipv4Addr;

use buffa::Message;
use embassy_time::{Instant, Timer};
use opendeskphone_config::nvstore::ConfigStore;
use opendeskphone_logs::LogRing;
use opendeskphone_state::{self as st, Command, Reply, Store};
use opendeskphone_web_auth::{Session, Sessions};

use super::{After, App, Auth};
use crate::services::{accounts, auth, config, network, provisioning, status, system};
use crate::{Error, Host, pb};

/// The services an image serves beyond those every image serves (Auth,
/// Status, Network, Config, Logs, Firmware, and System).  An image links
/// only its set's handlers.
pub trait Services {
    /// The recovery image's set.
    const RECOVERY: bool;
    /// Runs the unary RPC `method`; `unimplemented` when the set lacks it.
    async fn unary<H: Host>(h: &H, method: &str, body: &[u8]) -> Result<Vec<u8>, Error>;
}

/// The application's set: AccountsService and ProvisioningService.
pub struct Application;

impl Services for Application {
    const RECOVERY: bool = false;

    async fn unary<H: Host>(h: &H, method: &str, body: &[u8]) -> Result<Vec<u8>, Error> {
        macro_rules! call {
            ($f:path) => {
                reply($f(h, Message::decode_from_slice(body)?).await?)
            };
        }
        Ok(match method {
            "AccountsService/ListAccounts" => call!(accounts::list_accounts),
            "AccountsService/SetAccounts" => call!(accounts::set_accounts),
            "AccountsService/ClearLocalAccounts" => call!(accounts::clear_local_accounts),
            "AccountsService/Reregister" => call!(accounts::reregister),
            "ProvisioningService/GetProvisioning" => call!(provisioning::get_provisioning),
            "ProvisioningService/StartProvisioning" => call!(provisioning::start_provisioning),
            "ProvisioningService/SelectUser" => call!(provisioning::select_user),
            "ProvisioningService/Reprovision" => call!(provisioning::reprovision),
            "ProvisioningService/ForgetProvisioning" => call!(provisioning::forget_provisioning),
            "ProvisioningService/SkipProvisioning" => call!(provisioning::skip_provisioning),
            _ => return Err(Error::unimplemented()),
        })
    }
}

/// The recovery image's set, which has no accounts or provisioning.
pub struct Recovery;

impl Services for Recovery {
    const RECOVERY: bool = true;

    async fn unary<H: Host>(_: &H, _: &str, _: &[u8]) -> Result<Vec<u8>, Error> {
        Err(Error::unimplemented())
    }
}

fn reply<M: Message>(m: M) -> Vec<u8> {
    m.encode_to_vec()
}

/// Runs the unary RPC `method` ("Service/Method") on `body`.
pub async fn unary<A: App>(r: &Rpc<'_, A>, method: &str, body: &[u8]) -> Result<Vec<u8>, Error> {
    macro_rules! call {
        ($f:path) => {
            reply($f(r, Message::decode_from_slice(body)?).await?)
        };
    }
    Ok(match method {
        "AuthService/Login" => call!(auth::login),
        "AuthService/Logout" => call!(auth::logout),
        "AuthService/GetSession" => call!(auth::get_session),
        "AuthService/ChangePassword" => call!(auth::change_password),
        "StatusService/GetStatus" => call!(status::get_status),
        "NetworkService/GetNetwork" => call!(network::get_network),
        "NetworkService/SetNetworkSettings" => call!(network::set_network_settings),
        "ConfigService/ListSettings" => call!(config::list_settings),
        "ConfigService/SetSettings" => call!(config::set_settings),
        "LogsService/GetLogs" => call!(system::get_logs),
        "FirmwareService/GetFirmware" => call!(system::get_firmware),
        "FirmwareService/InstallFirmware" => call!(system::install_firmware),
        "FirmwareService/DiscardUpload" => call!(system::discard_upload),
        "FirmwareService/ConfirmTrial" => call!(system::confirm_trial),
        "FirmwareService/Rollback" => call!(system::rollback),
        "SystemService/GetMetricsEnabled" => call!(system::get_metrics_enabled),
        "SystemService/SetMetricsEnabled" => call!(system::set_metrics_enabled),
        "SystemService/Reboot" => call!(system::reboot),
        "SystemService/FactoryReset" => call!(system::factory_reset),
        _ => return A::Services::unary(r, method, body).await,
    })
}

/// Marks a firmware update under way in the store.
pub fn update_started(store: &Store) {
    log::info!("web: receiving firmware");
    store.update::<st::Update, _>(|u| {
        u.phase = st::UpdatePhase::Receiving { percent: 0 };
        u.incoming_version = String::new();
    });
}

/// Records the end of a firmware upload in the store: idle once the image
/// waits for its install.
pub fn update_received(store: &Store, result: &Result<(String, bool), Error>) {
    store.update::<st::Update, _>(|u| match result {
        Ok((version, _)) => {
            log::info!("web: firmware {version} received");
            u.phase = st::UpdatePhase::Idle;
        }
        Err(e) => {
            log::warn!("web: firmware upload failed: {}", e.message);
            u.phase = st::UpdatePhase::Failed(e.message.clone());
        }
    });
}

/// Records how a firmware install ended in the store.
pub fn update_ended(store: &Store, result: &Result<String, Error>) {
    store.update::<st::Update, _>(|u| match result {
        Ok(version) => {
            log::info!("web: firmware {version} installed");
            u.phase = st::UpdatePhase::Complete;
            u.incoming_version = version.clone();
        }
        Err(e) => {
            log::warn!("web: firmware update failed: {}", e.message);
            u.phase = st::UpdatePhase::Failed(e.message.clone());
        }
    });
}

/// One request, as the handlers' [`Host`].
pub struct Rpc<'a, A> {
    pub app: &'a A,
    pub auth: &'a Auth,
    pub peer: Ipv4Addr,
    /// The request's session, when the request has a valid one.
    pub session: Option<Session>,
    pub set_cookie: RefCell<Option<String>>,
    pub after: Cell<After>,
    pub upload: &'a RefCell<Option<pb::UploadedFirmware>>,
}

impl<A: App> Host for Rpc<'_, A> {
    type Peer = Ipv4Addr;
    const RECOVERY: bool = A::Services::RECOVERY;

    fn store(&self) -> &Store {
        self.app.store()
    }

    fn peer(&self) -> Ipv4Addr {
        self.peer
    }

    fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    fn sessions<R>(&self, f: impl FnOnce(&mut Sessions<Ipv4Addr>, u64) -> R) -> R {
        self.auth.sessions(f)
    }

    fn set_cookie(&self, cookie: String) {
        self.set_cookie.replace(Some(cookie));
    }

    fn secure(&self) -> bool {
        true
    }

    fn fill_random(&self, buf: &mut [u8]) {
        self.app.fill_random(buf)
    }

    async fn sleep_ms(&self, ms: u64) {
        Timer::after_millis(ms).await
    }

    /// Reboots and factory resets wait until the response is sent.
    async fn command(&self, command: Command) -> Result<Reply, Error> {
        match command {
            Command::Reboot { .. } => self.after.set(After::Reboot(super::REQUESTED)),
            Command::FactoryReset => self.after.set(After::FactoryReset),
            command => return self.app.command(command).await,
        }
        Ok(Reply::Done)
    }

    fn read_settings<R>(&self, f: impl FnOnce(&ConfigStore, u64) -> R) -> R {
        self.app.read_settings(f)
    }

    async fn change<R: Send + 'static>(
        &self,
        apply: bool,
        f: impl FnOnce(&mut ConfigStore) -> Result<R, Error> + Send + 'static,
    ) -> Result<(R, u64), Error> {
        self.app.change(apply, f).await
    }

    /// [`App::change`] has applied them.
    fn reconfigure_network(&self) {}

    fn uptime_secs(&self) -> u64 {
        Instant::now().as_secs()
    }

    fn uploaded_firmware(&self) -> Option<pb::UploadedFirmware> {
        self.upload.borrow().clone()
    }

    /// Reboots into the image once the response is sent.
    async fn install_upload(&self, id: &str) -> Result<(), Error> {
        let up = self
            .upload
            .borrow_mut()
            .take_if(|u| u.upload_id == id)
            .ok_or_else(system::upload_expired)?;
        let result = self.app.install_upload().await.map(|()| up.version);
        update_ended(self.store(), &result);
        if result.is_ok() {
            self.after.set(After::Reboot(super::INSTALLED));
        }
        result.map(drop)
    }

    async fn discard_upload(&self, id: &str) {
        let up = self.upload.borrow_mut().take_if(|u| u.upload_id == id);
        if up.is_some() {
            self.app.discard_upload().await;
        }
    }

    fn setting_choices(&self, id: &str) -> Vec<pb::SettingChoice> {
        self.app.setting_choices(id)
    }

    fn logs(&self) -> &LogRing {
        self.app.logs()
    }

    fn fxs_lines(&self) -> Vec<pb::FxsLineStatus> {
        self.app.fxs_lines()
    }

    fn memory_kib(&self) -> Option<(u32, u32)> {
        self.app.memory_kib()
    }

    fn user_agent(&self) -> Option<String> {
        self.app.user_agent()
    }

    fn subsystems(&self) -> &'static [st::Subsystem] {
        self.app.subsystems()
    }

    fn health(&self) -> Option<Vec<st::SubsystemHealth>> {
        self.app.health()
    }
}
