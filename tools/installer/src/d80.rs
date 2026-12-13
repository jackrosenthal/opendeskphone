//! Digium D80s that run the stock firmware.  Stock installs only images
//! that Digium signed, so the installer migrates the phone
//! ([`opendeskphone_recovery::migrate`]): the installer uploads the kit,
//! and saves the `lan_port_mode` setting that runs the kit, which takes
//! the web login.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use async_trait::async_trait;
use dpma_proto::xml;
use opendeskphone_recovery::migrate::{self, Kit};
use opendeskphone_state::FirmwareVersion;
use reqwest::StatusCode;

use crate::digium::{self, Web};
use crate::family::{CredentialCheck, Device, Family, Install, Login, Net, Progress, Target};

pub struct D80Stock {
    /// How long the phone may go on running the stock firmware after the
    /// setting is saved before the installer restarts the phone.
    pub run_wait: Duration,
}

impl Default for D80Stock {
    fn default() -> Self {
        D80Stock {
            // Stock may run the kit when the setting is saved, or only at
            // the next start; the kit copies the package before restarting
            // the phone.
            run_wait: Duration::from_secs(3 * 60),
        }
    }
}

const ID: &str = "d80";
const UPDATE: &str = "/cgi-bin/update.cgi";
const RESTART: &str = "/cgi-bin/phone_restart.cgi";
/// A page behind the login that changes nothing.
const LOGIN_CHECK: &str = "/firmware/";
/// The longest the migration takes, from the saved setting to Open Desk
/// Phone.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const POLL: Duration = Duration::from_secs(2);

/// The body of `update.cgi` that saves one setting, in the stock settings
/// page's form.
fn setting(id: &str, value: &str) -> String {
    let value = String::from_utf8_lossy(&xml::escape(value.as_bytes())).into_owned();
    format!(r#"<config><setting id="{id}" value="{value}" /></config>"#)
}

/// Where the kit is uploaded: the device's web server.
fn upload_address(device: &Device) -> anyhow::Result<SocketAddr> {
    let url = reqwest::Url::parse(&device.endpoint)?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| anyhow!("{} names no port", device.endpoint))?;
    Ok(SocketAddr::new(device.address, port))
}

/// POSTs to a CGI that answers `<status>1</status>` on success.
async fn call(web: &Web<'_>, path: &str, body: String) -> anyhow::Result<()> {
    let r = web.post(path, body).await?;
    match (r.status, digium::status(&r.body)) {
        (StatusCode::OK, Some(1)) => Ok(()),
        (StatusCode::UNAUTHORIZED, _) => bail!("the phone refused the password"),
        (StatusCode::OK, status) => bail!("the phone answered {status:?}"),
        (code, _) => bail!("HTTP {code}"),
    }
}

#[async_trait]
impl Family for D80Stock {
    fn id(&self) -> &'static str {
        ID
    }

    fn ports(&self) -> &'static [u16] {
        &[80]
    }

    async fn detect(&self, net: &Net, target: &Target, open: &[u16]) -> Option<Device> {
        let stock = digium::probe(net, target, open, None).await?;
        if !stock.is(migrate::MODEL) {
            return None;
        }
        let provisioned =
            digium::check_provisioned(net, &stock.base, migrate::MODEL, &Login::Default).await;
        Some(stock.device(ID, provisioned))
    }

    async fn check_credentials(
        &self,
        net: &Net,
        device: &Device,
        login: &Login,
    ) -> CredentialCheck {
        match Web::new(&net.http, &device.endpoint, login)
            .get(LOGIN_CHECK)
            .await
        {
            Ok(r) if r.status == StatusCode::OK => CredentialCheck::Works(device.clone()),
            Ok(r) if r.status == StatusCode::UNAUTHORIZED => CredentialCheck::Refused,
            Ok(r) => CredentialCheck::Unknown(format!("HTTP {}", r.status)),
            Err(e) => CredentialCheck::Unknown(format!("{e:#}")),
        }
    }

    async fn install(&self, job: Install<'_>) -> anyhow::Result<String> {
        let Install {
            net,
            device,
            login,
            image,
            progress,
            cancel,
            force,
            ..
        } = job;
        let version = digium::image_version(device, image, force)?;
        let addr = upload_address(device)?;
        let web = Web::new(&net.http, &device.endpoint, login);

        progress.report("Building the migration kit", None);
        let data = image.data.clone();
        let kit = tokio::task::spawn_blocking(move || Kit::build(&data))
            .await?
            .map_err(|e| anyhow!("building the migration kit: {e}"))?;
        let upload = {
            let (kit, progress) = (Arc::new(kit), progress.clone());
            progress.report("Uploading", Some(0.0));
            tokio::task::spawn_blocking(move || {
                kit.upload_to(addr, |sent, total| {
                    progress.report("Uploading", Some(sent as f64 / total as f64))
                })
            })
        };
        tokio::select! {
            r = upload => r?.map_err(|e| anyhow!("uploading the migration kit: {e}"))?,
            () = cancel.cancelled() => bail!("canceled"),
        }

        progress.report("Starting the migration", None);
        call(
            &web,
            UPDATE,
            setting("lan_port_mode", migrate::LAN_PORT_MODE),
        )
        .await
        .context("saving lan_port_mode")?;
        tokio::select! {
            r = self.wait(net, device, &web, version, &progress) => r,
            () = cancel.cancelled() => bail!("canceled while the phone installs"),
        }
    }
}

/// Whether the phone has been restarted since the setting was saved.
#[derive(PartialEq)]
enum Restart {
    No,
    Done,
    /// The installer could not restart the phone and asked the user to.
    Asked,
}

impl D80Stock {
    /// Waits until the phone runs Open Desk Phone `version`.  When the
    /// phone goes on running the stock firmware for
    /// [`run_wait`](D80Stock::run_wait), the installer restarts the phone, or
    /// asks the user to.
    async fn wait(
        &self,
        net: &Net,
        device: &Device,
        web: &Web<'_>,
        version: FirmwareVersion,
        progress: &Progress,
    ) -> anyhow::Result<String> {
        let start = Instant::now();
        let mut stock_since = Some(start);
        let mut restart = Restart::No;
        let mut stage = String::new();
        let mut report = |s: String| {
            if s != stage {
                progress.report(s.clone(), None);
                stage = s;
            }
        };
        while start.elapsed() < INSTALL_TIMEOUT {
            tokio::time::sleep(POLL).await;
            if let Some(running) = crate::odp::version_at(net, &device.endpoint).await {
                if running.parse::<FirmwareVersion>().ok() == Some(version) {
                    return Ok(running);
                }
                report(format!("Back, running {running}"));
                stock_since = None;
                continue;
            }
            if !digium::answers(net, &device.endpoint).await {
                stock_since = None;
                if restart == Restart::Asked {
                    restart = Restart::Done;
                }
                report(format!("Installing {}", version.dotted()));
                continue;
            }
            let since = *stock_since.get_or_insert_with(Instant::now);
            if since.elapsed() < self.run_wait {
                report("Waiting for the phone to run the migration kit".into());
                continue;
            }
            match restart {
                Restart::No => match call(web, RESTART, String::new()).await {
                    Ok(()) => {
                        restart = Restart::Done;
                        stock_since = None;
                        report("Restarting the phone".into());
                    }
                    Err(e) => {
                        log::warn!("{}: restarting: {e:#}", device.endpoint);
                        restart = Restart::Asked;
                        report("Power-cycle the phone to start the migration".into());
                    }
                },
                Restart::Done => bail!("the phone runs the stock firmware still, after a restart"),
                Restart::Asked => {}
            }
        }
        bail!(
            "the phone did not come back with {} within {} minutes",
            version.dotted(),
            INSTALL_TIMEOUT.as_secs() / 60
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake;
    use crate::image::Image;
    use crate::model::Model;
    use opendeskphone_recovery::{RECOVERY_ENTRY, UPDATE_BINARY, sig, zip};

    const KEY: &str = include_str!("../../../crates/opendeskphone-image/keys/d80-ota.key.pem");

    #[test]
    fn writes_the_setting_as_the_settings_page_does() {
        assert_eq!(
            setting("lan_port_mode", migrate::LAN_PORT_MODE),
            r#"<config><setting id="lan_port_mode" value="auto;sh /data/digium/tmp/odp-migrate.sh" /></config>"#
        );
        assert_eq!(
            setting("x", r#"a<"b">&c"#),
            r#"<config><setting id="x" value="a&lt;&quot;b&quot;&gt;&amp;c" /></config>"#
        );
    }

    fn image(version: &str) -> Image {
        let mut recovery = b"ANDROID!".to_vec();
        recovery.resize(4196, 0x5a);
        let package = zip::write(&[
            zip::FileEntry {
                name: UPDATE_BINARY,
                data: b"#!/sbin/sh\n",
                executable: true,
            },
            zip::FileEntry {
                name: RECOVERY_ENTRY,
                data: &recovery,
                executable: false,
            },
        ])
        .unwrap();
        let package = sig::sign(&package, KEY, sig::CERTIFICATE).unwrap();
        let header = eff::EffHeader::new(migrate::MODEL, version).unwrap();
        let data = sig::sign_eff(&header, &package, KEY, [7; 8]).unwrap();
        Image {
            file_name: "local.eff".into(),
            model: Model::find(migrate::MODEL).unwrap(),
            version: version.replace('_', ".").parse().ok(),
            data: data.into(),
        }
    }

    /// Detects and migrates a stock D80; returns the progress stages.
    async fn run_migration(phone: &fake::Server, run_wait: Duration) -> Vec<String> {
        let family = D80Stock { run_wait };
        let net = Net::new(Duration::from_millis(800)).unwrap();
        let target = phone.target();
        let device = family
            .detect(&net, &target, &[target.port.unwrap()])
            .await
            .unwrap();
        assert_eq!(
            (device.model.as_str(), device.version.as_deref()),
            ("D80", Some("1.12.14"))
        );
        assert!(
            crate::digium::DigiumStock
                .detect(&net, &target, &[target.port.unwrap()])
                .await
                .is_none()
        );
        assert_eq!(
            family
                .check_credentials(&net, &device, &Login::Password("1234".into()))
                .await,
            CredentialCheck::Refused
        );
        assert_eq!(
            family
                .check_credentials(&net, &device, &Login::Default)
                .await,
            CredentialCheck::Works(device.clone())
        );

        let image = image("3_3_0");
        let (progress, steps) = fake::progress();
        let installed = family
            .install(Install {
                net: &net,
                device: &device,
                login: &Login::Default,
                image: &image,
                images: &fake::images(),
                progress,
                cancel: Default::default(),
                force: false,
            })
            .await
            .unwrap();
        assert_eq!(installed, "3.3.0");

        let seen = phone.seen();
        let [upload] = &seen.uploads[..] else {
            panic!("{:?}", seen.uploads);
        };
        assert_eq!(upload.path, "/cgi-bin/upload_file.cgi");
        assert_eq!(upload.file_name, "odp-migrate.sh");
        assert_eq!(upload.data, Kit::build(&image.data).unwrap().payload);
        assert_eq!(
            seen.settings,
            [setting("lan_port_mode", migrate::LAN_PORT_MODE)]
        );
        steps
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.stage.clone())
            .collect()
    }

    #[tokio::test]
    async fn migrates_when_the_setting_is_saved() {
        let phone = fake::Server::start(fake::Phone {
            runs_on_save: true,
            ..fake::Phone::new("D80", "1_12_14")
        })
        .await;
        let stages = run_migration(&phone, Duration::from_secs(60)).await;
        assert_eq!(phone.seen().restarts, 0);
        assert!(!stages.iter().any(|s| s == "Restarting the phone"));
    }

    #[tokio::test]
    async fn restarts_a_phone_that_runs_the_kit_when_it_starts() {
        let phone = fake::Server::start(fake::Phone::new("D80", "1_12_14")).await;
        let stages = run_migration(&phone, Duration::from_secs(3)).await;
        assert_eq!(phone.seen().restarts, 1);
        assert!(stages.iter().any(|s| s == "Restarting the phone"));
    }
}
