use std::net::Ipv4Addr;

use dpma_proto::config::{self as pb, Fields as _};
use embassy_futures::block_on;
use opendeskphone_config::nvstore::{Factory, Inline, Provisioning};
use opendeskphone_config::{
    AdminPassword, ConfigError, ConfigStore, IdleSoftkey, Model, Nvdata, SavedTime, SettingSource,
    ThemeChoice, Writer,
};
use tempfile::TempDir;

fn store(model: Model) -> (TempDir, ConfigStore) {
    let dir = tempfile::tempdir().unwrap();
    let nv = Nvdata::new(dir.path());
    nv.ensure_layout().unwrap();
    let store = ConfigStore::open(nv, model).unwrap();
    (dir, store)
}

fn flush(s: &ConfigStore) {
    let shared = s.shared();
    block_on(Writer::new(&shared, s.backend(Inline)).flush()).unwrap();
}

fn reopen(s: &ConfigStore) -> ConfigStore {
    flush(s);
    ConfigStore::open(s.nvdata().clone(), s.model()).unwrap()
}

/// A provisioned configuration of the settings given, by path.
fn phone(settings: &[(&str, &str)], locked: &[&str]) -> pb::PhoneConfig {
    let mut config = pb::Config::default();
    for (path, value) in settings {
        config.set_path(path, value).unwrap();
    }
    pb::PhoneConfig {
        config: config.into(),
        locked: locked
            .iter()
            .map(|p| pb::LockedPath {
                path: (*p).to_owned(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

fn provision(
    s: &mut ConfigStore,
    config: pb::PhoneConfig,
) -> std::sync::Arc<opendeskphone_config::Config> {
    s.update_provisioning(|p| {
        p.server_url = "sip:pbx.example.com".into();
        p.config = config.into();
    })
}

#[test]
fn local_settings_persist_and_unset_returns_the_default() {
    let (_d, mut s) = store(Model::D60);
    let g0 = s.config().generation();
    let c = s.set("audio.ringer_volume", "7").unwrap();
    assert!(c.generation() > g0);
    assert_eq!(c.get("audio.ringer_volume").as_deref(), Some("7"));
    assert_eq!(c.source("audio.ringer_volume"), SettingSource::Local);

    let mut s = reopen(&s);
    assert_eq!(s.get("audio.ringer_volume").as_deref(), Some("7"));
    assert!(s.has_local());

    let c = s.unset("audio.ringer_volume").unwrap();
    assert_eq!(c.get("audio.ringer_volume").as_deref(), Some("5"));
    assert_eq!(c.source("audio.ringer_volume"), SettingSource::Default);

    assert!(matches!(
        s.set("audio.no_such_setting", "1"),
        Err(ConfigError::Refused(_))
    ));
    assert!(matches!(
        s.set("audio.ringer_volume", "loud"),
        Err(ConfigError::Refused(_))
    ));
}

#[test]
fn locked_settings_refuse_local_changes() {
    let (_d, mut s) = store(Model::D60);
    let c = provision(
        &mut s,
        phone(
            &[
                ("audio.ringer_volume", "3"),
                ("time.time_zone", "America/Denver"),
            ],
            &["audio.ringer_volume", "accounts"],
        ),
    );
    assert_eq!(c.get("audio.ringer_volume").as_deref(), Some("3"));
    assert_eq!(c.source("audio.ringer_volume"), SettingSource::Provisioned);
    assert!(c.locked("audio.ringer_volume"));
    assert!(matches!(
        s.set("audio.ringer_volume", "7"),
        Err(ConfigError::Refused(_))
    ));
    assert!(matches!(
        s.set_local_accounts(Vec::new()),
        Err(ConfigError::Refused(_))
    ));

    // An unlocked provisioned setting yields to a local one.
    let c = s.set("time.time_zone", "Europe/Berlin").unwrap();
    assert_eq!(c.time().time_zone, "Europe/Berlin");
    let c = s.unset("time.time_zone").unwrap();
    assert_eq!(c.time().time_zone, "America/Denver");

    let c = s.forget_provisioning();
    assert!(!c.locked("audio.ringer_volume") && s.provisioning().is_none());
    assert_eq!(c.get("audio.ringer_volume").as_deref(), Some("5"));
}

#[test]
fn the_network_profile_follows_the_address() {
    let (_d, mut s) = store(Model::D60);
    let mut office = pb::Config::default();
    office.set_path("logging.server", "10.10.0.5").unwrap();
    let mut p = phone(&[("logging.enabled", "true")], &[]);
    p.networks.push(pb::NetworkProfile {
        id: "office".into(),
        cidr: "10.10.0.0/16".into(),
        config: office.into(),
        ..Default::default()
    });
    let c = provision(&mut s, p);
    assert_eq!(c.selected_network(), None);
    assert!(!c.logging().remote_enabled);

    let c = s.set_ip(Some(Ipv4Addr::new(10, 10, 4, 2)));
    assert_eq!(c.selected_network(), Some("office"));
    assert!(c.logging().remote_enabled);
    assert_eq!(c.logging().server.as_deref(), Some("10.10.0.5"));

    let c = s.set_ip(Some(Ipv4Addr::new(192, 168, 1, 2)));
    assert_eq!(c.selected_network(), None);
}

#[test]
fn model_defaults_overlay_the_base() {
    let (_d, d40) = store(Model::D40);
    let (_e, d60) = store(Model::D60);
    let (_f, d65) = store(Model::D65);
    let timeout = |s: &ConfigStore| s.get("display.backlight_timeout_seconds");
    assert_eq!(timeout(&d40).as_deref(), Some("30"));
    assert_eq!(timeout(&d60).as_deref(), Some("60"));
    assert_eq!(d65.get("blf.page_line_keys").as_deref(), Some("true"));
    assert_eq!(d60.get("blf.page_line_keys").as_deref(), Some("false"));
}

#[test]
fn g729_needs_the_factory_authorization() {
    let (_d, mut s) = store(Model::D60);
    let has_g729 = |c: &opendeskphone_config::Config| {
        c.enabled_codecs().iter().any(|codec| codec.id == "G729")
    };
    assert!(!has_g729(&s.config()));
    let c = s.set_factory(Factory {
        g729_authorized: Some(true),
        ..Default::default()
    });
    assert!(has_g729(&c) && c.sip().g729_authorized);
}

/// A model's `codecs` replaces the base list as a whole.
#[test]
fn every_model_offers_the_common_codecs() {
    for model in Model::ALL.into_iter().filter(|m| m.is_phone()) {
        let (_d, s) = store(model);
        let codecs = s.config().enabled_codecs();
        for id in ["PCMU", "PCMA", "G722"] {
            assert!(codecs.iter().any(|c| c.id == id), "{model:?}: {id}");
        }
    }
}

#[test]
fn local_accounts_replace_the_provisioned_lines() {
    let (_d, mut s) = store(Model::D60);
    let account = |line: u32, user: &str| pb::Account {
        index: Some(line),
        username: Some(user.into()),
        ..Default::default()
    };
    assert!(matches!(
        s.set_local_accounts(vec![account(3, "3")]),
        Err(ConfigError::NoSuchLine {
            index: Some(3),
            max: 2
        })
    ));
    let mut p = phone(&[], &[]);
    p.config.get_or_insert_default().accounts = pb::Accounts {
        items: vec![account(1, "100"), account(2, "200")],
        ..Default::default()
    }
    .into();
    provision(&mut s, p);
    let users = |c: &opendeskphone_config::Config| -> Vec<String> {
        c.accounts().into_iter().map(|a| a.username).collect()
    };
    let c = s.set_local_accounts(vec![account(1, "101")]).unwrap();
    assert_eq!(users(&c), ["101"]);
    let c = s.clear_local_accounts().unwrap();
    assert_eq!(users(&c), ["100", "200"]);
}

#[test]
fn provisioned_ssh_keys_are_mirrored_next_to_local_ones() {
    const ALICE: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa alice@laptop";
    const BOB: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb bob@desk";
    let (_d, mut s) = store(Model::D60);
    let nv = s.nvdata().clone();
    nv.write_authorized_keys(&[BOB.to_owned()]).unwrap();

    let mut p = phone(&[], &[]);
    p.config
        .get_or_insert_default()
        .access
        .get_or_insert_default()
        .ssh_keys = pb::SshKeys {
        items: [ALICE, BOB, "not a key"]
            .into_iter()
            .map(|k| pb::SshKey {
                key: Some(k.into()),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
    .into();
    provision(&mut s, p);
    assert_eq!(
        nv.read_string(opendeskphone_config::store::PROVISIONED_SSH_KEYS_FILE)
            .unwrap()
            .unwrap(),
        format!("{ALICE}\n{BOB}\n")
    );
    assert_eq!(s.ssh_authorized_keys().unwrap(), [BOB, ALICE]);

    s.forget_provisioning();
    assert!(!nv.exists(opendeskphone_config::store::PROVISIONED_SSH_KEYS_FILE));
}

#[test]
fn idle_softkeys_without_a_usable_entry_are_the_models() {
    let (_d, mut s) = store(Model::D60);
    let default = s.config().idle_softkeys();
    assert_eq!(default.source, SettingSource::Default);

    let c = s
        .update_local(|c| {
            c.display.get_or_insert_default().idle_softkeys = pb::IdleSoftkeys {
                items: vec![pb::IdleSoftkey::default()],
                ..Default::default()
            }
            .into()
        })
        .unwrap();
    let keys = c.idle_softkeys();
    assert_eq!(
        (keys.keys, keys.source, keys.skipped),
        (default.keys.clone(), SettingSource::Default, 1)
    );

    let c = s
        .update_local(|c| {
            c.display.get_or_insert_default().idle_softkeys = pb::IdleSoftkeys {
                items: vec![
                    IdleSoftkey::App("Weather".into()).to_config(),
                    pb::IdleSoftkey::default(),
                ],
                ..Default::default()
            }
            .into()
        })
        .unwrap();
    let keys = c.idle_softkeys();
    assert_eq!(keys.keys, [IdleSoftkey::App("Weather".into())]);
    assert_eq!((keys.source, keys.skipped), (SettingSource::Local, 1));
}

#[test]
fn wifi_networks_saved_on_the_phone_come_first() {
    let (_d, mut s) = store(Model::D60);
    provision(
        &mut s,
        phone(
            &[
                ("wifi.Office.security", "WIFI_SECURITY_WPA2_PERSONAL"),
                ("wifi.Office.passphrase", "provisioned"),
                ("wifi.Lobby.security", "WIFI_SECURITY_OPEN"),
                ("wifi.Short.security", "WIFI_SECURITY_WPA2_PERSONAL"),
                ("wifi.Short.passphrase", "short"),
            ],
            &[],
        ),
    );
    let c = s
        .set_many(&[
            ("wifi.Home.security", "WIFI_SECURITY_WPA2_PERSONAL"),
            ("wifi.Home.passphrase", "home passphrase"),
            ("wifi.Office.passphrase", "local passphrase"),
        ])
        .unwrap();
    let found: Vec<(String, String, SettingSource)> = c
        .wifi_networks()
        .into_iter()
        .map(|n| (n.ssid, n.passphrase, n.source))
        .collect();
    assert_eq!(
        found,
        [
            (
                "Home".into(),
                "home passphrase".into(),
                SettingSource::Local
            ),
            (
                "Office".into(),
                "local passphrase".into(),
                SettingSource::Local
            ),
            ("Lobby".into(), String::new(), SettingSource::Provisioned),
        ]
    );
    let provisioned: Vec<String> = c
        .provisioned_wifi_networks()
        .into_iter()
        .map(|n| n.passphrase)
        .collect();
    assert_eq!(provisioned, ["provisioned", ""]);
}

#[test]
fn a_static_address_must_be_a_host_on_its_network() {
    let (_d, mut s) = store(Model::D60);
    assert_eq!(s.config().static_ipv4(), None);
    let c = s
        .set_many(&[
            ("network.dhcp", "false"),
            ("network.static_ipv4.address", "10.0.0.0"),
            ("network.static_ipv4.prefix_length", "24"),
        ])
        .unwrap();
    assert_eq!(c.static_ipv4(), None);
    s.set_many(&[
        ("network.static_ipv4.address", "10.0.0.20"),
        ("network.static_ipv4.gateway", "10.0.0.1"),
    ])
    .unwrap();
    let c = s
        .set("network.static_ipv4.dns", r#"["10.0.0.1", "10.0.0.1"]"#)
        .unwrap();
    let ip = c.static_ipv4().unwrap();
    assert_eq!(
        (ip.address, ip.prefix_len),
        (Ipv4Addr::new(10, 0, 0, 20), 24)
    );
    assert_eq!(ip.dns, [Ipv4Addr::new(10, 0, 0, 1)]);
    assert_eq!(ip.source, SettingSource::Local);
}

#[test]
fn a_local_theme_overrides_an_unlocked_provisioned_picture() {
    let (_d, mut s) = store(Model::D60);
    assert_eq!(
        s.config().theme().choice,
        ThemeChoice::Builtin(String::new())
    );
    let c = provision(
        &mut s,
        phone(
            &[
                ("display.wallpaper.url", "http://pbx/wall.png"),
                ("display.theme", "Dusk"),
            ],
            &[],
        ),
    );
    assert_eq!(c.theme().choice, ThemeChoice::Picture);
    assert_eq!(c.theme().builtin, "dusk");

    let c = s.set("display.theme", "dawn").unwrap();
    let theme = c.theme();
    assert_eq!(
        (theme.choice, theme.source),
        (ThemeChoice::Builtin("dawn".into()), SettingSource::Local)
    );

    let c = provision(
        &mut s,
        phone(
            &[("display.wallpaper.url", "http://pbx/wall.png")],
            &["display.wallpaper"],
        ),
    );
    let theme = c.theme();
    assert_eq!((theme.choice, theme.locked), (ThemeChoice::Picture, true));
}

#[test]
fn the_admin_password_set_on_the_phone_survives_a_restart() {
    let (_d, mut s) = store(Model::D60);
    assert!(matches!(s.admin_password(), AdminPassword::Plain(_)));
    s.set_admin_password_ha1("0123456789abcdef0123456789abcdef".into());
    assert_eq!(
        reopen(&s).admin_password(),
        AdminPassword::HtdigestHa1("0123456789abcdef0123456789abcdef".into())
    );
    s.set_admin_password_hash(Some(b"P1hash".to_vec()));
    let mut s = reopen(&s);
    assert_eq!(
        s.admin_password(),
        AdminPassword::Pbkdf2(b"P1hash".to_vec())
    );
    s.set_admin_password_hash(None);
    assert!(matches!(s.admin_password(), AdminPassword::Plain(_)));
}

#[test]
fn provisioning_survives_a_restart() {
    let (_d, mut s) = store(Model::D60);
    provision(&mut s, phone(&[("audio.ringer_volume", "2")], &[]));
    s.update_provisioning(|p| p.token = "t0k".into());
    let s = reopen(&s);
    let p: Provisioning = s.provisioning().unwrap();
    assert_eq!(
        (p.server_url.as_str(), p.token.as_str()),
        ("sip:pbx.example.com", "t0k")
    );
    assert_eq!(s.get("audio.ringer_volume").as_deref(), Some("2"));
}

#[test]
fn nvdata_files() {
    let dir = tempfile::tempdir().unwrap();
    let nv = Nvdata::new(dir.path());
    nv.ensure_layout().unwrap();

    nv.write(
        "etc/enet.cfg",
        b"ENETCFG_MAC=00:0f:d3:01:02:03\nENETCFG_DHCP=1\nENETCFG_IPADDR=\n",
    )
    .unwrap();
    assert_eq!(nv.mac().unwrap(), Some([0x00, 0x0f, 0xd3, 1, 2, 3]));
    let mut cfg = nv.enet_cfg().unwrap().unwrap();
    assert!(cfg.dhcp());
    cfg.set("ENETCFG_DHCP", "0");
    nv.write_enet_cfg(&cfg).unwrap();
    assert_eq!(
        nv.read_string("etc/enet.cfg").unwrap().unwrap(),
        "ENETCFG_MAC=00:0f:d3:01:02:03\nENETCFG_DHCP=0\nENETCFG_IPADDR=\n"
    );

    let t = SavedTime::parse("Nov 12 16:14:43 2026\n").unwrap();
    assert_eq!(t.to_unix_utc(), 1_794_500_083);
    assert_eq!(SavedTime::from_unix_utc(1_794_500_083), t);
    assert_eq!(t.to_text(), "Nov 12 16:14:43 2026\n");
    nv.write_systime(&t).unwrap();
    assert_eq!(nv.systime().unwrap(), Some(t));

    nv.write_reboot_reason("dphone", "firmware update").unwrap();
    assert_eq!(
        nv.reboot_reason().unwrap().as_deref(),
        Some("dphone: firmware update")
    );

    // .tmp files are never read.
    std::fs::write(dir.path().join("config.xml.tmp"), b"<config>").unwrap();
    assert!(nv.read("config.xml.tmp").is_err());
    assert!(!nv.list("").unwrap().contains(&"config.xml.tmp".to_owned()));

    // A private file is readable by its owner alone from the start.
    nv.write_private("opendeskphone/secret", b"key").unwrap();
    assert_eq!(
        nv.read("opendeskphone/secret").unwrap().as_deref(),
        Some(&b"key"[..])
    );
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(nv.path("opendeskphone/secret"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    std::fs::write(
        nv.path("opendeskphone/authorized_keys"),
        "# c\n\nssh-ed25519 AAAA dev\n",
    )
    .unwrap();
    assert_eq!(nv.authorized_keys().unwrap(), ["ssh-ed25519 AAAA dev"]);
}

#[test]
fn factory_reset_follows_stock_and_keeps_the_board_facts() {
    let (dir, mut s) = store(Model::D60);
    s.set("audio.ringer_volume", "7").unwrap();
    s.set_factory(Factory {
        g729_authorized: Some(true),
        ..Default::default()
    });
    flush(&s);
    let nv = s.nvdata().clone();
    for f in [
        "etc/enet.cfg",
        "etc/.passwd",
        "reboot_reason",
        "phoneservice_lockdown",
        "g729-legacy-support.xml",
        "g729-config.xml",
        "if-setup-debug",
        "ui-config.xml",
        "certs/a.pem",
        "appdata/x/y",
        "root/.ssh/authorized_keys",
        "opendeskphone/authorized_keys",
        "opendeskphone/trial",
    ] {
        nv.write(f, b"x").unwrap();
    }
    assert!(!ConfigStore::run_pending_factory_reset(&nv, &[]).unwrap());
    nv.request_factory_reset().unwrap();
    assert!(ConfigStore::run_pending_factory_reset(&nv, &["opendeskphone/trial"]).unwrap());

    let mut left = Vec::new();
    fn walk(base: &std::path::Path, p: &std::path::Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(p).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_dir() {
                walk(base, &e.path(), out);
            } else {
                out.push(
                    e.path()
                        .strip_prefix(base)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    walk(dir.path(), dir.path(), &mut left);
    left.sort();
    assert_eq!(
        left,
        [
            "etc/enet.cfg",
            "g729-config.xml",
            "g729-legacy-support.xml",
            "if-setup-debug",
            "opendeskphone/config/factory.pb",
            "opendeskphone/trial",
            "phoneservice_lockdown",
            "reboot_reason",
        ]
    );
    assert!(!nv.factory_reset_requested());
    let s = ConfigStore::open(nv, Model::D60).unwrap();
    assert!(!s.has_local() && s.config().sip().g729_authorized);
}

#[test]
fn a_contact_list_renders_as_the_document_the_readers_parse() {
    let list = pb::ContactList {
        groups: vec![pb::ContactGroup {
            id: "example".into(),
            name: "Example".into(),
            contacts: vec![pb::Contact {
                id: "1001".into(),
                first_name: "Reception & Front".into(),
                contact_type: "sip".into(),
                subscribe_to: "1001".into(),
                can_pickup_ringing: true,
                numbers: vec![
                    pb::ContactNumber {
                        dial: "1001".into(),
                        label: "Extension".into(),
                        primary: false,
                        ..Default::default()
                    },
                    pb::ContactNumber {
                        dial: "5551001".into(),
                        label: "Cell".into(),
                        primary: true,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let doc = opendeskphone_config::contacts::contact_list_document(&list);
    let groups = opendeskphone_config::contacts::parse_contacts(&doc).unwrap();
    assert_eq!(
        (groups[0].id.as_str(), groups[0].group_name.as_str()),
        ("example", "Example")
    );
    let c = &groups[0].contacts[0];
    assert_eq!(
        (
            c.first_name.as_str(),
            c.last_name.as_str(),
            c.subscribe_to.as_deref()
        ),
        ("Reception & Front", "", Some("1001"))
    );
    assert!(c.can_pickup_ringing);
    assert_eq!(c.primary_number().unwrap().dial, "5551001");
}

const BASE: &[u8] = b"# base bundle\n\nFirst CA\n-----BEGIN CERTIFICATE-----\nQkFTRTE=\n-----END CERTIFICATE-----\n\nSecond CA\n-----BEGIN CERTIFICATE-----\nQkFTRTI=\n-----END CERTIFICATE-----\n";

fn cert(label: &str, pem: &str) -> pb::Cert {
    pb::Cert {
        label: Some(label.into()),
        pem: Some(pem.into()),
        ..Default::default()
    }
}

fn certs(
    s: &mut ConfigStore,
    trusted: Vec<pb::Cert>,
    client_certs: Vec<pb::Cert>,
    client_keys: Vec<pb::Cert>,
) -> std::sync::Arc<opendeskphone_config::Config> {
    let list = |items| pb::CertList {
        items,
        ..Default::default()
    };
    let mut p = phone(&[], &[]);
    p.config.get_or_insert_default().certs = pb::Certs {
        trusted: list(trusted).into(),
        client_certs: list(client_certs).into(),
        client_keys: list(client_keys).into(),
        ..Default::default()
    }
    .into();
    provision(s, p)
}

fn blocks(bundle: &[u8], body: &str) -> usize {
    String::from_utf8_lossy(bundle)
        .matches(&format!(
            "-----BEGIN CERTIFICATE-----\n{body}\n-----END CERTIFICATE-----\n"
        ))
        .count()
}

fn wrapped(body: &str) -> String {
    format!("\n-----BEGIN CERTIFICATE-----\n{body}\n-----END CERTIFICATE-----\n")
}

/// The roots TLS clients get, with what is on disk.
fn roots(nv: &Nvdata, cfg: &opendeskphone_config::Config, base: Option<&[u8]>) -> Vec<u8> {
    opendeskphone_config::trust::roots(cfg, base, nv.trust_bundle().unwrap().as_deref())
}

#[test]
fn provisioned_certificates_are_kept_in_stocks_layout() {
    let (_d, mut s) = store(Model::D60);
    let nv = s.nvdata().clone();
    let base = b"# base bundle\n-----BEGIN CERTIFICATE-----\nQkFTRQ==\n-----END CERTIFICATE-----\n";

    // Without certificates or a base bundle, no file is created.
    assert!(nv.update_trust(&s.config(), None).unwrap().is_empty());
    assert_eq!(nv.trust_bundle().unwrap(), None);

    let mut ca = cert(
        "pbx-ca",
        "-----BEGIN CERTIFICATE-----\nQ0E=\n-----END CERTIFICATE-----\n",
    );
    ca.md5 = Some("0123456789abcdef0123456789abcdef".into());
    let mut client = cert("phone.crt", "Q0VSVA==");
    client.md5 = Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into());
    let cfg = certs(
        &mut s,
        vec![ca, cert("second", "Q0Ey")],
        vec![client],
        vec![
            cert(
                "phone.key",
                "-----BEGIN RSA PRIVATE KEY-----\nS0VZ\n-----END RSA PRIVATE KEY-----\n",
            ),
            cert("plain.key", "S0VZMg=="),
            cert("../escape", "eA=="),
        ],
    );

    let change = nv.update_trust(&cfg, Some(base)).unwrap();
    let mut written = change.written.clone();
    written.sort();
    assert_eq!(
        written,
        [
            "certs/certs.crt",
            "clientcerts/phone.crt",
            "clientcerts/phone.key",
            "clientcerts/plain.key",
            "md5s/pbx-ca",
            "md5s/phone.crt",
        ]
    );
    assert_eq!(change.skipped.len(), 1, "{:?}", change.skipped);

    let mut expect = base.to_vec();
    expect.extend_from_slice(wrapped("Q0E=").as_bytes());
    expect.extend_from_slice(wrapped("Q0Ey").as_bytes());
    assert_eq!(nv.trust_bundle().unwrap().unwrap(), expect);
    assert_eq!(
        nv.client_cert("phone.crt").unwrap().unwrap(),
        wrapped("Q0VSVA==").as_bytes()
    );
    assert_eq!(
        nv.client_cert("phone.key").unwrap().unwrap(),
        b"\n-----BEGIN RSA PRIVATE KEY-----\nS0VZ\n-----END RSA PRIVATE KEY-----\n"
    );
    assert_eq!(
        nv.client_cert("plain.key").unwrap().unwrap(),
        b"\n-----BEGIN PRIVATE KEY-----\nS0VZMg==\n-----END PRIVATE KEY-----\n"
    );
    assert_eq!(
        nv.cached_md5("pbx-ca").unwrap().as_deref(),
        Some("0123456789abcdef0123456789abcdef")
    );
    assert!(!nv.path("escape").exists());

    // An unchanged configuration writes no file again.
    assert!(nv.update_trust(&cfg, Some(base)).unwrap().is_empty());

    // A certificate the server withdraws leaves the bundle.
    let cfg = certs(&mut s, vec![cert("second", "Q0Ey")], vec![], vec![]);
    assert_eq!(
        nv.update_trust(&cfg, Some(base)).unwrap().written,
        ["certs/certs.crt"]
    );
    let text = String::from_utf8(nv.trust_bundle().unwrap().unwrap()).unwrap();
    assert!(text.contains("Q0Ey") && !text.contains("Q0E=\n"));
}

#[test]
fn trust_bundle_is_the_base_alone_without_provisioned_certificates() {
    let (_d, s) = store(Model::D60);
    let nv = s.nvdata().clone();
    // TLS clients trust the base before the bundle is written.
    assert_eq!(roots(&nv, &s.config(), Some(BASE)), BASE);
    assert_eq!(
        nv.update_trust(&s.config(), Some(BASE)).unwrap().written,
        ["certs/certs.crt"]
    );
    assert_eq!(nv.trust_bundle().unwrap().unwrap(), BASE);
    assert!(nv.update_trust(&s.config(), Some(BASE)).unwrap().is_empty());
}

#[test]
fn a_provisioned_certificate_the_base_has_is_listed_twice() {
    // Stock appends every certificate without comparing it with the base.
    let (_d, mut s) = store(Model::D60);
    let nv = s.nvdata().clone();
    let cfg = certs(
        &mut s,
        vec![cert("first", "QkFTRTE="), cert("again", "QkFTRTE=")],
        vec![],
        vec![],
    );
    nv.update_trust(&cfg, Some(BASE)).unwrap();
    let bundle = nv.trust_bundle().unwrap().unwrap();
    assert!(bundle.starts_with(BASE));
    assert_eq!(
        (blocks(&bundle, "QkFTRTE="), blocks(&bundle, "QkFTRTI=")),
        (3, 1)
    );
    assert_eq!(roots(&nv, &cfg, Some(BASE)), bundle);
}

#[test]
fn trust_bundle_written_by_stock_is_rebuilt_from_our_base() {
    let (_d, mut s) = store(Model::D60);
    let nv = s.nvdata().clone();
    let stock =
        b"# stock's bundle\n-----BEGIN CERTIFICATE-----\nU1RPQ0s=\n-----END CERTIFICATE-----\n";
    nv.write("certs/certs.crt", stock).unwrap();
    nv.write("certs/phonekey.pem", b"key").unwrap();
    let cfg = certs(&mut s, vec![cert("pbx-ca", "UEJY")], vec![], vec![]);

    let mut expect = BASE.to_vec();
    expect.extend_from_slice(wrapped("UEJY").as_bytes());
    assert_eq!(roots(&nv, &cfg, Some(BASE)), expect);
    assert_eq!(
        nv.update_trust(&cfg, Some(BASE)).unwrap().written,
        ["certs/certs.crt"]
    );
    assert_eq!(nv.trust_bundle().unwrap().unwrap(), expect);
    assert_eq!(nv.list("certs").unwrap(), ["certs.crt", "phonekey.pem"]);
}

#[test]
fn without_a_base_bundle_the_file_on_disk_is_kept_and_extended() {
    let (_d, mut s) = store(Model::D60);
    let nv = s.nvdata().clone();
    let cfg = certs(&mut s, vec![cert("pbx-ca", "UEJY")], vec![], vec![]);
    assert_eq!(roots(&nv, &cfg, None), wrapped("UEJY").as_bytes());
    nv.write("certs/certs.crt", BASE).unwrap();
    let mut expect = BASE.to_vec();
    expect.extend_from_slice(wrapped("UEJY").as_bytes());
    assert_eq!(roots(&nv, &cfg, None), expect);
}

#[test]
fn user_ringtones_are_the_sln16_files() {
    let (_d, s) = store(Model::D60);
    let nv = s.nvdata();
    assert!(nv.user_ringtones().unwrap().is_empty());
    nv.write("ringtones/Mine.sln16", &[1, 0, 2, 0]).unwrap();
    nv.write("ringtones/notes.txt", b"x").unwrap();
    assert_eq!(nv.user_ringtones().unwrap(), ["Mine"]);
    assert_eq!(nv.user_ringtone("Mine").unwrap().unwrap(), [1, 0, 2, 0]);
    assert_eq!(nv.user_ringtone("Other").unwrap(), None);
    assert!(nv.user_ringtone("../etc/enet.cfg").is_err());
}
