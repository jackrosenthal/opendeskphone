//! Where the module's configuration comes from: `open_dpma.txtpb` in
//! Asterisk's configuration directory when that file exists, else
//! res_digium_phone.conf.  The module never reads both.
//!
//! res_digium_phone.conf arrives as sections; `open_dpma.txtpb`
//! (`dpma_proto::config::server`) as its typed objects, which the other
//! parts of the module read directly.  What the file writes in the
//! devices' schema (the `config` and `locked` of a phone or a network) is
//! checked here and kept as [`Overrides`].

use dpma_ast::config::{self as conf, Category, LoadResult};
use dpma_ast::log::LOG_ERROR;
use dpma_ast::{ast_log, dpma_log};
use dpma_proto::config::server as srv;
use dpma_proto::config::{self as pb, Fields};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub const TXTPB_FILE: &str = "open_dpma.txtpb";

/// The device settings that `open_dpma.txtpb` gives a phone or a network,
/// over what its options build.
#[derive(Debug, Default)]
pub struct Overrides {
    pub config: pb::Config,
    /// Valid setting paths.
    pub locked: Vec<String>,
}

/// A loaded `open_dpma.txtpb`: the objects that have names, with the
/// checked [`Overrides`] of each phone and network, in file order.
pub struct Txtpb {
    pub config: srv::ServerConfig,
    pub phones: Vec<Arc<Overrides>>,
    pub networks: Vec<Arc<Overrides>>,
}

impl Txtpb {
    /// The lines of both kinds, each with whether it is external.
    pub fn lines(&self) -> impl Iterator<Item = (&srv::Line, bool)> {
        let c = &self.config;
        c.line
            .iter()
            .map(|l| (l, false))
            .chain(c.external_line.iter().map(|l| (l, true)))
    }
}

/// A loaded configuration.
pub enum Source {
    Conf(Vec<Category>),
    Txtpb(Box<Txtpb>),
}

#[derive(Clone)]
pub enum Loaded {
    Missing,
    Invalid,
    Ok(Arc<Source>),
}

/// The last [`reload`] chose `open_dpma.txtpb`.
static TXTPB: AtomicBool = AtomicBool::new(false);
/// What the last [`reload`] read from `open_dpma.txtpb`.
static CURRENT: Mutex<Option<Loaded>> = Mutex::new(None);

/// Is `open_dpma.txtpb` the configuration in use?
pub fn txtpb() -> bool {
    TXTPB.load(Ordering::Relaxed)
}

/// The name of the file in use, for messages.
pub fn file() -> &'static str {
    if txtpb() {
        TXTPB_FILE
    } else {
        crate::CONFIG_FILE
    }
}

fn from_conf(result: LoadResult) -> Loaded {
    match result {
        LoadResult::Loaded(categories) => Loaded::Ok(Arc::new(Source::Conf(categories))),
        LoadResult::Missing => Loaded::Missing,
        LoadResult::Invalid | LoadResult::Unchanged => Loaded::Invalid,
    }
}

/// Choose the file and read it.  Every load or reload of the module calls
/// this first; the other parts then read the result with [`load`].
pub fn reload() -> Loaded {
    let path = format!(
        "{}/{}",
        String::from_utf8_lossy(&dpma_ast::config_dir()),
        TXTPB_FILE
    );
    let text = match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            TXTPB.store(false, Ordering::Relaxed);
            CURRENT.lock().unwrap().take();
            dpma_log!("Reading the configuration from {}", crate::CONFIG_FILE);
            return from_conf(conf::load(crate::CONFIG_FILE, crate::MODULE_NAME, 0));
        }
        Err(e) => Err(format!("{e}")),
        Ok(bytes) => String::from_utf8(bytes).map_err(|_| "not UTF-8 text".to_string()),
    };
    TXTPB.store(true, Ordering::Relaxed);
    dpma_log!(
        "Reading the configuration from {} ({} is not read)",
        TXTPB_FILE,
        crate::CONFIG_FILE
    );
    let loaded = match text.map(|t| srv::parse(&t)) {
        Ok(Ok(config)) => Loaded::Ok(Arc::new(Source::Txtpb(Box::new(check_file(config))))),
        Ok(Err(e)) => {
            ast_log!(
                LOG_ERROR,
                "Invalid {} at line {}, column {}: {}; the configuration stays as it was",
                TXTPB_FILE,
                e.line,
                e.col,
                e.message
            );
            Loaded::Invalid
        }
        Err(e) => {
            ast_log!(
                LOG_ERROR,
                "Cannot read {}: {}; the configuration stays as it was",
                path,
                e
            );
            Loaded::Invalid
        }
    };
    *CURRENT.lock().unwrap() = Some(loaded.clone());
    loaded
}

/// The configuration in use: res_digium_phone.conf read again (with
/// `flags`, as `ast_config_load2` takes them), or what the last [`reload`]
/// read from `open_dpma.txtpb`.
pub fn load(flags: u32) -> Loaded {
    if !txtpb() {
        return from_conf(conf::load(crate::CONFIG_FILE, crate::MODULE_NAME, flags));
    }
    let current = CURRENT.lock().unwrap().clone();
    current.unwrap_or_else(reload)
}

/// Logs a setting of `what` that is left out, or otherwise not used as
/// written.
fn invalid(setting: &str, what: &str, effect: &str) {
    ast_log!(
        LOG_ERROR,
        "Invalid {} for {} in {}: {}",
        setting,
        what,
        TXTPB_FILE,
        effect
    );
}

/// An item of the list at `path`, for messages.
fn item(path: &str, i: usize) -> String {
    format!("{path} item {}", i + 1)
}

fn check_wifi(net: &pb::WifiNetwork, seen: &[String]) -> bool {
    use dpma_proto::opendeskphone::{host_ipv4, static_address, valid_passphrase, valid_ssid};
    let Some(ssid) = net.ssid.as_deref() else {
        return false;
    };
    let wpa2 = net
        .security
        .is_some_and(|s| s.as_known() == Some(pb::WifiSecurity::WIFI_SECURITY_WPA2_PERSONAL));
    let passphrase_ok = match net.passphrase.as_deref() {
        Some(p) => valid_passphrase(p.as_bytes()),
        None => !wpa2,
    };
    let static_ok = net.static_ipv4.as_option().is_none_or(|s| {
        let address_ok = match (&s.address, s.prefix_length) {
            (Some(a), Some(p)) => static_address(format!("{a}/{p}").as_bytes()).is_some(),
            _ => false,
        };
        let gateway_ok = s
            .gateway
            .as_deref()
            .is_none_or(|g| host_ipv4(g.as_bytes()).is_some());
        let dns_ok = s
            .dns
            .items
            .iter()
            .all(|d| host_ipv4(d.as_bytes()).is_some());
        address_ok && gateway_ok && dns_ok
    });
    valid_ssid(ssid.as_bytes()) && !seen.iter().any(|s| s == ssid) && passphrase_ok && static_ok
}

/// Leaves out of `config` the values that Open Desk Phone does not accept,
/// as res_digium_phone.conf's `opendeskphone_*` options do, and logs each.
/// `what` names the object of `config`.
fn check(config: &mut pb::Config, what: &str) {
    use crate::users::options::{app_name, mcp_password_valid, ssh_public_key_line, theme_name};
    use dpma_proto::opendeskphone::{host_ipv4, static_address};

    if let Some(access) = config.access.as_option_mut() {
        if access
            .mcp_password
            .as_deref()
            .is_some_and(|p| !mcp_password_valid(p.as_bytes()))
        {
            invalid(
                "access.mcp_password",
                what,
                "the phone is sent access.mcp_enabled: false",
            );
            access.mcp_password = None;
            access.mcp_enabled = Some(false);
        }
        if let Some(ssh) = access.ssh_keys.as_option_mut() {
            let mut keys: Vec<pb::SshKey> = Vec::new();
            for (i, key) in std::mem::take(&mut ssh.items).into_iter().enumerate() {
                let line = key
                    .key
                    .as_deref()
                    .and_then(|k| ssh_public_key_line(k.as_bytes()));
                match line.map(|l| String::from_utf8_lossy(&l).into_owned()) {
                    Some(key) => {
                        if !keys.iter().any(|k| k.key.as_deref() == Some(&key)) {
                            keys.push(pb::SshKey {
                                key: Some(key),
                                ..Default::default()
                            });
                        }
                    }
                    None => invalid(&item("access.ssh_keys", i), what, "left out"),
                }
            }
            ssh.items = keys;
        }
    }

    if let Some(display) = config.display.as_option_mut() {
        if let Some(theme) = display.theme.take() {
            match theme_name(theme.as_bytes()) {
                Some(name) => display.theme = Some(String::from_utf8_lossy(&name).into_owned()),
                None => invalid("display.theme", what, "left out"),
            }
        }
        if let Some(keys) = display.idle_softkeys.as_option_mut() {
            use pb::__buffa::oneof::idle_softkey::Action;
            let mut i = 0;
            keys.items.retain(|key| {
                let ok = match &key.action {
                    Some(Action::App(name)) => app_name(name.as_bytes()),
                    Some(Action::Function(_)) => true,
                    None => false,
                };
                if !ok {
                    invalid(&item("display.idle_softkeys", i), what, "left out");
                }
                i += 1;
                ok
            });
        }
    }

    if let Some(apps) = config.apps.as_option_mut() {
        let mut i = 0;
        apps.items.retain(|app| {
            let ok = app.id.as_deref().is_some_and(|id| app_name(id.as_bytes()));
            if !ok {
                invalid(&item("apps", i), what, "left out");
            }
            i += 1;
            ok
        });
    }

    if let Some(network) = config.network.as_option_mut() {
        if let Some(s) = network.static_ipv4.as_option_mut() {
            let address = match (&s.address, s.prefix_length) {
                (None, None) => true,
                (Some(a), Some(p)) => static_address(format!("{a}/{p}").as_bytes()).is_some(),
                _ => false,
            };
            if !address {
                invalid(
                    "network.static_ipv4",
                    what,
                    "the phone keeps the address it has",
                );
                network.static_ipv4 = Default::default();
                network.dhcp = None;
            } else {
                if s.gateway
                    .as_deref()
                    .is_some_and(|v| host_ipv4(v.as_bytes()).is_none())
                {
                    invalid("network.static_ipv4.gateway", what, "left out");
                    s.gateway = None;
                }
                if let Some(dns) = s.dns.as_option_mut() {
                    let mut i = 0;
                    dns.items.retain(|d| {
                        let ok = host_ipv4(d.as_bytes()).is_some();
                        if !ok {
                            invalid(&item("network.static_ipv4.dns.items", i), what, "left out");
                        }
                        i += 1;
                        ok
                    });
                }
            }
        }
    }

    if let Some(wifi) = config.wifi.as_option_mut() {
        let mut seen: Vec<String> = Vec::new();
        let mut i = 0;
        wifi.networks.retain(|net| {
            let ok = check_wifi(net, &seen);
            if ok {
                seen.extend(net.ssid.clone());
            } else {
                invalid(&item("wifi.networks", i), what, "left out");
            }
            i += 1;
            ok
        });
    }
}

/// The [`Overrides`] of an object with `config` and `locked`.
fn overrides(config: &pb::Config, locked: &[String], what: &str) -> Arc<Overrides> {
    let mut config = config.clone();
    check(&mut config, what);
    let probe = pb::Config::default();
    let mut paths = Vec::new();
    for path in locked {
        match probe.get_path(path) {
            Err(pb::PathError::Unknown) => {
                invalid("locked", what, &format!("no setting has the path {path}"))
            }
            _ => {
                if !paths.contains(path) {
                    paths.push(path.clone());
                }
            }
        }
    }
    Arc::new(Overrides {
        config,
        locked: paths,
    })
}

/// Logs the fields of `host` that Open DPMA does not use: those it has
/// besides `used`.
fn unused_host(host: &pb::Host, used: &[&str], path: &str, what: &str) {
    let set = [
        ("server", host.server.is_some()),
        ("port", host.port.is_some()),
        ("transport", host.transport.is_some()),
        ("media_encryption", host.media_encryption.is_some()),
        ("reregister_seconds", host.reregister_seconds.is_some()),
        ("retry_seconds", host.retry_seconds.is_some()),
        ("retries", host.retries.is_some()),
        ("authname", host.authname.is_some()),
        ("password", host.password.is_some()),
        ("mwi_subscribe", host.mwi_subscribe.is_some()),
        ("mwi_subscription_uri", host.mwi_subscription_uri.is_some()),
    ];
    for (field, is_set) in set {
        if is_set && !used.contains(&field) {
            invalid(&format!("{path}.{field}"), what, "not used");
        }
    }
}

/// Logs the device fields that an object holds and Open DPMA does not use.
fn unused(path: &str, set: bool, what: &str) {
    if set {
        invalid(path, what, "not used");
    }
}

/// Keeps the objects of `list` that have a name, logging each one that
/// does not.
fn named<T>(list: &mut Vec<T>, kind: &str, name: impl Fn(&T) -> &str) {
    let mut i = 0;
    list.retain(|o| {
        i += 1;
        if name(o).is_empty() {
            ast_log!(
                LOG_ERROR,
                "The {} {} of {} has no name and is left out",
                kind,
                i,
                TXTPB_FILE
            );
        }
        !name(o).is_empty()
    });
}

const HOST: [&str; 3] = ["server", "port", "transport"];
const LINE_HOST: [&str; 7] = [
    "server",
    "port",
    "transport",
    "media_encryption",
    "reregister_seconds",
    "retry_seconds",
    "retries",
];

/// The objects of a parsed `open_dpma.txtpb` that have names, with what
/// Open DPMA does not use logged.
fn check_file(mut c: srv::ServerConfig) -> Txtpb {
    named(&mut c.phone, "phone", |o| &o.name);
    named(&mut c.line, "line", |o| &o.name);
    named(&mut c.external_line, "external_line", |o| &o.name);
    named(&mut c.network, "network", |o| &o.name);
    named(&mut c.firmware, "firmware", |o| &o.name);
    named(&mut c.ringtone, "ringtone", |o| &o.name);
    named(&mut c.alert, "alert", |o| &o.name);
    named(&mut c.multicastpage, "multicastpage", |o| &o.name);
    named(&mut c.application, "application", |o| &o.name);
    named(&mut c.translation, "translation", |o| &o.name);

    if let Some(g) = c.general.as_option() {
        unused_host(&g.mdns, &HOST, "mdns", "general");
        unused_host(&g.registration, &HOST[..2], "registration", "general");
    }
    for (l, external) in c
        .line
        .iter()
        .map(|l| (l, false))
        .chain(c.external_line.iter().map(|l| (l, true)))
    {
        let what = format!("line '{}'", l.name);
        let mut used = LINE_HOST.to_vec();
        if !external {
            used.retain(|f| *f != "server" && *f != "port");
        }
        unused_host(&l.primary, &used, "primary", &what);
        // The registration timers are the line's, from `primary`.
        used.retain(|f| !matches!(*f, "reregister_seconds" | "retry_seconds" | "retries"));
        unused_host(&l.alternate, &used, "alternate", &what);
    }
    for n in &c.network {
        let what = format!("network '{}'", n.name);
        unused_host(&n.registration, &HOST, "registration", &what);
        unused_host(
            &n.alternate_registration,
            &HOST,
            "alternate_registration",
            &what,
        );
    }
    for f in &c.firmware {
        let what = format!("firmware '{}'", f.name);
        unused("firmware.checksum", f.firmware.checksum.is_some(), &what);
    }
    for r in &c.ringtone {
        let what = format!("ringtone '{}'", r.name);
        unused("tone.file.id", r.tone.file.id.is_some(), &what);
        unused("tone.file.md5", r.tone.file.md5.is_some(), &what);
    }
    for p in &c.multicastpage {
        let what = format!("multicastpage '{}'", p.name);
        unused("listener.id", p.listener.id.is_some(), &what);
        unused("listener.extension", p.listener.extension.is_some(), &what);
    }

    let phones = c
        .phone
        .iter()
        .map(|p| overrides(&p.config, &p.locked, &format!("phone '{}'", p.name)))
        .collect();
    let networks = c
        .network
        .iter()
        .map(|n| overrides(&n.config, &n.locked, &format!("network '{}'", n.name)))
        .collect();
    Txtpb {
        config: c,
        phones,
        networks,
    }
}
