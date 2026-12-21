//! What the migrations from stock firmware share: what a firmware package
//! carries for a migration, where the backups go, and how the installer
//! answers the migration programs' requests alike.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode};
use sha2::{Digest, Sha256};
use tftp_rs::handler::{HandlerError, Upload};
use tokio::io::{AsyncWrite, AsyncWriteExt};

use crate::family::Device;

/// What a migration takes from a firmware package.
#[derive(Clone)]
pub struct Inputs {
    pub program: Bytes,
    pub loader: Bytes,
    pub recovery: Bytes,
}

/// Where the installer keeps backups: in the user's data directory.
pub fn backups() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("opendeskphone-installer")
        .join("backups")
}

/// Where the backups of a phone go: a new directory for each migration,
/// under `root`.
pub fn backup_dir(root: &Path, device: &Device) -> PathBuf {
    let when = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let who = device
        .mac
        .clone()
        .unwrap_or_else(|| device.address.to_string())
        .replace([':', '.'], "-");
    root.join(format!("{who}-{when}"))
}

/// The backup directories under `root`, earliest first.
pub async fn backup_dirs(root: &Path) -> Vec<PathBuf> {
    let Ok(mut entries) = tokio::fs::read_dir(root).await else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let when = path
            .file_name()
            .and_then(|name| name.to_str()?.rsplit_once('-')?.1.parse::<u64>().ok());
        if let Some(when) = when {
            dirs.push((when, path));
        }
    }
    dirs.sort();
    dirs.into_iter().map(|(_, path)| path).collect()
}

/// An answer with a body.
pub fn reply(status: StatusCode, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    let mut r = Response::new(Full::new(body.into()));
    *r.status_mut() = status;
    r
}

/// Whether a request comes from the phone, which alone the servers serve;
/// otherwise the error to answer.
pub fn from_the_phone(peer: SocketAddr, device: IpAddr) -> Result<(), HandlerError> {
    if peer.ip() == device {
        return Ok(());
    }
    Err(HandlerError::access_violation(anyhow::anyhow!(
        "{peer} is not the phone"
    )))
}

/// The body of a request as text; 400 for a body that does not arrive.
pub async fn body_text(body: Incoming) -> Result<String, Response<Full<Bytes>>> {
    match body.collect().await {
        Ok(body) => Ok(String::from_utf8_lossy(&body.to_bytes()).into_owned()),
        Err(e) => Err(reply(StatusCode::BAD_REQUEST, e.to_string())),
    }
}

/// The answer to a program's status report: 200 goes on, and 409 stops the
/// program before its next step, as when the session is gone.
pub fn verdict(
    answered: Result<bool, tokio::sync::oneshot::error::RecvError>,
) -> Response<Full<Bytes>> {
    match answered {
        Ok(true) => reply(StatusCode::OK, ""),
        _ => reply(StatusCode::CONFLICT, ""),
    }
}

/// Stores the backup `name`, a relative path, under `root`, and answers
/// with the SHA-256 of what was stored; 404 where the servers take no
/// backup.
pub async fn store_backup(
    root: Option<&Path>,
    name: &str,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let Some(root) = root else {
        return reply(StatusCode::NOT_FOUND, "");
    };
    let Some(path) = backup_path(root, name) else {
        return reply(
            StatusCode::BAD_REQUEST,
            format!("{name:?} is no backup name"),
        );
    };
    match store(&path, req.into_body()).await {
        Ok(sha) => {
            log::info!("stored {}", path.display());
            reply(StatusCode::OK, hex::encode(sha))
        }
        Err(e) => {
            log::warn!("storing {}: {e:#}", path.display());
            reply(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
        }
    }
}

/// Where the backup `name`, a relative path, goes under `root`.
fn backup_path(root: &Path, name: &str) -> Option<PathBuf> {
    let relative = Path::new(name);
    let plain = !name.is_empty()
        && !name.contains('\\')
        && name.split('/').all(|c| !c.is_empty())
        && relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
    plain.then(|| root.join(relative))
}

/// Writes a backup to a new file, durably, and returns its SHA-256.  A
/// backup that does not arrive whole leaves no file.
async fn store(path: &Path, mut body: Incoming) -> anyhow::Result<[u8; 32]> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await?;
    let written = async {
        let mut sha = Sha256::new();
        while let Some(frame) = body.frame().await {
            if let Ok(data) = frame?.into_data() {
                sha.update(&data);
                file.write_all(&data).await?;
            }
        }
        file.sync_all().await?;
        anyhow::Ok(sha.finalize().into())
    }
    .await;
    if written.is_err() {
        let _ = tokio::fs::remove_file(path).await;
    }
    written
}

/// The TFTP server takes no uploads.
pub enum NoUpload {}

impl AsyncWrite for NoUpload {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut TaskContext<'_>,
        _: &[u8],
    ) -> Poll<io::Result<usize>> {
        match *self {}
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match *self {}
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match *self {}
    }
}

impl Upload for NoUpload {
    async fn commit(self) -> Result<(), HandlerError> {
        match self {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_backup_names_inside_the_directory() {
        let root = Path::new("/backups");
        assert_eq!(
            backup_path(root, "firmware/a.bin"),
            Some(root.join("firmware/a.bin"))
        );
        for name in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a//b",
            "./a",
            "a\\b",
        ] {
            assert_eq!(backup_path(root, name), None, "{name:?}");
        }
    }
}
