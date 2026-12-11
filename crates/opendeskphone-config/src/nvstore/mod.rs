//! The settings store of both firmwares: one binary protobuf record per
//! [`Kind`] (`proto/opendeskphone/store/v1/store.proto`), all held in RAM.
//!
//! [`ConfigStore`] reads and changes the records without touching storage;
//! a change marks its record dirty.  [`SharedStore`] shares a store between
//! tasks, and [`Writer::run`] writes dirty records to a [`Backend`] a
//! moment after they change, so a caller never waits on flash or a disk.
//!
//! ```ignore
//! let records = backend.load_all().await?;
//! let store = SharedStore::<NoopRawMutex>::new(ConfigStore::open(records, defaults));
//! let writer = Writer::new(&store, backend);
//! // The platform runs `writer.run()` next to its other tasks.
//! store.lock(|s| s.set_many(&[("logging.level", "LOG_LEVEL_DEBUG")]))?;
//! // Before a reboot:
//! writer.flush().await?;
//! ```

#[cfg(feature = "std")]
mod file;
mod writer;

#[cfg(feature = "std")]
pub use file::{Blocking, FileBackend, Inline, read_records, record_path};
pub use writer::{Backend, SharedStore, Writer};

use crate::store_records::local;
pub use crate::store_records::{
    Factory, FirmwareAttempt, Identity, Kind, Local, Migration, Provisioning,
};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use buffa::Message;
use core::net::Ipv4Addr;
use dpma_proto::config::layers::{self, Resolved, Source};
use dpma_proto::config::{Config, Fields, PathError, PhoneConfig};

/// The kinds this firmware reads and writes.  Records of other kinds,
/// written by newer firmware, are left as they are.
pub const KINDS: [Kind; 6] = [
    Kind::KIND_IDENTITY,
    Kind::KIND_LOCAL,
    Kind::KIND_PROVISIONING,
    Kind::KIND_STATE,
    Kind::KIND_FACTORY,
    Kind::KIND_MIGRATION,
];

/// The admin password when neither the device nor the server sets one.
pub const DEFAULT_ADMIN_PASSWORD: &str = "789";

/// The kind's name in file names and messages.
pub fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::KIND_UNSPECIFIED => "unspecified",
        Kind::KIND_IDENTITY => "identity",
        Kind::KIND_LOCAL => "local",
        Kind::KIND_PROVISIONING => "provisioning",
        Kind::KIND_STATE => "state",
        Kind::KIND_FACTORY => "factory",
        Kind::KIND_MIGRATION => "migration",
    }
}

/// Why a change to the local settings was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// The server locks the setting.
    Locked(String),
    Path {
        path: String,
        error: PathError,
    },
}

impl core::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            ConfigError::Locked(path) => write!(f, "{path}: locked by the server"),
            ConfigError::Path { path, error } => write!(f, "{path}: {error}"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for ConfigError {}

/// What the web login checks the admin password against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdminPassword<'a> {
    /// A hash set on the device: `Local.admin_password.pbkdf2`.
    Pbkdf2(&'a [u8]),
    /// A hash migrated from the stock firmware.
    HtdigestHa1(&'a str),
    /// A password in the clear: provisioned, or [`DEFAULT_ADMIN_PASSWORD`].
    Plain(&'a str),
}

/// A record's contents at the time [`Writer`] takes the record for
/// writing.  Encoding happens outside the store's lock.
#[derive(Clone)]
enum Snapshot {
    Identity(Arc<Identity>),
    Local(Arc<Local>),
    Provisioning(Arc<Provisioning>),
    State(Arc<[u8]>),
    Factory(Arc<Factory>),
    Migration(Arc<Migration>),
}

impl Snapshot {
    fn encode(&self) -> Vec<u8> {
        match self {
            Snapshot::Identity(m) => m.encode_to_vec(),
            Snapshot::Local(m) => m.encode_to_vec(),
            Snapshot::Provisioning(m) => m.encode_to_vec(),
            Snapshot::State(b) => b.to_vec(),
            Snapshot::Factory(m) => m.encode_to_vec(),
            Snapshot::Migration(m) => m.encode_to_vec(),
        }
    }
}

/// The records, the effective configuration they give, and what is still
/// to be written.
pub struct ConfigStore {
    identity: Option<Arc<Identity>>,
    local: Option<Arc<Local>>,
    provisioning: Option<Arc<Provisioning>>,
    /// `proto/opendeskphone/smol/v1/nvram.proto` `State`: odp-smol's
    /// platform bookkeeping, kept here undecoded.
    state: Option<Arc<[u8]>>,
    factory: Option<Arc<Factory>>,
    migration: Option<Arc<Migration>>,
    defaults: Config,
    address: Option<Ipv4Addr>,
    resolved: Arc<Resolved>,
    /// Bumped by every change of a kind, in the order of [`KINDS`].
    generations: [u64; KINDS.len()],
    /// Kinds to write, in the order of their oldest unwritten change.
    dirty: Vec<Kind>,
    set_aside: Vec<Kind>,
    load_warnings: Vec<String>,
    write_failure: Option<String>,
}

impl ConfigStore {
    /// Reads the records a backend loaded.  `defaults` is everything below
    /// what the server provisions: the board's defaults and facts.  A
    /// record that does not decode is treated as absent, logged, listed in
    /// [`warnings`](Self::warnings), and set aside by the next write pass.
    pub fn open(records: Vec<(Kind, Vec<u8>)>, defaults: Config) -> Self {
        let mut s = Self {
            identity: None,
            local: None,
            provisioning: None,
            state: None,
            factory: None,
            migration: None,
            defaults,
            address: None,
            resolved: Arc::default(),
            generations: [0; KINDS.len()],
            dirty: Vec::new(),
            set_aside: Vec::new(),
            load_warnings: Vec::new(),
            write_failure: None,
        };
        for (kind, bytes) in records {
            let decoded = match kind {
                Kind::KIND_IDENTITY => decode(&bytes).map(|m| s.identity = Some(m)),
                Kind::KIND_LOCAL => decode(&bytes).map(|m| s.local = Some(m)),
                Kind::KIND_PROVISIONING => decode(&bytes).map(|m| s.provisioning = Some(m)),
                Kind::KIND_STATE => {
                    s.state = Some(bytes.into());
                    Ok(())
                }
                Kind::KIND_FACTORY => decode(&bytes).map(|m| s.factory = Some(m)),
                Kind::KIND_MIGRATION => decode(&bytes).map(|m| s.migration = Some(m)),
                Kind::KIND_UNSPECIFIED => Ok(()),
            };
            if let Err(e) = decoded {
                let warning = format!(
                    "The saved {} record is unreadable ({e}) and was set aside",
                    kind_name(kind)
                );
                log::warn!("{warning}");
                s.load_warnings.push(warning);
                s.set_aside.push(kind);
            }
        }
        s.resolve();
        s
    }

    /// The effective configuration.  Each change makes a new one, so a
    /// caller may keep this as long as it likes.
    pub fn config(&self) -> Arc<Resolved> {
        self.resolved.clone()
    }

    /// Sets local settings by path, all or none.
    pub fn set_many(&mut self, changes: &[(&str, &str)]) -> Result<Arc<Resolved>, ConfigError> {
        let mut config = self.local_config();
        for (path, value) in changes {
            self.check_unlocked(path)?;
            config
                .set_path(path, value)
                .map_err(|error| ConfigError::Path {
                    path: path.to_string(),
                    error,
                })?;
        }
        Ok(self.replace_local_config(config))
    }

    /// Unsets a local setting, message, or list, so the provisioned or
    /// default value shows through.
    pub fn unset(&mut self, path: &str) -> Result<Arc<Resolved>, ConfigError> {
        self.check_unlocked(path)?;
        let mut config = self.local_config();
        config.clear_path(path).map_err(|error| ConfigError::Path {
            path: path.to_string(),
            error,
        })?;
        Ok(self.replace_local_config(config))
    }

    /// Changes the local settings in their typed form, all or none: a
    /// change under a path the server locks refuses the whole change.
    pub fn update_local(
        &mut self,
        f: impl FnOnce(&mut Config),
    ) -> Result<Arc<Resolved>, ConfigError> {
        let old = self.local_config();
        let mut config = old.clone();
        f(&mut config);
        if let Some(path) = self.resolved.locked_change(&old, &config) {
            return Err(ConfigError::Locked(path));
        }
        Ok(self.replace_local_config(config))
    }

    /// Makes `accounts`, each with its line `index`, the device's
    /// accounts: a provisioned account on another line is removed on the
    /// device.
    pub fn set_local_accounts(
        &mut self,
        accounts: Vec<dpma_proto::config::Account>,
    ) -> Result<Arc<Resolved>, ConfigError> {
        use dpma_proto::config::{Account, Accounts};
        let removed: Vec<Account> = self
            .resolved
            .provisioned()
            .accounts
            .items
            .iter()
            .filter_map(|p| p.index)
            .filter(|i| !accounts.iter().any(|a| a.index == Some(*i)))
            .map(|i| Account {
                index: Some(i),
                removed: Some(true),
                ..Default::default()
            })
            .collect();
        self.update_local(|c| {
            c.accounts = Accounts {
                items: accounts.into_iter().chain(removed).collect(),
                ..Default::default()
            }
            .into()
        })
    }

    /// The local record; `None` before anything was set on the device.
    pub fn local(&self) -> Option<&Local> {
        self.local.as_deref()
    }

    pub fn admin_password(&self) -> AdminPassword<'_> {
        const PATH: &str = "access.admin_password";
        let r = &*self.resolved;
        let effective = r
            .config
            .access
            .as_option()
            .and_then(|a| a.admin_password.as_deref());
        if r.is_locked(PATH)
            && r.source(PATH) == Ok(Source::Provisioned)
            && let Some(p) = effective
        {
            return AdminPassword::Plain(p);
        }
        match self.local.as_ref().and_then(|l| l.admin_password.as_ref()) {
            Some(local::AdminPassword::Pbkdf2(h)) => AdminPassword::Pbkdf2(h),
            Some(local::AdminPassword::HtdigestHa1(h)) => AdminPassword::HtdigestHa1(h),
            None => AdminPassword::Plain(effective.unwrap_or(DEFAULT_ADMIN_PASSWORD)),
        }
    }

    /// Replaces the local record, as a restore does.
    pub fn set_local(&mut self, local: Local) -> Arc<Resolved> {
        self.replace_local(local);
        self.config()
    }

    /// Sets the admin password's hash on the device; `None` returns to the
    /// provisioned or default password.
    pub fn set_admin_password(&mut self, password: Option<local::AdminPassword>) {
        let mut l = self.local.as_deref().cloned().unwrap_or_default();
        l.admin_password = password;
        self.replace_local(l);
    }

    /// `None` before the device was provisioned, or after it forgot its
    /// server.
    pub fn provisioning(&self) -> Option<&Provisioning> {
        self.provisioning.as_deref()
    }

    pub fn update_provisioning(&mut self, f: impl FnOnce(&mut Provisioning)) -> Arc<Resolved> {
        let mut p = self.provisioning.as_deref().cloned().unwrap_or_default();
        f(&mut p);
        if !same(self.provisioning.as_deref(), &p) {
            self.provisioning = Some(Arc::new(p));
            self.touch(Kind::KIND_PROVISIONING);
            self.resolve();
        }
        self.config()
    }

    /// The device's IPv4 address, which selects the network profile.
    pub fn set_ip(&mut self, address: Option<Ipv4Addr>) -> Arc<Resolved> {
        if self.address != address {
            self.address = address;
            self.resolve();
        }
        self.config()
    }

    /// `None`: the device mints a new identity.
    pub fn identity(&self) -> Option<&Identity> {
        self.identity.as_deref()
    }

    pub fn set_identity(&mut self, identity: Identity) {
        if !same(self.identity.as_deref(), &identity) {
            self.identity = Some(Arc::new(identity));
            self.touch(Kind::KIND_IDENTITY);
        }
    }

    /// The encoded `State` record of odp-smol.
    pub fn state(&self) -> Option<&[u8]> {
        self.state.as_deref()
    }

    pub fn set_state(&mut self, state: Vec<u8>) {
        if self.state.as_deref() != Some(state.as_slice()) {
            self.state = Some(state.into());
            self.touch(Kind::KIND_STATE);
        }
    }

    /// Whether the stock firmware's settings were taken over.  A migration
    /// marks this after it fills the other records, so a power cut before
    /// then runs the migration again.
    pub fn migrated(&self) -> bool {
        self.migration
            .as_ref()
            .is_some_and(|m| m.stock_settings_migrated)
    }

    pub fn set_migrated(&mut self) {
        if !self.migrated() {
            self.migration = Some(Arc::new(Migration {
                stock_settings_migrated: true,
                ..Default::default()
            }));
            self.touch(Kind::KIND_MIGRATION);
        }
    }

    pub fn factory(&self) -> Option<&Factory> {
        self.factory.as_deref()
    }

    pub fn set_factory(&mut self, factory: Factory) {
        if !same(self.factory.as_deref(), &factory) {
            self.factory = Some(Arc::new(factory));
            self.touch(Kind::KIND_FACTORY);
        }
    }

    /// Removes one record.
    pub fn remove(&mut self, kind: Kind) {
        let present = match kind {
            Kind::KIND_IDENTITY => self.identity.take().is_some(),
            Kind::KIND_LOCAL => self.local.take().is_some(),
            Kind::KIND_PROVISIONING => self.provisioning.take().is_some(),
            Kind::KIND_STATE => self.state.take().is_some(),
            Kind::KIND_FACTORY => self.factory.take().is_some(),
            Kind::KIND_MIGRATION => self.migration.take().is_some(),
            Kind::KIND_UNSPECIFIED => false,
        };
        if present {
            self.touch(kind);
            self.resolve();
        }
    }

    /// Removes every record but those of `keep`.  [`Writer::flush`] then
    /// makes the reset durable.
    pub fn factory_reset(&mut self, keep: &[Kind]) {
        for kind in KINDS {
            if !keep.contains(&kind) {
                self.remove(kind);
            }
        }
    }

    /// Unreadable records found at open, and the last failed write while
    /// writes keep failing.
    pub fn warnings(&self) -> impl Iterator<Item = &str> {
        self.load_warnings
            .iter()
            .chain(self.write_failure.as_ref())
            .map(String::as_str)
    }

    /// Whether a record waits to be written or set aside.
    pub fn is_dirty(&self) -> bool {
        !self.dirty.is_empty() || !self.set_aside.is_empty()
    }

    fn local_config(&self) -> Config {
        self.local
            .as_ref()
            .and_then(|l| l.config.as_option().cloned())
            .unwrap_or_default()
    }

    fn check_unlocked(&self, path: &str) -> Result<(), ConfigError> {
        if self.resolved.is_locked(path) {
            return Err(ConfigError::Locked(path.to_string()));
        }
        Ok(())
    }

    fn replace_local_config(&mut self, config: Config) -> Arc<Resolved> {
        let mut l = self.local.as_deref().cloned().unwrap_or_default();
        l.config = config.into();
        self.replace_local(l);
        self.config()
    }

    fn replace_local(&mut self, l: Local) {
        if !same(self.local.as_deref(), &l) {
            self.local = Some(Arc::new(l));
            self.touch(Kind::KIND_LOCAL);
            self.resolve();
        }
    }

    fn resolve(&mut self) {
        let none = PhoneConfig::default();
        let phone = self
            .provisioning
            .as_ref()
            .and_then(|p| p.config.as_option())
            .unwrap_or(&none);
        let local = self.local_config();
        self.resolved = Arc::new(layers::resolve(&self.defaults, phone, self.address, &local));
    }

    fn touch(&mut self, kind: Kind) {
        self.generations[slot(kind)] += 1;
        if !self.dirty.contains(&kind) {
            self.dirty.push(kind);
        }
    }

    fn snapshot(&self, kind: Kind) -> Option<Snapshot> {
        match kind {
            Kind::KIND_IDENTITY => self.identity.clone().map(Snapshot::Identity),
            Kind::KIND_LOCAL => self.local.clone().map(Snapshot::Local),
            Kind::KIND_PROVISIONING => self.provisioning.clone().map(Snapshot::Provisioning),
            Kind::KIND_STATE => self.state.clone().map(Snapshot::State),
            Kind::KIND_FACTORY => self.factory.clone().map(Snapshot::Factory),
            Kind::KIND_MIGRATION => self.migration.clone().map(Snapshot::Migration),
            Kind::KIND_UNSPECIFIED => None,
        }
    }

    /// The oldest dirty record: its kind, generation, and contents (`None`:
    /// remove it).
    fn next_dirty(&self) -> Option<(Kind, u64, Option<Snapshot>)> {
        let kind = *self.dirty.first()?;
        Some((kind, self.generations[slot(kind)], self.snapshot(kind)))
    }

    /// A record is clean once the generation written is still current.
    fn written(&mut self, kind: Kind, generation: u64) {
        if self.generations[slot(kind)] == generation {
            self.dirty.retain(|k| *k != kind);
        }
    }

    fn next_set_aside(&self) -> Option<Kind> {
        self.set_aside.first().copied()
    }

    fn was_set_aside(&mut self, kind: Kind) {
        self.set_aside.retain(|k| *k != kind);
    }
}

fn slot(kind: Kind) -> usize {
    KINDS
        .iter()
        .position(|k| *k == kind)
        .expect("a kind of this firmware")
}

/// Equality that tells an unset message from an empty one, unlike the
/// generated types' (an empty list replaces a lower layer's).  Comparing
/// encodings also keeps each message's derived equality out of the HT502
/// images.
fn same<M: Message>(old: Option<&M>, new: &M) -> bool {
    old.is_some_and(|old| old.encode_to_vec() == new.encode_to_vec())
}

fn decode<M: Message>(bytes: &[u8]) -> Result<Arc<M>, buffa::DecodeError> {
    M::decode_from_slice(bytes).map(Arc::new)
}
