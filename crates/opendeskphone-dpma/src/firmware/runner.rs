//! Fetching and installing provisioned firmware, and the record of what
//! was tried.

use super::{ImageChecksum, Provisioned, entries, select};
use crate::ConfigSink;
use crate::fetch::{self, Connect, Receiver};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;
use dpma_proto::config::Firmware;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::Timer;
use embedded_io_async::{ErrorType, Read};
use opendeskphone_config::nvstore::FirmwareAttempt;
#[cfg(feature = "phone")]
use opendeskphone_state::Calls;
use opendeskphone_state::{Command, NoticeLevel, Store, Update, UpdatePhase};

/// What the start of an image says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageInfo {
    pub model: String,
    pub version: String,
    pub sum: ImageChecksum,
}

/// Why an installation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallError {
    /// The image was refused before anything was written (wrong model,
    /// not a firmware image).
    Refused(String),
    /// Reading the image or writing flash failed; nothing was committed.
    Failed(String),
}

impl core::fmt::Display for InstallError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            InstallError::Refused(m) | InstallError::Failed(m) => f.write_str(m),
        }
    }
}

/// The flash side of a firmware update, for provisioned firmware and for
/// uploads alike.
pub trait FirmwareInstaller {
    /// The images a provisioned image need not replace: the running one,
    /// and on some devices those installed beside it.  An error means the
    /// running image cannot be known (RAM boot, no valid record).  With an
    /// empty list every provisioned image is installed, e.g., to repair
    /// what an installation writes besides the image.
    async fn installed(&self) -> Result<Vec<ImageChecksum>, String>;
    /// Reads the start of an image and says what it is; the caller then
    /// drops the stream, which ends the transfer.
    async fn peek<R: Read>(&self, image: &mut R) -> Result<ImageInfo, String>;
    /// Installs the image read from `image` for the next boot and returns
    /// its version.  On error the running firmware stays the one that
    /// boots.
    async fn install<R: Read>(&self, image: &mut R) -> Result<String, InstallError>;
    /// Boots the installed image, once that cuts no call short.
    async fn reboot(&self, reason: String);
}

/// No installer: provisioned firmware is only reported.
pub enum NoInstaller {}

impl FirmwareInstaller for NoInstaller {
    async fn installed(&self) -> Result<Vec<ImageChecksum>, String> {
        match *self {}
    }
    async fn peek<R: Read>(&self, _: &mut R) -> Result<ImageInfo, String> {
        match *self {}
    }
    async fn install<R: Read>(&self, _: &mut R) -> Result<String, InstallError> {
        match *self {}
    }
    async fn reboot(&self, _: String) {
        match *self {}
    }
}

/// Identity and timing for the runner.
#[derive(Clone, Debug)]
pub struct Policy {
    /// Model name as in the configuration and the image (`D60`).
    pub model: String,
    /// Running version, provisioning form (`3_0_0`); for the User-Agent
    /// and for messages.
    pub running: String,
    /// Colon-separated lowercase MAC, for `%%MAC_ADDRESS%%` in URLs.
    pub mac: String,
    /// Append the MAC to the download User-Agent (stock
    /// `send_mac_with_useragent`).
    pub mac_in_user_agent: bool,
    /// Wait before retrying a server that answered 503, and how often.
    pub busy_retry: Duration,
    pub busy_retries: u32,
    /// How often to look whether calls have ended.
    pub call_poll: Duration,
    /// Pause between a finished installation and the reboot.
    pub reboot_delay: Duration,
}

impl Policy {
    pub fn new(model: &str, running: &str, mac: &str) -> Self {
        Policy {
            model: model.to_string(),
            running: running.to_string(),
            mac: mac.to_string(),
            mac_in_user_agent: false,
            busy_retry: Duration::from_secs(30),
            busy_retries: 4,
            call_poll: Duration::from_secs(2),
            reboot_delay: Duration::from_secs(3),
        }
    }

    pub fn user_agent(&self) -> String {
        user_agent(
            &self.model,
            &self.running,
            self.mac_in_user_agent.then_some(self.mac.as_str()),
        )
    }
}

/// A firmware download's User-Agent, `Digium-<model>/<version>[/<MAC>]`,
/// as `curl_update_firmware` sends it.
pub fn user_agent(model: &str, version: &str, mac: Option<&str>) -> String {
    let mut ua = format!("Digium-{model}/{version}");
    if let Some(mac) = mac {
        ua.push('/');
        ua.push_str(&mac.replace(':', "").to_ascii_uppercase());
    }
    ua
}

/// The image last tried, kept in the provisioning record across boots: the
/// loop guard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub sum: ImageChecksum,
    /// It was written and selected, and the device rebooted into it.
    pub installed: bool,
    /// Why it is not tried again.
    pub note: String,
}

impl Attempt {
    /// The attempt the provisioning record holds.
    pub fn load<S: ConfigSink + ?Sized>(sink: &S) -> Option<Attempt> {
        let p = sink.provisioning()?;
        let a = p.firmware_attempt.as_option()?;
        Some(Attempt {
            sum: a.checksum.parse().ok()?,
            installed: a.installed,
            note: a.note.clone(),
        })
    }

    /// Keeps `attempt` in the provisioning record, or forgets the one
    /// there.
    pub fn store<S: ConfigSink + ?Sized>(sink: &S, attempt: Option<&Attempt>) {
        sink.update_provisioning(&mut |p| {
            p.firmware_attempt = attempt
                .map(|a| FirmwareAttempt {
                    checksum: a.sum.to_string(),
                    installed: a.installed,
                    note: a.note.clone(),
                    ..Default::default()
                })
                .into();
        });
    }
}

/// How a check ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The configuration provisions no image for this model, or the
    /// provisioned image is installed.
    Keep,
    /// Installed; the reboot has been requested.
    Installed(ImageChecksum),
    /// The provisioned image is one that already failed to install, or
    /// was installed without becoming the running image.
    GaveUp(String),
    /// A checksum could not be obtained (running or provisioned): no
    /// update; the next check looks again.
    Unknown(String),
    /// The download broke off; nothing was committed and the image is not
    /// held against the server.
    Failed(String),
}

/// A stream that remembers whether the transport failed under it, and how
/// much it read, to tell a broken download from a bad image.
struct Tracked<'a, R> {
    inner: &'a mut R,
    broke: bool,
    read: u64,
}

impl<R: Read> ErrorType for Tracked<'_, R> {
    type Error = R::Error;
}

impl<R: Read> Read for Tracked<'_, R> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, R::Error> {
        let n = self
            .inner
            .read(buf)
            .await
            .inspect_err(|_| self.broke = true)?;
        self.read += n as u64;
        Ok(n)
    }
}

struct Peek<'a, I>(&'a I);

impl<I: FirmwareInstaller> Receiver for Peek<'_, I> {
    type Output = Result<ImageInfo, String>;
    async fn receive<R: Read>(self, body: &mut R) -> Self::Output {
        self.0.peek(body).await
    }
}

/// An installation's result, and whether the image is to blame for a
/// failure: not when the transfer broke, or when nothing was read.
pub struct Installation {
    pub result: Result<String, InstallError>,
    pub image_at_fault: bool,
}

/// Installs a download with [`FirmwareInstaller::install`].
pub struct Install<'a, I>(pub &'a I);

impl<I: FirmwareInstaller> Receiver for Install<'_, I> {
    type Output = Installation;
    async fn receive<R: Read>(self, body: &mut R) -> Installation {
        let mut tracked = Tracked {
            inner: body,
            broke: false,
            read: 0,
        };
        let result = self.0.install(&mut tracked).await;
        Installation {
            result,
            image_at_fault: !tracked.broke && tracked.read > 0,
        }
    }
}

/// Runs the firmware checks that `orders` ask for, beside the state
/// machine.  After an installation the device reboots: no check follows.
pub(crate) async fn job<C, I, S>(
    store: &Store,
    policy: Policy,
    net: &C,
    installer: Option<&I>,
    sink: &S,
    orders: &Signal<NoopRawMutex, Vec<Firmware>>,
) where
    C: Connect,
    I: FirmwareInstaller,
    S: ConfigSink + ?Sized,
{
    loop {
        let firmwares = orders.wait().await;
        let Some(installer) = installer else {
            log::debug!("dpma: no firmware updater; provisioned firmware is not acted on");
            continue;
        };
        let runner = Runner {
            store,
            policy: policy.clone(),
            net,
            installer,
            sink,
        };
        if let Outcome::Installed(_) = runner.run(&firmwares).await {
            core::future::pending::<()>().await;
        }
    }
}

/// The pieces a check needs.
pub struct Runner<'a, C, I, S: ?Sized> {
    pub store: &'a Store,
    pub policy: Policy,
    pub net: &'a C,
    pub installer: &'a I,
    /// Holds the attempt record ([`Attempt`]).
    pub sink: &'a S,
}

fn secs(d: Duration) -> embassy_time::Duration {
    embassy_time::Duration::from_millis(d.as_millis() as u64)
}

impl<C, I, S> Runner<'_, C, I, S>
where
    C: Connect,
    I: FirmwareInstaller,
    S: ConfigSink + ?Sized,
{
    /// Checks a configuration's firmware entries and, when they provision
    /// an image that is not installed, downloads and installs it and
    /// requests the reboot.
    pub async fn run(&self, firmwares: &[Firmware]) -> Outcome {
        let (firmwares, public) = entries(firmwares);
        let Some(provisioned) = select(&firmwares, &public, &self.policy.model) else {
            return Outcome::Keep;
        };
        let outcome = self.check(&provisioned).await;
        match &outcome {
            Outcome::Unknown(why) => log::warn!("dpma: provisioned firmware not checked: {why}"),
            Outcome::GaveUp(why) => log::error!("dpma: {why}"),
            _ => {}
        }
        outcome
    }

    /// GETs `url` into `receiver`; stock waits and retries a server that
    /// says 503.
    async fn fetch<F: Receiver>(
        &self,
        url: &str,
        receiver: impl Fn() -> F,
    ) -> Result<F::Output, String> {
        let p = &self.policy;
        let ua = p.user_agent();
        let mut tries = 0;
        loop {
            match fetch::get(self.net, url, &ua, receiver()).await {
                Ok(out) => return Ok(out),
                Err(e) if e.status == Some(503) && tries < p.busy_retries => {
                    tries += 1;
                    log::info!(
                        "dpma: firmware server busy; retry {tries} in {:?}",
                        p.busy_retry
                    );
                    Timer::after(secs(p.busy_retry)).await;
                }
                Err(e) => return Err(e.message),
            }
        }
    }

    fn same(&self) -> Outcome {
        // Running what is provisioned: the guard has nothing to remember.
        if Attempt::load(self.sink).is_some() {
            Attempt::store(self.sink, None);
        }
        Outcome::Keep
    }

    async fn check(&self, provisioned: &Provisioned) -> Outcome {
        let p = &self.policy;
        let installed = match self.installer.installed().await {
            Ok(sums) => sums,
            Err(e) => {
                return Outcome::Unknown(format!("the running image's checksum is not known: {e}"));
            }
        };
        // A checksum in the entry settles "same" without touching the URL.
        if provisioned.checksum.is_some_and(|c| installed.contains(&c)) {
            return self.same();
        }
        let mut last = String::from("no URL");
        for url in &provisioned.urls {
            let url = url.replace("%%MAC_ADDRESS%%", &p.mac);
            let info = match self.fetch(&url, || Peek(self.installer)).await {
                Ok(Ok(info)) => info,
                Ok(Err(e)) | Err(e) => {
                    log::warn!("dpma: cannot read the firmware header at {url}: {e}");
                    last = format!("{url}: {e}");
                    continue;
                }
            };
            if installed.contains(&info.sum) {
                if provisioned.checksum.is_some() {
                    log::warn!(
                        "dpma: the entry's checksum does not describe the image at {url}; the image is installed"
                    );
                }
                return self.same();
            }
            if let Some(a) = Attempt::load(self.sink).filter(|a| a.sum == info.sum) {
                let why = if a.installed {
                    format!(
                        "provisioned firmware {} ({}) was installed but did not become the running image; not installing it again",
                        provisioned.version, info.sum
                    )
                } else {
                    format!(
                        "provisioned firmware {} ({}) failed to install before ({}); not trying it again",
                        provisioned.version, info.sum, a.note
                    )
                };
                return Outcome::GaveUp(why);
            }
            if info.model != p.model {
                let note = format!(
                    "the image is for the {}, this device is a {}",
                    info.model, p.model
                );
                log::error!("dpma: firmware at {url} refused: {note}");
                Attempt::store(
                    self.sink,
                    Some(&Attempt {
                        sum: info.sum,
                        installed: false,
                        note: note.clone(),
                    }),
                );
                return Outcome::GaveUp(note);
            }
            log::info!(
                "dpma: provisioned firmware {} ({}) is not installed; updating",
                provisioned.version,
                info.sum,
            );
            return self.install(&url, &provisioned.version, &info).await;
        }
        Outcome::Unknown(format!(
            "the provisioned image's checksum is not known: {last}"
        ))
    }

    async fn install(&self, url: &str, version: &str, info: &ImageInfo) -> Outcome {
        let p = &self.policy;
        // Never on top of another update, and never during a call; without
        // the Calls topic, the installer's reboot is what waits for calls.
        loop {
            #[cfg(feature = "phone")]
            let calls = !self.store.get::<Calls>().is_idle();
            #[cfg(not(feature = "phone"))]
            let calls = false;
            let busy = calls
                || !matches!(
                    self.store.get::<Update>().phase,
                    UpdatePhase::Idle | UpdatePhase::Complete | UpdatePhase::Failed(_)
                );
            if !busy {
                break;
            }
            Timer::after(secs(p.call_poll)).await;
        }
        self.notice(
            NoticeLevel::Info,
            &format!("Updating firmware to {version}.  Do not unplug the device."),
        );
        self.store.update::<Update, _>(|u| {
            u.incoming_version = info.version.clone();
            u.phase = UpdatePhase::Receiving { percent: 0 };
        });
        let fail = |message: &str| {
            self.store
                .update::<Update, _>(|u| u.phase = UpdatePhase::Failed(message.to_string()));
            self.notice(
                NoticeLevel::Error,
                &format!("Firmware update to {version} failed: {message}."),
            );
        };
        let installation = match self.fetch(url, || Install(self.installer)).await {
            Ok(i) => i,
            Err(e) => {
                fail(&e);
                return Outcome::Failed(e);
            }
        };
        match installation.result {
            Ok(_) => {
                Attempt::store(
                    self.sink,
                    Some(&Attempt {
                        sum: info.sum,
                        installed: true,
                        note: String::new(),
                    }),
                );
                log::info!("dpma: firmware {version} installed; rebooting");
                Timer::after(secs(p.reboot_delay)).await;
                self.installer
                    .reboot(format!("firmware updated to {version} by provisioning"))
                    .await;
                Outcome::Installed(info.sum)
            }
            Err(e) => {
                let message = e.to_string();
                fail(&message);
                if !installation.image_at_fault {
                    log::warn!("dpma: firmware download from {url} broke off: {message}");
                    return Outcome::Failed(message);
                }
                log::error!("dpma: firmware from {url} was not installed: {message}");
                Attempt::store(
                    self.sink,
                    Some(&Attempt {
                        sum: info.sum,
                        installed: false,
                        note: message.clone(),
                    }),
                );
                Outcome::GaveUp(message)
            }
        }
    }

    fn notice(&self, level: NoticeLevel, text: &str) {
        self.store.post(Command::Notify {
            level,
            title: "Firmware".into(),
            text: text.to_string(),
            timeout_ms: if level == NoticeLevel::Info {
                0
            } else {
                30_000
            },
        });
    }
}
