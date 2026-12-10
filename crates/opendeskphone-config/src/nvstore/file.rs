use super::{Backend, KINDS, Kind, kind_name};
use crate::nvdata::{Nvdata, sync_dir, write_atomic_private};
use std::io;
use std::path::{Path, PathBuf};
use std::string::String;
use std::vec::Vec;
use std::{format, fs};

/// The store's directory, relative to the nvdata root.
pub const DIR: &str = "opendeskphone/config";

/// Runs blocking work away from the async executor, e.g., with
/// `tokio::task::spawn_blocking`.
#[allow(async_fn_in_trait)]
pub trait Blocking {
    async fn run<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R;
}

/// One file per record, `<kind>.pb`, readable by its owner only.  A
/// record is replaced by a rename, so after a power cut each file is the
/// old or the new record.  An unreadable record is set aside as
/// `<kind>.pb.bad`.  The file I/O runs through `blocking`.
#[derive(Clone, Debug)]
pub struct FileBackend<B> {
    dir: PathBuf,
    blocking: B,
}

impl<B: Blocking> FileBackend<B> {
    pub fn new(nvdata: &Nvdata, blocking: B) -> Self {
        Self {
            dir: nvdata.path(DIR),
            blocking,
        }
    }

    fn path(&self, kind: Kind) -> PathBuf {
        path(&self.dir, kind)
    }
}

fn path(dir: &Path, kind: Kind) -> PathBuf {
    dir.join(format!("{}.pb", kind_name(kind)))
}

/// A record's file, relative to the nvdata root.
pub fn record_path(kind: Kind) -> String {
    format!("{DIR}/{}.pb", kind_name(kind))
}

/// [`FileBackend`]'s records, read on the calling thread.
pub fn read_records(nvdata: &Nvdata) -> io::Result<Vec<(Kind, Vec<u8>)>> {
    load(&nvdata.path(DIR))
}

fn load(dir: &Path) -> io::Result<Vec<(Kind, Vec<u8>)>> {
    let mut records = Vec::new();
    for kind in KINDS {
        match fs::read(path(dir, kind)) {
            Ok(bytes) => records.push((kind, bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(records)
}

impl<B: Blocking> Backend for FileBackend<B> {
    type Error = io::Error;

    async fn load_all(&mut self) -> io::Result<Vec<(Kind, Vec<u8>)>> {
        let dir = self.dir.clone();
        self.blocking.run(move || load(&dir)).await
    }

    async fn store(&mut self, kind: Kind, bytes: &[u8]) -> io::Result<()> {
        let (path, bytes) = (self.path(kind), bytes.to_vec());
        self.blocking
            .run(move || write_atomic_private(&path, &bytes))
            .await
    }

    async fn remove(&mut self, kind: Kind) -> io::Result<()> {
        let (dir, path) = (self.dir.clone(), self.path(kind));
        self.blocking
            .run(move || match fs::remove_file(path) {
                Ok(()) => sync_dir(&dir),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            })
            .await
    }

    async fn set_aside(&mut self, kind: Kind) -> io::Result<()> {
        let (dir, path) = (self.dir.clone(), self.path(kind));
        self.blocking
            .run(move || {
                let mut bad = path.clone().into_os_string();
                bad.push(".bad");
                match fs::rename(&path, bad) {
                    Ok(()) => sync_dir(&dir),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(e),
                }
            })
            .await
    }
}

/// Runs the work on the calling thread, for a caller that no executor
/// shares, such as the boot before the runtime starts.
#[derive(Clone, Copy, Debug)]
pub struct Inline;

impl Blocking for Inline {
    async fn run<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R {
        f()
    }
}
