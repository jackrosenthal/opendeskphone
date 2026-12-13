//! Open Desk Phone releases on GitHub: the release to install, its asset
//! for a model, and the download, kept in the user's cache directory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, anyhow, bail};
use bytes::Bytes;
use futures::StreamExt;
use opendeskphone_state::FirmwareVersion;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::image::{self, Image};
use crate::model::{Model, versioned};

const API: &str = "https://api.github.com/repos/jackrosenthal/opendeskphone/releases";

#[derive(Clone, Debug)]
pub struct Release {
    pub tag: String,
    pub version: FirmwareVersion,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    pub browser_download_url: String,
    /// `sha256:<hex>`, where GitHub has computed one.
    #[serde(default)]
    pub digest: Option<String>,
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    assets: Vec<Asset>,
}

impl Release {
    /// The latest release, or the one tagged `tag`.
    pub async fn fetch(client: &reqwest::Client, tag: Option<&str>) -> anyhow::Result<Release> {
        let url = match tag {
            Some(t) => format!("{API}/tags/{t}"),
            None => format!("{API}/latest"),
        };
        let r = client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .with_context(|| format!("fetching {url}"))?;
        if !r.status().is_success() {
            bail!("{url}: {}", r.status());
        }
        let api: ApiRelease = r.json().await.with_context(|| format!("reading {url}"))?;
        Self::from_api(api)
    }

    fn from_api(api: ApiRelease) -> anyhow::Result<Release> {
        let version = api
            .tag_name
            .trim_start_matches('v')
            .parse()
            .map_err(|_| anyhow!("release tag {:?} is not a version", api.tag_name))?;
        Ok(Release {
            tag: api.tag_name,
            version,
            assets: api.assets,
        })
    }

    pub fn asset(&self, model: &Model) -> Option<&Asset> {
        let name = model.asset_name(self.version);
        self.assets.iter().find(|a| a.name == name)
    }
}

impl Asset {
    fn sha256(&self) -> Option<&str> {
        self.digest.as_deref()?.strip_prefix("sha256:")
    }

    /// Checks downloaded bytes against the size and digest GitHub states.
    fn check(&self, data: &[u8]) -> anyhow::Result<()> {
        if data.len() as u64 != self.size {
            bail!(
                "{}: {} bytes, but the release states {}",
                self.name,
                data.len(),
                self.size
            );
        }
        if let Some(want) = self.sha256() {
            let got: String = Sha256::digest(data)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if !got.eq_ignore_ascii_case(want) {
                bail!(
                    "{}: SHA-256 {got}, but the release states {want}",
                    self.name
                );
            }
        }
        Ok(())
    }
}

/// Where the images come from.
pub enum Source {
    Release(Release),
    /// Local files, by model.
    Files(HashMap<&'static str, Local>),
}

/// A firmware file the user gave.
pub struct Local {
    pub image: Image,
    pub path: PathBuf,
}

/// Downloads and checks each model's image once.
pub struct Images {
    pub source: Source,
    client: reqwest::Client,
    cache: PathBuf,
    loaded: tokio::sync::Mutex<HashMap<&'static str, Arc<tokio::sync::OnceCell<Image>>>>,
    /// By asset name.
    extras: tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::OnceCell<Bytes>>>>,
}

impl Images {
    pub fn new(source: Source, client: reqwest::Client, cache: PathBuf) -> Self {
        Images {
            source,
            client,
            cache,
            loaded: Default::default(),
            extras: Default::default(),
        }
    }

    /// The version that installing on `model` gives, when known before
    /// the image is fetched.
    pub fn version_for(&self, model: &Model) -> Option<FirmwareVersion> {
        match &self.source {
            Source::Release(r) => Some(r.version),
            Source::Files(f) => f.get(model.name).and_then(|l| l.image.version),
        }
    }

    /// The checked image for `model`, downloaded on first use; `progress`
    /// receives the share downloaded.
    pub async fn get(
        &self,
        model: &'static Model,
        progress: &(dyn Fn(f64) + Sync),
    ) -> anyhow::Result<Image> {
        let release = match &self.source {
            Source::Files(f) => {
                return Ok(local(f, model)?.image.clone());
            }
            Source::Release(r) => r,
        };
        let cell = self
            .loaded
            .lock()
            .await
            .entry(model.name)
            .or_default()
            .clone();
        cell.get_or_try_init(|| async {
            let asset = release.asset(model).ok_or_else(|| {
                anyhow!(
                    "release {} has no {} for the {}",
                    release.tag,
                    model.asset_name(release.version),
                    model.name
                )
            })?;
            let data = self.download(release, asset, progress).await?;
            let id = image::verify(&data).with_context(|| asset.name.clone())?;
            if id.model != model || id.version != release.version {
                bail!(
                    "{} holds {} {}, not {} {}",
                    asset.name,
                    id.model.name,
                    id.version.dotted(),
                    model.name,
                    release.version.dotted()
                );
            }
            Ok(Image {
                file_name: asset.name.clone(),
                model,
                version: Some(id.version),
                data,
            })
        })
        .await
        .cloned()
    }

    /// A file that installing on `model` takes besides its image, as a
    /// release names it: `name` is a template, as [`Model::asset`] is.
    /// With local files, the file of that name beside the model's file, for
    /// that file's version.
    pub async fn extra(
        &self,
        model: &Model,
        name: &str,
        progress: &(dyn Fn(f64) + Sync),
    ) -> anyhow::Result<Bytes> {
        let release = match &self.source {
            Source::Files(f) => {
                let local = local(f, model)?;
                let version = local.image.version.ok_or_else(|| {
                    anyhow!(
                        "the installer cannot read the version of {}, which names the file {name}",
                        local.path.display()
                    )
                })?;
                let path = local.path.with_file_name(versioned(name, version));
                let data = tokio::fs::read(&path)
                    .await
                    .with_context(|| format!("reading {}", path.display()))?;
                return Ok(data.into());
            }
            Source::Release(r) => r,
        };
        let name = versioned(name, release.version);
        let asset = release
            .assets
            .iter()
            .find(|a| a.name == name)
            .ok_or_else(|| anyhow!("release {} has no {name}", release.tag))?;
        let cell = self.extras.lock().await.entry(name).or_default().clone();
        cell.get_or_try_init(|| self.download(release, asset, progress))
            .await
            .cloned()
    }

    async fn download(
        &self,
        release: &Release,
        asset: &Asset,
        progress: &(dyn Fn(f64) + Sync),
    ) -> anyhow::Result<Bytes> {
        let dir = self.cache.join("releases").join(&release.tag);
        let path = dir.join(&asset.name);
        if let Ok(data) = tokio::fs::read(&path).await {
            match asset.check(&data) {
                Ok(()) => {
                    log::info!("{} from the cache, {}", asset.name, path.display());
                    return Ok(data.into());
                }
                Err(e) => log::warn!("cached {} is stale: {e:#}", path.display()),
            }
        }
        tokio::fs::create_dir_all(&dir)
            .await
            .with_context(|| format!("creating {}", dir.display()))?;
        log::info!("downloading {}", asset.browser_download_url);
        let r = self
            .client
            .get(&asset.browser_download_url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .with_context(|| format!("downloading {}", asset.name))?;
        let mut data = Vec::with_capacity(asset.size as usize);
        let mut body = r.bytes_stream();
        while let Some(chunk) = body.next().await {
            data.extend_from_slice(&chunk.with_context(|| format!("downloading {}", asset.name))?);
            progress(data.len() as f64 / asset.size.max(1) as f64);
        }
        asset.check(&data)?;
        write_atomically(&path, &data).await?;
        Ok(data.into())
    }
}

fn local<'a>(files: &'a HashMap<&'static str, Local>, model: &Model) -> anyhow::Result<&'a Local> {
    files
        .get(model.name)
        .ok_or_else(|| anyhow!("no firmware file for the {} was given", model.name))
}

async fn write_atomically(path: &Path, data: &[u8]) -> anyhow::Result<()> {
    let part = path.with_extension("part");
    let mut f = tokio::fs::File::create(&part)
        .await
        .with_context(|| format!("creating {}", part.display()))?;
    f.write_all(data).await?;
    f.sync_all().await?;
    tokio::fs::rename(&part, path)
        .await
        .with_context(|| format!("writing {}", path.display()))
}

/// The installer's directory in the user's cache directory.
pub fn cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("opendeskphone-installer")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release() -> Release {
        let json = r#"{
            "tag_name": "v3.3.0",
            "assets": [
                {"name": "3_3_0_D60_firmware.eff", "size": 5,
                 "browser_download_url": "https://example.com/d60",
                 "digest": null},
                {"name": "ht502fw.bin", "size": 5,
                 "browser_download_url": "https://example.com/ht502", "digest": null},
                {"name": "LICENSE", "size": 1, "browser_download_url": "https://example.com/l"}
            ]
        }"#;
        Release::from_api(serde_json::from_str(json).unwrap()).unwrap()
    }

    #[test]
    fn maps_models_to_assets() {
        let r = release();
        assert_eq!(r.version, FirmwareVersion::new(3, 3, 0));
        let d60 = r.asset(Model::find("D60").unwrap()).unwrap();
        assert_eq!(d60.browser_download_url, "https://example.com/d60");
        assert_eq!(
            r.asset(Model::find("HT502").unwrap()).unwrap().name,
            "ht502fw.bin"
        );
        assert!(r.asset(Model::find("D80").unwrap()).is_none());
    }

    #[test]
    fn checks_size_and_digest() {
        let r = release();
        let mut d60 = r.asset(Model::find("D60").unwrap()).unwrap().clone();
        let data = b"image";
        let digest: String = Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        d60.digest = Some(format!("sha256:{digest}"));
        assert!(d60.check(data).is_ok());
        assert!(d60.check(b"imagf").is_err());
        assert!(d60.check(b"images").is_err());

        let ht502 = r.asset(Model::find("HT502").unwrap()).unwrap();
        assert!(ht502.check(b"anyth").is_ok());
    }

    #[test]
    fn refuses_tags_that_are_not_versions() {
        let api = ApiRelease {
            tag_name: "nightly".into(),
            assets: vec![],
        };
        assert!(Release::from_api(api).is_err());
    }
}
