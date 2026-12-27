//! What the TUI and the batch mode share: the families, the targets to
//! scan, the images, and the steps of one device's installation.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, anyhow, bail};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

use crate::discovery::{self, ScanEvent, Subnet};
use crate::family::{
    CredentialCheck, Device, Family, Install, Login, Net, Progress, Target, Unconfirmed,
};
use crate::image::{self, Image};
use crate::model::Model;
use crate::release::{Images, Release, Source};

/// Where the images come from, as the command line names it.
pub enum SourceSpec {
    /// The latest release, or the one with this tag.
    Release(Option<String>),
    /// Local files, each with the model it is for when the user named one.
    Files(Vec<(Option<String>, PathBuf)>),
}

pub struct Engine {
    pub net: Net,
    pub families: Vec<Arc<dyn Family>>,
    /// `--subnet`; empty for the local interfaces' subnets.
    pub subnets: Vec<Subnet>,
    /// `--address`.
    pub addresses: Vec<Target>,
    pub concurrency: usize,
    /// `--force`.
    pub force: bool,
    source: SourceSpec,
    github: reqwest::Client,
    images: OnceCell<Arc<Images>>,
}

impl Engine {
    pub fn new(net: Net, source: SourceSpec) -> anyhow::Result<Self> {
        let github = reqwest::Client::builder()
            .user_agent(concat!("odp-installer/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(std::time::Duration::from_secs(15))
            .build()?;
        Ok(Engine {
            net,
            families: crate::family::families(),
            subnets: Vec::new(),
            addresses: Vec::new(),
            concurrency: 128,
            force: false,
            source,
            github,
            images: OnceCell::new(),
        })
    }

    /// The images, resolved once: the release fetched, or the files read
    /// and checked.
    pub async fn images(&self) -> anyhow::Result<Arc<Images>> {
        self.images
            .get_or_try_init(|| async {
                let source = match &self.source {
                    SourceSpec::Release(tag) => {
                        let r = Release::fetch(&self.github, tag.as_deref()).await?;
                        log::info!("release {}", r.tag);
                        Source::Release(r)
                    }
                    SourceSpec::Files(files) => Source::Files(read_files(files, self.force)?),
                };
                Ok(Arc::new(Images::new(
                    source,
                    self.github.clone(),
                    crate::release::cache_dir(),
                )))
            })
            .await
            .cloned()
    }

    /// What the next scan probes, with a line for each subnet saying where
    /// it came from: `--address` and `--subnet` when given, otherwise the
    /// local interfaces' subnets.
    pub fn targets(&self) -> anyhow::Result<(Vec<Target>, Vec<String>)> {
        let mut targets = self.addresses.clone();
        let mut notes = Vec::new();
        let (subnets, skip) = if self.subnets.is_empty() && self.addresses.is_empty() {
            (discovery::local_subnets()?, discovery::own_addresses())
        } else {
            (self.subnets.clone(), Vec::new())
        };
        for s in &subnets {
            notes.push(match (&s.interface, s.capped) {
                (Some(i), true) => format!("{} on {i}, narrowed to /{}", s.net, discovery::CAP),
                (Some(i), false) => format!("{} on {i}", s.net),
                (None, _) => s.net.to_string(),
            });
            for t in discovery::hosts(s, &skip) {
                if !targets.contains(&t) {
                    targets.push(t);
                }
            }
        }
        Ok((targets, notes))
    }

    pub async fn scan(
        &self,
        targets: Vec<Target>,
        cancel: &CancellationToken,
        on_event: &(dyn Fn(ScanEvent) + Sync),
    ) {
        discovery::scan(
            &self.net,
            &self.families,
            targets,
            self.concurrency,
            cancel,
            on_event,
        )
        .await
    }

    fn family(&self, device: &Device) -> anyhow::Result<&Arc<dyn Family>> {
        self.families
            .iter()
            .find(|f| f.id() == device.family)
            .ok_or_else(|| anyhow!("no family {}", device.family))
    }

    pub async fn check(&self, device: &Device, login: &Login) -> CredentialCheck {
        match self.family(device) {
            Ok(f) => f.check_credentials(&self.net, device, login).await,
            Err(e) => CredentialCheck::Unknown(e.to_string()),
        }
    }

    /// The device's model, or what its family calls a device whose model is
    /// unknown.
    pub fn model(&self, device: &Device) -> String {
        if !device.model.is_empty() {
            return device.model.clone();
        }
        self.family(device)
            .map_or("?", |f| f.unknown_model())
            .into()
    }

    /// What the user should know before installing on `device`.
    pub fn install_notice(&self, device: &Device) -> Option<&'static str> {
        self.family(device).ok()?.install_notice(device)
    }

    /// Fetches the device's image and installs it; returns what the device
    /// runs after.  A device whose model the scan did not learn is
    /// identified first, and `identified` gets it as the family then knows
    /// it, whether or not the installation goes on to succeed.
    pub async fn install(
        &self,
        device: &Device,
        login: &Login,
        identified: impl FnOnce(&Device) + Send,
        progress: Progress,
        cancel: CancellationToken,
    ) -> anyhow::Result<Outcome> {
        if let Some(why) = &device.blocked {
            bail!("{why}");
        }
        let family = self.family(device)?;
        let found;
        let device = if device.model.is_empty() {
            progress.report("Logging in", None);
            found = tokio::select! {
                r = family.identify(&self.net, device, login) => r?,
                () = cancel.cancelled() => bail!("canceled"),
            };
            identified(&found);
            &found
        } else {
            device
        };
        let model = Model::find(&device.model)
            .ok_or_else(|| anyhow!("the installer has no image for the {:?}", device.model))?;
        let images = self.images().await?;
        if !self.force
            && let (Some(want), Some(have)) = (images.version_for(model), device.firmware_version())
            && want == have
        {
            return Ok(Outcome::Current(have.dotted()));
        }
        let downloaded = |f| progress.report("Downloading", Some(f));
        let image = tokio::select! {
            r = images.get(model, &downloaded) => r?,
            () = cancel.cancelled() => bail!("canceled"),
        };
        log::info!("{}: installing {}", device.endpoint, image.file_name);
        let version = family
            .install(Install {
                net: &self.net,
                device,
                login,
                image: &image,
                progress,
                cancel,
                force: self.force,
            })
            .await;
        match version {
            Ok(version) => Ok(Outcome::Installed(version)),
            Err(e) => e
                .downcast()
                .map(|Unconfirmed(why)| Outcome::Unconfirmed(why)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Installed(String),
    /// The device runs the image's version already.
    Current(String),
    /// The device has the image but was not found again; the message says so.
    Unconfirmed(String),
}

/// Reads `files`; with `force`, a file goes to the model it is named for
/// even when the file is for another.
fn read_files(
    files: &[(Option<String>, PathBuf)],
    force: bool,
) -> anyhow::Result<HashMap<&'static str, Image>> {
    let mut out = HashMap::new();
    for (named, path) in files {
        let data = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let named = named
            .as_deref()
            .map(|n| Model::find(n).ok_or_else(|| anyhow!("unknown model {n:?}")))
            .transpose()?;
        let data = bytes::Bytes::from(data);
        let (models, version) = match (image::verify(&data), named) {
            (Ok(id), Some(m)) if !id.is_for(m) && !force => {
                bail!(
                    "{} is for the {}, not the {}",
                    path.display(),
                    id.model_names(),
                    m.name
                )
            }
            (Ok(id), Some(m)) => (vec![m], Some(id.version)),
            (Ok(id), None) => (id.models, Some(id.version)),
            // The device's checks decide.
            (Err(e), Some(m)) => {
                log::warn!(
                    "{}: {e:#}; sending it to the {} as given",
                    path.display(),
                    m.name
                );
                (vec![m], None)
            }
            (Err(e), None) => {
                return Err(e.context(format!(
                    "{}; name its model to send it anyway, e.g., D60={}",
                    path.display(),
                    path.display()
                )));
            }
        };
        for model in models {
            let image = Image {
                file_name: file_name.clone(),
                model,
                version,
                data: data.clone(),
            };
            if out.insert(model.name, image).is_some() {
                bail!("two firmware files for one model");
            }
        }
    }
    Ok(out)
}

/// Parses `--firmware [MODEL=]FILE`.
pub fn parse_firmware(s: &str) -> Result<(Option<String>, PathBuf), String> {
    match s.split_once('=') {
        Some((model, path)) if Model::find(model).is_some() => {
            Ok((Some(model.to_ascii_uppercase()), path.into()))
        }
        Some((model, _)) if !model.contains(['/', '\\']) => Err(format!("unknown model {model:?}")),
        _ => Ok((None, s.into())),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use super::*;
    use crate::fake;

    #[tokio::test]
    async fn sends_the_model_a_login_learns() {
        let net = Net::new(Duration::from_millis(800)).unwrap();
        let phone = fake::Server::start(fake::Phone {
            prefetch_login: true,
            password: "4321",
            ..fake::Phone::new("D65", "2_9_28")
        })
        .await;
        let target = phone.target();
        let device = crate::digium::DigiumStock
            .detect(&net, &target, &[target.port.unwrap()])
            .await
            .unwrap();
        assert_eq!(device.model, "");

        let engine = Engine::new(net, SourceSpec::Files(Vec::new())).unwrap();
        let learned = Mutex::new(None);
        let result = engine
            .install(
                &device,
                &Login::Password("4321".into()),
                |d| *learned.lock().unwrap() = Some(d.model.clone()),
                fake::progress().0,
                CancellationToken::new(),
            )
            .await;
        assert!(result.is_err(), "no image for the D65: {result:?}");
        assert_eq!(learned.into_inner().unwrap().as_deref(), Some("D65"));
    }

    #[tokio::test]
    async fn names_a_device_by_its_model_or_family() {
        let net = Net::new(Duration::from_millis(800)).unwrap();
        let engine = Engine::new(net, SourceSpec::Files(Vec::new())).unwrap();
        let target = Target {
            host: [192, 0, 2, 5].into(),
            port: None,
            scheme: None,
        };
        let ata = crate::grandstream::GrandstreamStock::default()
            .detect_mac(&target, "00:0B:82:12:34:57".parse().unwrap())
            .unwrap();
        assert_eq!(engine.model(&ata), "Grandstream");
        let ht502 = Device {
            model: "HT502".into(),
            ..ata
        };
        assert_eq!(engine.model(&ht502), "HT502");
        let phone = Device {
            family: "digium",
            model: String::new(),
            ..ht502
        };
        assert_eq!(engine.model(&phone), "?");
    }
}
