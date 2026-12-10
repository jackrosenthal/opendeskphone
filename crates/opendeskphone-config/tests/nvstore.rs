use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Instant;

use buffa::Message;
use dpma_proto::config::{Config, Fields, NetworkProfile, PhoneConfig};
use embassy_futures::block_on;
use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_time::{Duration, Timer};
use opendeskphone_config::Nvdata;
use opendeskphone_config::nvstore::{
    AdminPassword, Backend, Blocking, ConfigError, ConfigStore, DEFAULT_ADMIN_PASSWORD, Factory,
    FileBackend, Identity, Kind, Provisioning, SharedStore, Writer,
};
use opendeskphone_config::store_records::local;

#[derive(Clone, Debug, PartialEq)]
enum Op {
    Store(Kind),
    Remove(Kind),
    SetAside(Kind),
}

#[derive(Default)]
struct Mem {
    records: BTreeMap<i32, Vec<u8>>,
    ops: Vec<(Op, Instant)>,
    /// Calls to fail before the next one succeeds.
    fail: usize,
}

/// A backend in RAM that logs its calls and fails on request.
#[derive(Clone, Default)]
struct MemBackend(Rc<RefCell<Mem>>);

impl MemBackend {
    fn ops(&self) -> Vec<Op> {
        self.0
            .borrow()
            .ops
            .iter()
            .map(|(op, _)| op.clone())
            .collect()
    }

    fn records(&self) -> Vec<(Kind, Vec<u8>)> {
        block_on(self.clone().load_all()).unwrap()
    }

    fn call(&self, op: Op) -> Result<(), &'static str> {
        let mut m = self.0.borrow_mut();
        m.ops.push((op, Instant::now()));
        if m.fail > 0 {
            m.fail -= 1;
            return Err("injected");
        }
        Ok(())
    }
}

impl Backend for MemBackend {
    type Error = &'static str;

    async fn load_all(&mut self) -> Result<Vec<(Kind, Vec<u8>)>, Self::Error> {
        Ok(self
            .0
            .borrow()
            .records
            .iter()
            .map(|(k, v)| (buffa::Enumeration::from_i32(*k).unwrap(), v.clone()))
            .collect())
    }

    async fn store(&mut self, kind: Kind, bytes: &[u8]) -> Result<(), Self::Error> {
        self.call(Op::Store(kind))?;
        self.0
            .borrow_mut()
            .records
            .insert(kind as i32, bytes.to_vec());
        Ok(())
    }

    async fn remove(&mut self, kind: Kind) -> Result<(), Self::Error> {
        self.call(Op::Remove(kind))?;
        self.0.borrow_mut().records.remove(&(kind as i32));
        Ok(())
    }

    async fn set_aside(&mut self, kind: Kind) -> Result<(), Self::Error> {
        self.call(Op::SetAside(kind))?;
        self.0.borrow_mut().records.remove(&(kind as i32));
        Ok(())
    }
}

fn defaults() -> Config {
    let mut c = Config::default();
    c.set_path("logging.port", "3").unwrap();
    c
}

fn identity() -> Identity {
    Identity {
        dpma_key_der: vec![1; 300],
        web_certificate_address: "192.0.2.10".into(),
        ..Default::default()
    }
}

fn provisioned(phone: PhoneConfig) -> impl FnOnce(&mut Provisioning) {
    move |p| {
        p.server_url = "sip:proxy@192.0.2.1".into();
        p.config = phone.into();
    }
}

fn phone_locking(lock: &str, path: &str, value: &str) -> PhoneConfig {
    let mut config = Config::default();
    config.set_path(path, value).unwrap();
    PhoneConfig {
        config: config.into(),
        locked: vec![dpma_proto::config::LockedPath {
            path: lock.into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn records_round_trip() {
    let backend = MemBackend::default();
    let mut s = ConfigStore::open(vec![], defaults());
    s.set_identity(identity());
    s.set_many(&[("logging.port", "7"), ("lines.2.call_waiting", "false")])
        .unwrap();
    s.set_admin_password(Some(local::AdminPassword::Pbkdf2(vec![9; 56])));
    s.update_provisioning(provisioned(PhoneConfig::default()));
    s.set_state(vec![8, 1]);
    s.set_factory(Factory {
        g729_authorized: Some(true),
        ..Default::default()
    });
    let shared = SharedStore::<NoopRawMutex>::new(s);
    block_on(Writer::new(&shared, backend.clone()).flush()).unwrap();

    let s = ConfigStore::open(backend.records(), defaults());
    assert_eq!(s.identity(), Some(&identity()));
    let c = s.config();
    assert_eq!(c.config.get_path("logging.port"), Ok(Some("7".into())));
    assert_eq!(
        c.config.get_path("lines.2.call_waiting"),
        Ok(Some("false".into()))
    );
    assert_eq!(s.admin_password(), AdminPassword::Pbkdf2(&[9; 56]));
    assert_eq!(s.provisioning().unwrap().server_url, "sip:proxy@192.0.2.1");
    assert_eq!(s.state(), Some(&[8, 1][..]));
    assert_eq!(s.factory().unwrap().g729_authorized, Some(true));
    assert_eq!(s.warnings().count(), 0);
}

#[test]
fn unreadable_record_is_set_aside_and_absent() {
    let backend = MemBackend::default();
    {
        let mut m = backend.0.borrow_mut();
        // A length-delimited field that runs past the end.
        m.records
            .insert(Kind::KIND_LOCAL as i32, vec![0x0a, 0x7f, 1]);
        m.records
            .insert(Kind::KIND_IDENTITY as i32, identity().encode_to_vec());
    }
    let s = ConfigStore::open(backend.records(), defaults());
    assert_eq!(s.local(), None);
    assert_eq!(s.identity(), Some(&identity()));
    assert_eq!(
        s.config().config.get_path("logging.port"),
        Ok(Some("3".into()))
    );
    let warnings: Vec<_> = s.warnings().collect();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("local"), "{warnings:?}");

    let shared = SharedStore::<NoopRawMutex>::new(s);
    shared
        .lock(|s| s.set_many(&[("logging.port", "5")]))
        .unwrap();
    block_on(Writer::new(&shared, backend.clone()).flush()).unwrap();
    assert_eq!(
        backend.ops(),
        [Op::SetAside(Kind::KIND_LOCAL), Op::Store(Kind::KIND_LOCAL)]
    );
    let s = ConfigStore::open(backend.records(), defaults());
    assert_eq!(s.warnings().count(), 0);
    assert!(s.local().is_some());
}

#[test]
fn locked_paths_refuse_local_writes() {
    let mut s = ConfigStore::open(vec![], defaults());
    s.set_many(&[("logging.port", "6")]).unwrap();
    s.update_provisioning(provisioned(phone_locking(
        "logging",
        "logging.enabled",
        "true",
    )));
    // logging.port is under the locked message: refused, and the whole
    // change with it.
    assert_eq!(
        s.set_many(&[("lines.1.hold", "true"), ("logging.port", "7")])
            .err(),
        Some(ConfigError::Locked("logging.port".into()))
    );
    assert_eq!(
        s.unset("logging.port").err(),
        Some(ConfigError::Locked("logging.port".into()))
    );
    let c = s.config();
    assert_eq!(c.config.get_path("lines.1.hold"), Ok(None));
    // The defaults' value: the local one is masked.
    assert_eq!(c.config.get_path("logging.port"), Ok(Some("3".into())));

    assert!(matches!(
        s.set_many(&[("lines.1.hold", "true"), ("lines.1.hold", "maybe")]),
        Err(ConfigError::Path { .. })
    ));
    assert_eq!(s.config().config.get_path("lines.1.hold"), Ok(None));
}

#[test]
fn typed_writes_under_a_lock_are_refused() {
    let mut s = ConfigStore::open(vec![], defaults());
    s.update_provisioning(provisioned(phone_locking(
        "lines.2.hold",
        "lines.2.hold",
        "true",
    )));
    let c = s
        .update_local(|c| c.set_path("lines.2.transfer", "false").unwrap())
        .unwrap();
    assert_eq!(
        c.config.get_path("lines.2.transfer"),
        Ok(Some("false".into()))
    );
    assert_eq!(
        s.update_local(|c| {
            c.set_path("logging.port", "9").unwrap();
            c.set_path("lines.02.hold", "false").unwrap();
        })
        .err(),
        Some(ConfigError::Locked("lines.2.hold".into()))
    );
    assert_eq!(
        s.config().config.get_path("logging.port"),
        Ok(Some("3".into()))
    );
}

/// The migration marker is its own record, so setting aside an unreadable
/// `Local` does not make the stock settings look untaken.
#[test]
fn migration_mark_outlives_an_unreadable_local() {
    let backend = MemBackend::default();
    let mut s = ConfigStore::open(vec![], defaults());
    assert!(!s.migrated());
    s.set_many(&[("logging.port", "6")]).unwrap();
    s.set_migrated();
    let shared = SharedStore::<NoopRawMutex>::new(s);
    block_on(Writer::new(&shared, backend.clone()).flush()).unwrap();
    assert_eq!(
        backend.ops(),
        [Op::Store(Kind::KIND_LOCAL), Op::Store(Kind::KIND_MIGRATION)]
    );

    backend
        .0
        .borrow_mut()
        .records
        .insert(Kind::KIND_LOCAL as i32, vec![0x0a, 0x7f, 1]);
    let s = ConfigStore::open(backend.records(), defaults());
    assert_eq!(s.local(), None);
    assert!(s.migrated());
}

#[test]
fn unchanged_values_write_nothing() {
    let mut s = ConfigStore::open(vec![], defaults());
    s.set_many(&[("logging.port", "6")]).unwrap();
    let shared = SharedStore::<NoopRawMutex>::new(s);
    let backend = MemBackend::default();
    let writer = Writer::new(&shared, backend.clone());
    block_on(writer.flush()).unwrap();
    shared.lock(|s| {
        s.set_many(&[("logging.port", "6")]).unwrap();
        s.set_ip(Some([192, 0, 2, 7].into()));
        assert!(!s.is_dirty());
    });
}

#[test]
fn network_profile_follows_the_address() {
    let mut profile = Config::default();
    profile.set_path("logging.port", "1").unwrap();
    let phone = PhoneConfig {
        networks: vec![NetworkProfile {
            id: "office".into(),
            cidr: "192.0.2.0/24".into(),
            config: profile.into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut s = ConfigStore::open(vec![], defaults());
    s.update_provisioning(provisioned(phone));
    assert_eq!(s.config().profile, None);
    let c = s.set_ip(Some([192, 0, 2, 7].into()));
    assert_eq!(c.profile.as_deref(), Some("office"));
    assert_eq!(c.config.get_path("logging.port"), Ok(Some("1".into())));
}

#[test]
fn admin_password_precedence() {
    let mut s = ConfigStore::open(vec![], Config::default());
    assert_eq!(
        s.admin_password(),
        AdminPassword::Plain(DEFAULT_ADMIN_PASSWORD)
    );

    let mut phone = PhoneConfig::default();
    phone
        .config
        .get_or_insert_default()
        .set_path("access.admin_password", "served")
        .unwrap();
    s.update_provisioning(provisioned(phone));
    assert_eq!(s.admin_password(), AdminPassword::Plain("served"));

    s.set_admin_password(Some(local::AdminPassword::HtdigestHa1("ab12".into())));
    assert_eq!(s.admin_password(), AdminPassword::HtdigestHa1("ab12"));

    s.update_provisioning(provisioned(phone_locking(
        "access.admin_password",
        "access.admin_password",
        "locked",
    )));
    assert_eq!(s.admin_password(), AdminPassword::Plain("locked"));
}

#[test]
fn factory_reset_removes_all_but_kept_kinds() {
    let mut s = ConfigStore::open(vec![], defaults());
    s.set_identity(identity());
    s.set_many(&[("logging.port", "6")]).unwrap();
    s.update_provisioning(provisioned(PhoneConfig::default()));
    let shared = SharedStore::<NoopRawMutex>::new(s);
    let backend = MemBackend::default();
    let writer = Writer::new(&shared, backend.clone());
    block_on(writer.flush()).unwrap();

    let c = shared.lock(|s| {
        s.factory_reset(&[Kind::KIND_IDENTITY]);
        s.config()
    });
    assert_eq!(c.config.get_path("logging.port"), Ok(Some("3".into())));
    block_on(writer.flush()).unwrap();
    let kinds: Vec<Kind> = backend.records().into_iter().map(|(k, _)| k).collect();
    assert_eq!(kinds, [Kind::KIND_IDENTITY]);
}

/// Records are written in the order of their oldest unwritten change, and
/// a record changed again before its write keeps its place.
#[test]
fn flush_writes_oldest_change_first() {
    let shared = SharedStore::<NoopRawMutex>::new(ConfigStore::open(vec![], defaults()));
    shared.lock(|s| {
        s.set_identity(identity());
        s.update_provisioning(provisioned(PhoneConfig::default()));
        s.set_many(&[("logging.port", "6")]).unwrap();
        s.set_identity(Identity::default());
        s.remove(Kind::KIND_PROVISIONING);
    });
    let backend = MemBackend::default();
    block_on(Writer::new(&shared, backend.clone()).flush()).unwrap();
    assert_eq!(
        backend.ops(),
        [
            Op::Store(Kind::KIND_IDENTITY),
            Op::Remove(Kind::KIND_PROVISIONING),
            Op::Store(Kind::KIND_LOCAL),
        ]
    );
}

/// A change made while its record is being written is written again.
#[test]
fn change_during_a_write_stays_dirty() {
    struct Racing<'a> {
        inner: MemBackend,
        store: &'a SharedStore<NoopRawMutex>,
    }
    impl Backend for Racing<'_> {
        type Error = &'static str;
        async fn load_all(&mut self) -> Result<Vec<(Kind, Vec<u8>)>, Self::Error> {
            self.inner.load_all().await
        }
        async fn store(&mut self, kind: Kind, bytes: &[u8]) -> Result<(), Self::Error> {
            if self.inner.ops().is_empty() {
                self.store
                    .lock(|s| s.set_many(&[("logging.port", "7")]))
                    .unwrap();
            }
            self.inner.store(kind, bytes).await
        }
        async fn remove(&mut self, kind: Kind) -> Result<(), Self::Error> {
            self.inner.remove(kind).await
        }
    }

    let shared = SharedStore::<NoopRawMutex>::new(ConfigStore::open(vec![], defaults()));
    shared
        .lock(|s| s.set_many(&[("logging.port", "6")]))
        .unwrap();
    let backend = MemBackend::default();
    let writer = Writer::new(
        &shared,
        Racing {
            inner: backend.clone(),
            store: &shared,
        },
    );
    block_on(writer.flush()).unwrap();
    assert_eq!(
        backend.ops(),
        [Op::Store(Kind::KIND_LOCAL), Op::Store(Kind::KIND_LOCAL)]
    );
    let s = ConfigStore::open(backend.records(), defaults());
    assert_eq!(
        s.config().config.get_path("logging.port"),
        Ok(Some("7".into()))
    );
}

/// Runs `writer.run()` next to `test` until `test` ends.
fn with_writer<B: Backend>(writer: &Writer<'_, NoopRawMutex, B>, test: impl Future<Output = ()>) {
    match block_on(select(writer.run(), test)) {
        Either::First(never) => never,
        Either::Second(()) => {}
    }
}

#[test]
fn changes_coalesce_and_are_written_behind() {
    let shared = SharedStore::<NoopRawMutex>::new(ConfigStore::open(vec![], defaults()));
    let backend = MemBackend::default();
    let writer = Writer::new(&shared, backend.clone());
    with_writer(&writer, async {
        let start = Instant::now();
        for level in 1..=5 {
            shared
                .lock(|s| s.set_many(&[("logging.port", &level.to_string())]))
                .unwrap();
            Timer::after(Duration::from_millis(100)).await;
        }
        assert!(
            backend.ops().is_empty(),
            "written before the changes settled"
        );
        Timer::after(Duration::from_millis(1500)).await;
        let m = backend.0.borrow();
        assert_eq!(m.ops.len(), 1, "{:?}", m.ops);
        assert!(m.ops[0].1 - start >= std::time::Duration::from_millis(900));
    });
    let s = ConfigStore::open(backend.records(), defaults());
    assert_eq!(
        s.config().config.get_path("logging.port"),
        Ok(Some("5".into()))
    );
}

#[test]
fn failed_write_is_retried_and_warned() {
    let shared = SharedStore::<NoopRawMutex>::new(ConfigStore::open(vec![], defaults()));
    let backend = MemBackend::default();
    backend.0.borrow_mut().fail = 2;
    let writer = Writer::new(&shared, backend.clone());
    with_writer(&writer, async {
        shared
            .lock(|s| s.set_many(&[("logging.port", "6")]))
            .unwrap();
        Timer::after(Duration::from_millis(1500)).await;
        assert_eq!(backend.ops().len(), 1);
        shared.lock(|s| {
            assert!(s.is_dirty());
            let warnings: Vec<_> = s.warnings().collect();
            assert!(warnings[0].contains("injected"), "{warnings:?}");
        });
        // Retries after one second, then after two.
        Timer::after(Duration::from_millis(3500)).await;
        assert_eq!(backend.ops().len(), 3);
        shared.lock(|s| {
            assert!(!s.is_dirty());
            assert_eq!(s.warnings().count(), 0);
        });
    });
}

/// Runs the work on a thread of its own.
struct Thread;

impl Blocking for Thread {
    async fn run<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R {
        let caller = std::thread::current().id();
        std::thread::spawn(move || {
            assert_ne!(std::thread::current().id(), caller);
            f()
        })
        .join()
        .unwrap()
    }
}

#[test]
fn file_backend_round_trip_and_set_aside() {
    let dir = tempfile::tempdir().unwrap();
    let nvdata = Nvdata::new(dir.path());
    let config_dir = dir.path().join("opendeskphone/config");
    let mut backend = FileBackend::new(&nvdata, Thread);
    assert_eq!(block_on(backend.load_all()).unwrap(), []);

    block_on(backend.store(Kind::KIND_LOCAL, b"local")).unwrap();
    block_on(backend.store(Kind::KIND_STATE, b"state")).unwrap();
    block_on(backend.store(Kind::KIND_LOCAL, b"local 2")).unwrap();
    assert_eq!(
        block_on(backend.load_all()).unwrap(),
        [
            (Kind::KIND_LOCAL, b"local 2".to_vec()),
            (Kind::KIND_STATE, b"state".to_vec()),
        ]
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(config_dir.join("local.pb"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    block_on(backend.set_aside(Kind::KIND_LOCAL)).unwrap();
    assert_eq!(
        std::fs::read(config_dir.join("local.pb.bad")).unwrap(),
        b"local 2"
    );
    block_on(backend.remove(Kind::KIND_STATE)).unwrap();
    block_on(backend.remove(Kind::KIND_STATE)).unwrap();
    block_on(backend.set_aside(Kind::KIND_STATE)).unwrap();
    assert_eq!(block_on(backend.load_all()).unwrap(), []);
}
