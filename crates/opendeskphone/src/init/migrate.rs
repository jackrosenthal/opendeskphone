//! The move of a D-series phone's settings into the configuration store:
//! the stock firmware's files in nvdata, and the files of Open Desk Phone
//! before the store.  The move runs once, marked by the store's migration
//! record, and only reads those files.  The mark is written after the
//! other records, so a power cut before it reruns the whole move.

use std::path::Path;

use buffa::EnumValue;
use log::{error, info, warn};
use opendeskphone_config::nvdata::{TLS_CERT_FILE, TLS_KEY_FILE, WEB_USER};
use opendeskphone_config::nvstore::{self, FileBackend, Inline};
use opendeskphone_config::pb::{self, Fields as _, stock};
use opendeskphone_config::saved::{self, THEME_SYNC_FILE};
use opendeskphone_config::settings::{self, IdleSoftkey};
use opendeskphone_config::store_records::{
    Factory, Identity, Local, Provisioning, ServerSource, local,
};
use opendeskphone_config::{Element, Model, Nvdata, SharedStore, Writer};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivatePkcs1KeyDer};

const DPMA_KEY_FILE: &str = "opendeskphone/dpma-identity-key.pem";
const DPMA_CERT_FILE: &str = "opendeskphone/dpma-identity-cert.pem";

/// Moves the settings under the nvdata root `root` into the store unless
/// they were moved before.
pub fn run(root: &Path) {
    let nv = Nvdata::new(root);
    let records = match nvstore::read_records(&nv) {
        Ok(records) => records,
        Err(e) => {
            error!("settings migration: {e}; it runs again at the next boot");
            return;
        }
    };
    let store = SharedStore::new(nvstore::ConfigStore::open(records, Default::default()));
    if store.lock(|s| s.migrated()) {
        return;
    }
    if let Err(e) = migrate(&nv, &store) {
        error!("settings migration: {e}; it runs again at the next boot");
        return;
    }
    match embassy_futures::block_on(Writer::new(&store, FileBackend::new(&nv, Inline)).flush()) {
        Ok(()) => info!("settings moved into the configuration store"),
        Err(e) => error!("settings migration: {e}; it runs again at the next boot"),
    }
}

fn migrate(nv: &Nvdata, store: &SharedStore) -> std::io::Result<()> {
    let old = old_settings(nv);
    if let Some(sync) = old.theme_sync.as_option() {
        nv.write(
            THEME_SYNC_FILE,
            saved::to_text("opendeskphone.settings.v1.ThemeSync", sync).as_bytes(),
        )?;
    }
    let (id, provisioning, factory, local) =
        (identity(nv), provisioning(nv), factory(nv), local(nv, &old));
    store.lock(|s| {
        if let Some(id) = id {
            s.set_identity(id);
        }
        if let Some(p) = provisioning {
            s.update_provisioning(|old| *old = p);
        }
        if let Some(f) = factory {
            s.set_factory(f);
        }
        s.set_local(local);
        s.set_migrated();
    });
    Ok(())
}

/// A file that exists and can be read.
fn read(nv: &Nvdata, rel: &str) -> Option<Vec<u8>> {
    nv.read(rel).unwrap_or_else(|e| {
        warn!("settings migration: {rel}: {e}");
        None
    })
}

fn read_xml(nv: &Nvdata, rel: &str) -> Option<Element> {
    nv.read_xml(rel).unwrap_or_else(|e| {
        warn!("settings migration: {e}");
        None
    })
}

/// The `<setting id value>` children of a stock settings file that apply
/// on every network.
fn stock_settings(root: &Element) -> impl Iterator<Item = (&str, &str)> {
    root.children_named("setting").filter_map(|s| {
        let scoped = s.attr("network_id").is_some() || s.attr("network").is_some();
        (!scoped).then_some((s.attr("id")?, s.attr("value").unwrap_or("")))
    })
}

fn identity(nv: &Nvdata) -> Option<Identity> {
    let mut id = Identity::default();
    if let (Some(key), Some(cert)) = (read(nv, DPMA_KEY_FILE), read(nv, DPMA_CERT_FILE)) {
        match (
            PrivatePkcs1KeyDer::from_pem_slice(&key),
            CertificateDer::from_pem_slice(&cert),
        ) {
            (Ok(key), Ok(cert)) => {
                id.dpma_key_der = key.secret_pkcs1_der().to_vec();
                id.dpma_certificate_der = cert.to_vec();
            }
            _ => warn!("settings migration: the DPMA identity's PEM files do not parse"),
        }
    }
    if let (Some(key), Some(cert)) = (read(nv, TLS_KEY_FILE), read(nv, TLS_CERT_FILE)) {
        id.web_key_der = key;
        id.web_certificate_der = cert;
    }
    (!id.dpma_key_der.is_empty() || !id.web_key_der.is_empty()).then_some(id)
}

/// The DPMA server in stock's `configurator.xml`.  Another
/// `config_server_type` is stock's HTTP provisioning, which Open Desk Phone
/// does not do.
fn provisioning(nv: &Nvdata) -> Option<Provisioning> {
    let doc = read_xml(nv, "configurator.xml")?;
    let get = |id: &str| {
        stock_settings(&doc)
            .find(|(k, _)| *k == id)
            .map(|(_, v)| v)
            .filter(|v| !v.is_empty() && *v != "null")
    };
    let url = get("config_server_url")?;
    if !matches!(get("config_server_type"), Some("digium" | "boot66") | None) {
        return None;
    }
    let text = |id: &str| get(id).unwrap_or("").to_owned();
    Some(Provisioning {
        server_url: url.to_owned(),
        server_source: EnumValue::from(ServerSource::SERVER_SOURCE_MIGRATED),
        user: text("config_server_user"),
        pin: get("config_user_password")
            .or(get("config_server_password"))
            .unwrap_or("")
            .to_owned(),
        token: text("config_server_token"),
        ..Default::default()
    })
}

/// G.729 authorization, from stock's two files; the later one wins.
fn factory(nv: &Nvdata) -> Option<Factory> {
    let mut authorized = None;
    for file in ["g729-legacy-support.xml", "g729-config.xml"] {
        let Some(doc) = read_xml(nv, file) else {
            continue;
        };
        if let Some((_, v)) = stock_settings(&doc).find(|(k, _)| *k == "g729_authorized") {
            authorized = Some(truthy(v));
        }
    }
    Some(Factory {
        g729_authorized: Some(authorized?),
        ..Default::default()
    })
}

fn old_settings(nv: &Nvdata) -> settings::pb::OpenDeskPhoneSettings {
    let Some(text) = read(nv, settings::SETTINGS_FILE) else {
        return Default::default();
    };
    saved::from_text(&String::from_utf8_lossy(&text)).unwrap_or_else(|e| {
        warn!("settings migration: {}: {e}", settings::SETTINGS_FILE);
        Default::default()
    })
}

fn local(nv: &Nvdata, old: &settings::pb::OpenDeskPhoneSettings) -> Local {
    let mut config = pb::Config::default();
    let mut login_password = None;
    if let Some(doc) = read_xml(nv, "ui-config.xml") {
        for (id, value) in stock_settings(&doc) {
            if id == "login_password" {
                login_password = Some(value.to_owned()).filter(|v| !v.is_empty());
                continue;
            }
            if let Err(e) = stock::apply(&mut config, id, value) {
                info!("settings migration: dropped {id}={value:?}: {e}");
            }
        }
        let accounts = accounts(&doc);
        if !accounts.is_empty() {
            config.accounts = pb::Accounts {
                items: accounts,
                ..Default::default()
            }
            .into();
        }
    }
    apply_old_settings(&mut config, old);
    let admin_password = match login_password {
        Some(p) => Some(local::AdminPassword::Pbkdf2(hash_password(&p))),
        None => nv
            .web_ha1(WEB_USER)
            .unwrap_or_else(|e| {
                warn!("settings migration: etc/.passwd: {e}");
                None
            })
            .map(local::AdminPassword::HtdigestHa1),
    };
    Local {
        config: config.into(),
        admin_password,
        ..Default::default()
    }
}

fn hash_password(password: &str) -> Vec<u8> {
    use opendeskphone_web_auth::password;
    let mut salt = [0u8; password::SALT_LEN];
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut salt);
    embassy_futures::block_on(password::hash(password, salt))
}

/// Open Desk Phone's settings file before the store.
fn apply_old_settings(c: &mut pb::Config, old: &settings::pb::OpenDeskPhoneSettings) {
    let flags = [
        ("access.ssh_enabled", old.ssh_enabled),
        ("access.serial_console", old.serial_console),
        ("access.metrics_enabled", old.metrics_enabled),
        ("access.mcp_enabled", old.mcp_enabled),
        (
            "provisioning.ignore_firmware",
            old.ignore_provisioned_firmware,
        ),
    ];
    let values = flags
        .into_iter()
        .map(|(path, v)| (path, v.map(|v| v.to_string())))
        .chain([
            ("access.mcp_password", old.mcp_password.clone()),
            ("display.theme", old.theme.clone()),
        ]);
    for (path, value) in values {
        if let Some(value) = value
            && let Err(e) = c.set_path(path, &value)
        {
            warn!("settings migration: {path}: {e:?}");
        }
    }

    let softkeys: Vec<_> = old
        .idle_softkeys
        .iter()
        .filter_map(IdleSoftkey::from_setting)
        .map(|k| k.to_config())
        .collect();
    if !softkeys.is_empty() {
        c.display.get_or_insert_default().idle_softkeys = pb::IdleSoftkeys {
            items: softkeys,
            ..Default::default()
        }
        .into();
    }
    if let Some(disabled) = old.disabled_apps.as_option() {
        let items = &mut c.apps.get_or_insert_default().items;
        for app in &disabled.apps {
            if settings::valid_app_name(&app.name) {
                items.push(pb::App {
                    id: Some(app.name.clone()),
                    disabled: Some(true),
                    ..Default::default()
                });
            }
        }
    }
    for n in &old.wifi_networks {
        use settings::pb::wifi_network::Security;
        let security = match n.security.as_known() {
            Some(Security::SECURITY_WPA2_PERSONAL) => pb::WifiSecurity::WIFI_SECURITY_WPA2_PERSONAL,
            _ => pb::WifiSecurity::WIFI_SECURITY_OPEN,
        };
        let nonempty = |s: &str| Some(s.to_owned()).filter(|s| !s.is_empty());
        c.wifi
            .get_or_insert_default()
            .networks
            .push(pb::WifiNetwork {
                ssid: Some(n.ssid.clone()),
                security: Some(security.into()),
                passphrase: nonempty(&n.passphrase),
                hidden: Some(n.hidden),
                static_ipv4: n
                    .address
                    .split_once('/')
                    .map(|(address, prefix)| pb::StaticIpv4 {
                        address: Some(address.trim().to_owned()),
                        prefix_length: prefix.trim().parse().ok(),
                        gateway: nonempty(&n.gateway),
                        dns: pb::DnsServers {
                            items: n.dns.iter().map(|d| d.address.clone()).collect(),
                            ..Default::default()
                        }
                        .into(),
                        ..Default::default()
                    })
                    .into(),
                ..Default::default()
            });
    }
}

/// Stock's `<accounts>`, each on its line: stock's `index` from 0, else
/// the account's position.
fn accounts(doc: &Element) -> Vec<pb::Account> {
    let Some(list) = doc.child("accounts") else {
        return Vec::new();
    };
    let max = Model::PHONES
        .iter()
        .map(|m| usize::from(m.max_accounts()))
        .max()
        .unwrap_or(0);
    let mut out: Vec<pb::Account> = Vec::new();
    for (position, e) in list.children_named("account").enumerate() {
        let index = number::<usize>(e, "index").unwrap_or(position);
        if index >= max {
            warn!("settings migration: dropped the account at line key {index}");
            continue;
        }
        let line = index as u32 + 1;
        out.retain(|a| a.index != Some(line));
        out.push(pb::Account {
            index: Some(line),
            ..account(e)
        });
    }
    out
}

fn text(e: &Element, name: &str) -> Option<String> {
    e.attr(name).filter(|v| !v.is_empty()).map(str::to_owned)
}

fn number<T: std::str::FromStr>(e: &Element, name: &str) -> Option<T> {
    e.attr(name).and_then(|v| v.trim().parse().ok())
}

fn flag(e: &Element, name: &str) -> Option<bool> {
    e.attr(name).map(truthy)
}

fn transport(v: Option<&str>) -> Option<EnumValue<pb::Transport>> {
    let t = match v?.to_ascii_lowercase().as_str() {
        "udp" => pb::Transport::TRANSPORT_UDP,
        "tcp" => pb::Transport::TRANSPORT_TCP,
        "tls" => pb::Transport::TRANSPORT_TLS,
        _ => return None,
    };
    Some(t.into())
}

fn media_encryption(v: Option<&str>) -> Option<EnumValue<pb::MediaEncryption>> {
    let e = match v?.trim().to_ascii_lowercase().as_str() {
        "sdes" => pb::MediaEncryption::MEDIA_ENCRYPTION_SDES,
        "no" | "none" => pb::MediaEncryption::MEDIA_ENCRYPTION_NONE,
        _ => return None,
    };
    Some(e.into())
}

fn host(e: &Element, account: &Element) -> pb::Host {
    pb::Host {
        server: text(e, "server"),
        port: number(e, "port"),
        transport: transport(e.attr("transport").or(account.attr("transport"))),
        media_encryption: media_encryption(e.attr("media_encryption")),
        reregister_seconds: number(e, "reregister"),
        retry_seconds: number(e, "retry"),
        retries: number(e, "num_retries"),
        authname: text(e, "authname"),
        password: text(e, "password"),
        mwi_subscribe: flag(e, "needMwiSubscription"),
        mwi_subscription_uri: text(e, "mwi_subscription_uri"),
        ..Default::default()
    }
}

fn account(e: &Element) -> pb::Account {
    let primary = match e.child("host_primary") {
        Some(h) => Some(host(h, e)),
        // An account edited on the phone may carry its server as account
        // attributes.
        None => text(e, "server").map(|server| pb::Host {
            server: Some(server),
            port: number(e, "port"),
            transport: transport(e.attr("transport")),
            ..Default::default()
        }),
    };
    pb::Account {
        account_id: text(e, "account_id"),
        enabled: flag(e, "status"),
        register: flag(e, "register"),
        username: text(e, "username"),
        authname: text(e, "authname"),
        password: text(e, "password"),
        passcode: text(e, "passcode"),
        caller_id: text(e, "caller_id"),
        number: text(e, "number"),
        display: text(e, "display"),
        line_label: text(e, "line_label"),
        dial_plan: text(e, "dial_plan"),
        account_type: text(e, "type"),
        outbound_proxy: text(e, "outbound_proxy"),
        outbound_port: number(e, "outbound_port"),
        plar_number: text(e, "plar_number"),
        subscription_extension: text(e, "subscription_extension"),
        visual_voicemail: flag(e, "visual_voicemail"),
        voicemail: text(e, "voicemail"),
        mwi_subscribe: flag(e, "needMwiSubscription"),
        mwi_subscription_uri: text(e, "mwi_subscription_uri"),
        primary: primary.into(),
        alternate: e.child("host_alternate").map(|h| host(h, e)).into(),
        ..Default::default()
    }
}

/// A stock boolean: `1`, `true`, `yes`, or `on`.
fn truthy(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use buffa::Message as _;
    use opendeskphone_config::nvstore::{Kind, record_path};

    const UI_CONFIG: &str = r#"<config>
    <setting id="ringer_volume" value="7" />
    <setting id="network_vlan_id" value="20" network_id="lan" />
    <setting id="no_such_setting" value="1" />
    <setting id="login_password" value="secret" />
    <accounts>
        <account username="100" password="pw" status="1" />
        <account index="2" username="200" register="0">
            <host_primary server="pbx.example" port="5061" transport="tls" />
        </account>
    </accounts>
</config>
"#;

    const SETTINGS: &str = r#"ssh_enabled: true
theme: "dusk"
disabled_apps { apps { name: "calendar" } }
wifi_networks { ssid: "Office" security: SECURITY_WPA2_PERSONAL passphrase: "long enough" }
theme_sync { user: "100" theme: "dusk" version: 3 }
"#;

    fn stock_phone() -> (tempfile::TempDir, Nvdata) {
        let dir = tempfile::tempdir().unwrap();
        let nv = Nvdata::new(dir.path());
        nv.ensure_layout().unwrap();
        for (file, text) in [
            ("ui-config.xml", UI_CONFIG),
            (
                "configurator.xml",
                r#"<config>
    <setting id="config_server_type" value="digium" />
    <setting id="config_server_url" value="sip:proxy@198.18.14.3" />
    <setting id="config_server_user" value="100" />
    <setting id="config_server_token" value="t0ken" />
    <setting id="config_server_password" value="null" />
    <setting id="config_user_password" value="1234" />
</config>"#,
            ),
            (
                "g729-legacy-support.xml",
                r#"<config><setting id="g729_authorized" value="0"/></config>"#,
            ),
            (
                "g729-config.xml",
                r#"<config><setting id="g729_authorized" value="1"/></config>"#,
            ),
            (settings::SETTINGS_FILE, SETTINGS),
            (
                DPMA_KEY_FILE,
                "-----BEGIN RSA PRIVATE KEY-----\nAQID\n-----END RSA PRIVATE KEY-----\n",
            ),
            (
                DPMA_CERT_FILE,
                "-----BEGIN CERTIFICATE-----\nBAUG\n-----END CERTIFICATE-----\n",
            ),
            (TLS_KEY_FILE, "web key"),
            (TLS_CERT_FILE, "web cert"),
        ] {
            nv.write(file, text.as_bytes()).unwrap();
        }
        (dir, nv)
    }

    fn records(nv: &Nvdata) -> HashMap<Kind, Vec<u8>> {
        nvstore::read_records(nv).unwrap().into_iter().collect()
    }

    fn local_record(nv: &Nvdata) -> Local {
        Local::decode_from_slice(&records(nv)[&Kind::KIND_LOCAL]).unwrap()
    }

    #[test]
    fn stock_settings_move_into_the_store() {
        let (_dir, nv) = stock_phone();
        run(nv.root());
        let r = records(&nv);

        let id = Identity::decode_from_slice(&r[&Kind::KIND_IDENTITY]).unwrap();
        assert_eq!(
            (id.dpma_key_der, id.dpma_certificate_der),
            (vec![1, 2, 3], vec![4, 5, 6])
        );
        assert_eq!(id.web_key_der, b"web key");

        let p = Provisioning::decode_from_slice(&r[&Kind::KIND_PROVISIONING]).unwrap();
        assert_eq!(
            (
                p.server_url.as_str(),
                p.user.as_str(),
                p.pin.as_str(),
                p.token.as_str()
            ),
            ("sip:proxy@198.18.14.3", "100", "1234", "t0ken")
        );
        assert_eq!(
            p.server_source.as_known(),
            Some(ServerSource::SERVER_SOURCE_MIGRATED)
        );

        let f = Factory::decode_from_slice(&r[&Kind::KIND_FACTORY]).unwrap();
        assert_eq!(f.g729_authorized, Some(true));

        let local = local_record(&nv);
        let c = local.config.as_option().unwrap();
        let get = |path: &str| c.get_path(path).unwrap();
        assert_eq!(get("audio.ringer_volume").as_deref(), Some("7"));
        assert_eq!(get("network.vlan.id"), None, "a network's own setting");
        assert_eq!(get("access.admin_password"), None);
        assert_eq!(get("access.ssh_enabled").as_deref(), Some("true"));
        assert_eq!(get("display.theme").as_deref(), Some("dusk"));
        assert_eq!(get("apps.calendar.disabled").as_deref(), Some("true"));
        assert_eq!(
            get("wifi.Office.passphrase").as_deref(),
            Some("long enough")
        );

        let accounts = &c.accounts.items;
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[0].index, Some(1));
        assert_eq!(accounts[0].username.as_deref(), Some("100"));
        assert_eq!(accounts[0].enabled, Some(true));
        assert_eq!(accounts[1].index, Some(3), "stock's index counts from 0");
        assert_eq!(accounts[1].register, Some(false));
        let host = accounts[1].primary.as_option().unwrap();
        assert_eq!(
            (host.server.as_deref(), host.port, host.transport),
            (
                Some("pbx.example"),
                Some(5061),
                Some(pb::Transport::TRANSPORT_TLS.into())
            )
        );

        let Some(local::AdminPassword::Pbkdf2(hash)) = local.admin_password else {
            panic!("{:?}", local.admin_password);
        };
        assert!(embassy_futures::block_on(
            opendeskphone_web_auth::password::verify("secret", &hash)
        ));

        let sync: settings::ThemeSync =
            saved::from_text(&nv.read_string(THEME_SYNC_FILE).unwrap().unwrap()).unwrap();
        assert_eq!((sync.user.as_str(), sync.version), ("100", 3));
    }

    /// No plaintext password: stock's digest, until the first login.  A
    /// configurator file of stock's HTTP provisioning names no DPMA server.
    #[test]
    fn the_digest_stands_in_for_a_password_stock_did_not_keep() {
        let dir = tempfile::tempdir().unwrap();
        let nv = Nvdata::new(dir.path());
        nv.ensure_layout().unwrap();
        nv.write(
            "etc/.passwd",
            format!(
                "admin:{}:0123456789ABCDEF0123456789abcdef\n",
                opendeskphone_config::nvdata::WEB_REALM
            )
            .as_bytes(),
        )
        .unwrap();
        nv.write(
            "configurator.xml",
            br#"<config><setting id="config_server_type" value="http"/><setting id="config_server_url" value="http://x"/></config>"#,
        )
        .unwrap();
        run(nv.root());
        assert_eq!(
            local_record(&nv).admin_password,
            Some(local::AdminPassword::HtdigestHa1(
                "0123456789abcdef0123456789abcdef".into()
            ))
        );
        let r = records(&nv);
        assert!(!r.contains_key(&Kind::KIND_PROVISIONING));
        assert!(!r.contains_key(&Kind::KIND_IDENTITY));
        assert!(!r.contains_key(&Kind::KIND_FACTORY));
    }

    /// The mark, not the local record, says the move is done: a phone
    /// whose local record was unreadable keeps its other records.
    #[test]
    fn a_migrated_phone_is_not_migrated_again() {
        let (_dir, nv) = stock_phone();
        run(nv.root());
        nv.write(&record_path(Kind::KIND_LOCAL), b"\xff").unwrap();
        let first = records(&nv);
        run(nv.root());
        assert_eq!(records(&nv), first);
    }

    /// A power cut before the mark: the next boot moves everything again,
    /// to the same records.
    #[test]
    fn a_power_cut_before_the_mark_reruns_the_move() {
        let (_dir, nv) = stock_phone();
        run(nv.root());
        let mut first = records(&nv);
        let local = local_record(&nv);
        for kind in [Kind::KIND_LOCAL, Kind::KIND_MIGRATION] {
            std::fs::remove_file(nv.path(&record_path(kind))).unwrap();
        }
        run(nv.root());
        let again = local_record(&nv);
        assert_eq!(again.config, local.config);
        assert!(matches!(
            again.admin_password,
            Some(local::AdminPassword::Pbkdf2(_))
        ));
        let mut second = records(&nv);
        first.remove(&Kind::KIND_LOCAL);
        second.remove(&Kind::KIND_LOCAL);
        assert_eq!(second, first);
    }
}
