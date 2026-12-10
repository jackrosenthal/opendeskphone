//! The D-series' configuration store: [`nvstore`](crate::nvstore) over
//! the files of [`FileBackend`], with the model's defaults below what the
//! server provisions, and a typed [`Config`] for every generation.
//!
//! Changes return at once; the platform runs a [`Writer`] over
//! [`ConfigStore::shared`] and [`ConfigStore::backend`], which writes the
//! records a second after they settle.

use std::fmt;
use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;

use dpma_proto::config as pb;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;

use crate::model::Model;
use crate::nvdata::Nvdata;
use crate::nvstore::{
    self, AdminPassword as StoredPassword, Blocking, Factory, FileBackend, Identity, Kind,
    Provisioning,
};
use crate::store_records::local;
use crate::view::Config;

/// The store as the D-series' tasks share it.
pub type SharedStore = nvstore::SharedStore<CriticalSectionRawMutex>;
/// The writer of [`SharedStore`]'s records.
pub type Writer<'a, B> = nvstore::Writer<'a, CriticalSectionRawMutex, B>;

/// Where the provisioned SSH keys are mirrored for the SSH server, relative
/// to the nvdata root, in `authorized_keys` format; removed when there are
/// none.
pub const PROVISIONED_SSH_KEYS_FILE: &str = "opendeskphone/provisioned_authorized_keys";

#[derive(Debug)]
pub enum ConfigError {
    Io(io::Error),
    /// The server locks the setting, or the path or value is not one.
    Refused(nvstore::ConfigError),
    /// An account on a line the model does not have.
    NoSuchLine {
        index: Option<u32>,
        max: usize,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io(e) => write!(f, "{e}"),
            ConfigError::Refused(e) => write!(f, "{e}"),
            ConfigError::NoSuchLine { index, max } => match index {
                Some(i) => write!(f, "line {i}: this model has lines 1 to {max}"),
                None => write!(f, "an account has no line"),
            },
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<io::Error> for ConfigError {
    fn from(e: io::Error) -> Self {
        ConfigError::Io(e)
    }
}

impl From<nvstore::ConfigError> for ConfigError {
    fn from(e: nvstore::ConfigError) -> Self {
        ConfigError::Refused(e)
    }
}

/// What the web login checks the admin password against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminPassword {
    /// A PBKDF2 hash set on the phone
    /// (`opendeskphone_web_auth::password`).
    Pbkdf2(Vec<u8>),
    /// The HTTP Digest HA1 of a password migrated from the stock firmware.
    HtdigestHa1(String),
    /// A password in the clear: provisioned, or the factory default.
    Plain(String),
}

/// The store.  Not internally synchronized: the owner serializes changes
/// and shares the `Arc<Config>` it returns.
pub struct ConfigStore {
    nv: Nvdata,
    model: Model,
    shared: Arc<SharedStore>,
    current: Arc<Config>,
    mirrored_ssh_keys: Option<Vec<String>>,
}

impl ConfigStore {
    /// Reads the records under `nv` (`opendeskphone/config/`).
    pub fn open(nv: Nvdata, model: Model) -> Result<Self, ConfigError> {
        let records = nvstore::read_records(&nv)?;
        Ok(Self::with_records(nv, model, records))
    }

    /// A store of the records given, written under `nv`.
    pub fn with_records(nv: Nvdata, model: Model, records: Vec<(Kind, Vec<u8>)>) -> Self {
        let store = nvstore::ConfigStore::open(records, model.defaults());
        for w in store.warnings() {
            log::warn!("config: {w}");
        }
        let mut s = ConfigStore {
            nv,
            model,
            current: Arc::new(Config::defaults(model)),
            shared: Arc::new(SharedStore::new(store)),
            mirrored_ssh_keys: None,
        };
        s.refresh(true);
        s
    }

    /// The store its [`Writer`] writes from.
    pub fn shared(&self) -> Arc<SharedStore> {
        self.shared.clone()
    }

    /// Where the [`Writer`] writes, with its file I/O run through
    /// `blocking`.
    pub fn backend<B: Blocking>(&self, blocking: B) -> FileBackend<B> {
        FileBackend::new(&self.nv, blocking)
    }

    /// Writes the changed records now, on the calling thread.  A running
    /// [`Writer`] may be writing a record at the same time; each record is
    /// replaced by a rename, so the two do not corrupt one another.
    pub fn flush(&self) -> io::Result<()> {
        embassy_futures::block_on(Writer::new(&self.shared, self.backend(nvstore::Inline)).flush())
    }

    pub fn nvdata(&self) -> &Nvdata {
        &self.nv
    }

    pub fn model(&self) -> Model {
        self.model
    }

    /// The current generation.
    pub fn config(&self) -> Arc<Config> {
        self.current.clone()
    }

    /// Unreadable records found at open, and the last failed write while
    /// writes keep failing.
    pub fn warnings(&self) -> Vec<String> {
        self.shared
            .lock(|s| s.warnings().map(str::to_owned).collect())
    }

    /// Makes a new generation, so whoever follows the configuration reads
    /// the files it names again (contact lists).
    pub fn reload(&mut self) -> Arc<Config> {
        self.refresh(true);
        self.config()
    }

    /// Builds the view again when the store resolved a new configuration.
    fn refresh(&mut self, force: bool) -> bool {
        let (layers, g729) = self.shared.lock(|s| {
            (
                s.config(),
                s.factory().and_then(|f| f.g729_authorized).unwrap_or(false),
            )
        });
        let current = self.current.layers() as *const _;
        if !force && std::ptr::eq(current, Arc::as_ptr(&layers)) {
            return false;
        }
        self.current = Arc::new(Config::new(
            layers,
            self.current.generation() + 1,
            self.model,
            g729,
        ));
        self.mirror_provisioned_ssh_keys();
        true
    }

    fn changed(&mut self) -> Arc<Config> {
        self.refresh(false);
        self.config()
    }

    /// Keeps [`PROVISIONED_SSH_KEYS_FILE`] equal to the keys in the
    /// configuration, so the SSH server reads them next to the locally
    /// added ones.
    fn mirror_provisioned_ssh_keys(&mut self) {
        let keys = self.current.provisioned_ssh_keys();
        if self.mirrored_ssh_keys.as_ref() == Some(&keys) {
            return;
        }
        let want = (!keys.is_empty()).then(|| keys.join("\n") + "\n");
        let result = match self.nv.read_string(PROVISIONED_SSH_KEYS_FILE) {
            Ok(found) if found == want => Ok(()),
            _ => match &want {
                Some(text) => self.nv.write(PROVISIONED_SSH_KEYS_FILE, text.as_bytes()),
                None => self.nv.remove(PROVISIONED_SSH_KEYS_FILE),
            },
        };
        match result {
            Ok(()) => self.mirrored_ssh_keys = Some(keys),
            Err(e) => log::warn!("config: cannot write {PROVISIONED_SSH_KEYS_FILE}: {e}"),
        }
    }

    /// Every SSH public key to accept: the ones added on the phone
    /// (`/nvdata/opendeskphone/authorized_keys`) followed by the provisioned
    /// ones, without duplicates.
    pub fn ssh_authorized_keys(&self) -> Result<Vec<String>, ConfigError> {
        let mut keys = self.nv.authorized_keys()?;
        for k in self.current.provisioned_ssh_keys() {
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
        Ok(keys)
    }

    /// The phone's IPv4 address, which selects the network profile.
    pub fn set_ip(&mut self, ip: Option<Ipv4Addr>) -> Arc<Config> {
        self.shared.lock(|s| s.set_ip(ip));
        self.changed()
    }

    // ---- local settings ----------------------------------------------------

    /// A setting's effective value, by path.
    pub fn get(&self, path: &str) -> Option<String> {
        self.current.get(path)
    }

    /// Sets settings on the phone by path, all or none.  A setting the
    /// server locks is refused.
    pub fn set_many(&mut self, changes: &[(&str, &str)]) -> Result<Arc<Config>, ConfigError> {
        self.shared.lock(|s| s.set_many(changes))?;
        Ok(self.changed())
    }

    /// One setting; see [`ConfigStore::set_many`].
    pub fn set(&mut self, path: &str, value: &str) -> Result<Arc<Config>, ConfigError> {
        self.set_many(&[(path, value)])
    }

    /// Drops what the phone sets for a setting, message, or list, so the
    /// provisioned or default value shows again.
    pub fn unset(&mut self, path: &str) -> Result<Arc<Config>, ConfigError> {
        self.shared.lock(|s| s.unset(path))?;
        Ok(self.changed())
    }

    /// Changes the settings set on the phone in their typed form, all or
    /// none: a change under a path the server locks refuses the whole
    /// change.
    pub fn update_local(
        &mut self,
        f: impl FnOnce(&mut pb::Config),
    ) -> Result<Arc<Config>, ConfigError> {
        self.shared.lock(|s| s.update_local(f))?;
        Ok(self.changed())
    }

    /// Makes `accounts`, each with its line `index`, the phone's accounts:
    /// a provisioned account on another line is removed on the phone.
    pub fn set_local_accounts(
        &mut self,
        accounts: Vec<pb::Account>,
    ) -> Result<Arc<Config>, ConfigError> {
        let max = self.model.max_accounts();
        if let Some(a) = accounts
            .iter()
            .find(|a| !a.index.is_some_and(|i| (1..=max).contains(&(i as usize))))
        {
            return Err(ConfigError::NoSuchLine {
                index: a.index,
                max,
            });
        }
        let removed: Vec<pb::Account> = self
            .current
            .layers()
            .provisioned()
            .accounts
            .items
            .iter()
            .filter_map(|p| p.index)
            .filter(|i| !accounts.iter().any(|a| a.index == Some(*i)))
            .map(|i| pb::Account {
                index: Some(i),
                removed: Some(true),
                ..Default::default()
            })
            .collect();
        self.update_local(|c| {
            c.accounts = pb::Accounts {
                items: accounts.into_iter().chain(removed).collect(),
                ..Default::default()
            }
            .into()
        })
    }

    /// Drops the accounts set on the phone so provisioned accounts apply.
    pub fn clear_local_accounts(&mut self) -> Result<Arc<Config>, ConfigError> {
        self.unset("accounts")
    }

    /// Replaces the settings set on the phone, and its admin password, with
    /// an encoded local record (a backup's).
    pub fn restore_local(&mut self, record: &[u8]) -> Result<Arc<Config>, ConfigError> {
        let local = <nvstore::Local as buffa::Message>::decode_from_slice(record)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        self.shared.lock(|s| s.set_local(local));
        Ok(self.changed())
    }

    /// The encoded local record, for a backup.
    pub fn local_record(&self) -> Option<Vec<u8>> {
        self.shared
            .lock(|s| s.local().map(buffa::Message::encode_to_vec))
    }

    /// Whether the phone has local settings yet: the migration's marker.
    pub fn has_local(&self) -> bool {
        self.shared.lock(|s| s.local().is_some())
    }

    // ---- provisioning ------------------------------------------------------

    /// `None` before the phone was provisioned, or after it forgot its
    /// server.
    pub fn provisioning(&self) -> Option<Provisioning> {
        self.shared.lock(|s| s.provisioning().cloned())
    }

    pub fn update_provisioning(&mut self, f: impl FnOnce(&mut Provisioning)) -> Arc<Config> {
        self.shared.lock(|s| s.update_provisioning(f));
        self.changed()
    }

    /// Keeps a configuration the server served.
    pub fn set_provisioned(&mut self, config: pb::PhoneConfig) -> Arc<Config> {
        self.update_provisioning(|p| p.config = config.into())
    }

    /// Forgets the server and what it provisioned.
    pub fn forget_provisioning(&mut self) -> Arc<Config> {
        self.shared.lock(|s| s.remove(Kind::KIND_PROVISIONING));
        self.changed()
    }

    // ---- identity and board facts ------------------------------------------

    pub fn identity(&self) -> Option<Identity> {
        self.shared.lock(|s| s.identity().cloned())
    }

    /// Changes the identity record, creating it.
    pub fn update_identity(&mut self, f: impl FnOnce(&mut Identity)) {
        self.shared.lock(|s| {
            let mut id = s.identity().cloned().unwrap_or_default();
            f(&mut id);
            s.set_identity(id);
        });
    }

    pub fn factory(&self) -> Option<Factory> {
        self.shared.lock(|s| s.factory().cloned())
    }

    pub fn set_factory(&mut self, factory: Factory) -> Arc<Config> {
        self.shared.lock(|s| s.set_factory(factory));
        self.refresh(true);
        self.config()
    }

    // ---- web login ---------------------------------------------------------

    pub fn admin_password(&self) -> AdminPassword {
        self.shared.lock(|s| match s.admin_password() {
            StoredPassword::Pbkdf2(h) => AdminPassword::Pbkdf2(h.to_vec()),
            StoredPassword::HtdigestHa1(h) => AdminPassword::HtdigestHa1(h.to_owned()),
            StoredPassword::Plain(p) => AdminPassword::Plain(p.to_owned()),
        })
    }

    /// Sets the admin password's PBKDF2 hash on the phone; `None` returns
    /// to the provisioned or default password.
    pub fn set_admin_password_hash(&mut self, hash: Option<Vec<u8>>) {
        self.shared
            .lock(|s| s.set_admin_password(hash.map(local::AdminPassword::Pbkdf2)));
    }

    /// Sets the migrated stock digest of the admin password.
    pub fn set_admin_password_ha1(&mut self, ha1: String) {
        self.shared
            .lock(|s| s.set_admin_password(Some(local::AdminPassword::HtdigestHa1(ha1))));
    }

    // ---- factory reset -----------------------------------------------------

    /// Run a requested factory reset (call early at boot, before `open`):
    /// returns whether one was pending.
    pub fn run_pending_factory_reset(nv: &Nvdata, extra_keep: &[&str]) -> io::Result<bool> {
        if !nv.factory_reset_requested() {
            return Ok(false);
        }
        nv.factory_reset(extra_keep)?;
        nv.ensure_layout()?;
        Ok(true)
    }
}

/// A served configuration that sets `settings` by path and locks the
/// `locked` paths.
pub fn phone_config(
    settings: &[(&str, &str)],
    locked: &[&str],
) -> Result<pb::PhoneConfig, pb::PathError> {
    use pb::Fields as _;
    let mut config = pb::Config::default();
    for (path, value) in settings {
        config.set_path(path, value)?;
    }
    Ok(pb::PhoneConfig {
        config: config.into(),
        locked: locked
            .iter()
            .map(|path| pb::LockedPath {
                path: (*path).to_owned(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    })
}
