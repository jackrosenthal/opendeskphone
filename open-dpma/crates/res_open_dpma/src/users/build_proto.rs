//! The configuration of an Open Desk Phone device, a `PhoneConfig`
//! (`dpma_proto::config`), built from a phone's options.  The stock
//! firmware's document (`build_config`) takes its settings from it.
//!
//! What the document sends per network (accounts, apps, firmware,
//! ringtones, contact lists, the configuration server, time, logging, and
//! VLAN settings) goes into the network's profile; the rest goes into the
//! base configuration.  A setting the document freezes
//! (`conflict="freeze"`) is a locked path.  Stock settings convert through
//! the stock setting table (`dpma_proto::config::stock`).  What the schema
//! has no field for (keymaps, menus, 802.1X certificates, OpenVPN, logos,
//! and the display options Open Desk Phone does not read) is left out.

use super::build_config::{application_settings, primary_line};
use super::*;
use dpma_ast::bformat;
use dpma_ast::dpma_bytes::ByteSlice;
use dpma_ast::log::LOG_WARNING;
use dpma_ast::{ast_log, dpma_log};
use dpma_proto::config::{self as pb, stock, Fields};
use dpma_proto::firmware::grandstream::Model;

/// The top-level settings an ATA has; a configuration for one leaves out
/// the rest.
const ATA_DOMAINS: [&str; 11] = [
    "network",
    "time",
    "sip",
    "accounts",
    "codecs",
    "logging",
    "access",
    "provisioning",
    "firmwares",
    "lines",
    "region",
];

fn text(s: &[u8]) -> String {
    String::from_utf8_lossy(s).into_owned()
}

/// `s` as text, or `None` when empty.
fn opt(s: &[u8]) -> Option<String> {
    (!s.is_empty()).then(|| text(s))
}

/// A port or count from the configuration; `None` when empty or not a
/// number.
fn number(s: &[u8]) -> Option<u32> {
    std::str::from_utf8(s).ok()?.trim().parse().ok()
}

fn flag(b: bool) -> &'static [u8] {
    if b {
        b"1"
    } else {
        b"0"
    }
}

/// A configuration layer with the paths it locks.
#[derive(Default)]
struct Layer {
    config: pb::Config,
    locked: Vec<String>,
}

impl Layer {
    /// Sets a stock setting through the stock setting table; a value the
    /// table cannot convert is logged and left out.
    fn stock(&mut self, id: &str, value: impl AsRef<[u8]>, lock: bool) {
        let value = text(value.as_ref());
        match stock::apply(&mut self.config, id, &value) {
            Ok(()) => {
                if lock {
                    self.lock(stock::find(id).map_or(id, |s| s.path));
                }
            }
            Err(e) => dpma_log!(
                "Setting {} '{}' left out of the configuration: {}",
                id,
                value,
                e
            ),
        }
    }

    /// Sets a setting by its path (`dpma_proto::config::Fields`).
    fn set(&mut self, path: &str, value: impl AsRef<[u8]>, lock: bool) {
        let value = text(value.as_ref());
        match self.config.set_path(path, &value) {
            Ok(()) => {
                if lock {
                    self.lock(path);
                }
            }
            Err(e) => dpma_log!(
                "Setting {} '{}' left out of the configuration: {}",
                path,
                value,
                e
            ),
        }
    }

    fn lock(&mut self, path: &str) {
        if !self.locked.iter().any(|p| p == path) {
            self.locked.push(path.to_string());
        }
    }
}

/// `prefix` and `file` as a URL: `file` alone when the file is an absolute
/// path or already a URL.
fn url(prefix: &[u8], file: &[u8]) -> String {
    if file.starts_with(b"/") || file.contains_str("//") {
        text(file)
    } else {
        text(&[prefix, file].concat())
    }
}

fn file_exists(dir: &[u8], name: &[u8]) -> bool {
    std::fs::File::open(crate::util::path(&crate::util::truncate(
        &bformat!("{}/{}", dir, name),
        0x1000,
    )))
    .is_ok()
}

/// A file the phone downloads: by name from the file directory
/// (`file://`) when the file is there, else under the network's URL
/// prefix.
fn resource(dir: &[u8], file: &[u8], net: &Network) -> pb::Resource {
    let url = if file_exists(dir, file) {
        format!("file://{}", text(file))
    } else {
        url(&net.file_url_prefix, file)
    };
    pb::Resource {
        url: Some(url),
        ..Default::default()
    }
}

fn transport(t: Transport) -> pb::Transport {
    match t {
        Transport::Unset | Transport::Udp => pb::Transport::TRANSPORT_UDP,
        Transport::Tcp => pb::Transport::TRANSPORT_TCP,
        Transport::Tls => pb::Transport::TRANSPORT_TLS,
    }
}

/// A line's `media_encryption`; a value the device cannot do is logged and
/// left out.
fn media_encryption(line: &Line, value: &[u8]) -> Option<pb::MediaEncryption> {
    match value.trim_ascii().to_ascii_lowercase().as_slice() {
        b"" => None,
        b"sdes" => Some(pb::MediaEncryption::MEDIA_ENCRYPTION_SDES),
        b"no" | b"none" => Some(pb::MediaEncryption::MEDIA_ENCRYPTION_NONE),
        _ => {
            dpma_log!(
                "Line '{}': media encryption '{}' left out of the configuration: only sdes is supported",
                line.name,
                value
            );
            None
        }
    }
}

/// The stock spelling of a media encryption.
pub(super) fn media_encryption_name(
    e: Option<buffa::EnumValue<pb::MediaEncryption>>,
) -> Option<&'static str> {
    match e?.as_known()? {
        pb::MediaEncryption::MEDIA_ENCRYPTION_SDES => Some("sdes"),
        pb::MediaEncryption::MEDIA_ENCRYPTION_NONE => Some("no"),
        pb::MediaEncryption::MEDIA_ENCRYPTION_UNSPECIFIED => None,
    }
}

fn host(line: &Line, server: &[u8], port: &[u8], t: Transport, encryption: &[u8]) -> pb::Host {
    let timer = |v: i32| (v != 0).then_some(v as u32);
    pb::Host {
        server: opt(server),
        port: number(port),
        transport: Some(transport(t).into()),
        media_encryption: media_encryption(line, encryption).map(Into::into),
        reregister_seconds: timer(line.reregistration_timeout),
        retry_seconds: timer(line.registration_retry_interval),
        retries: timer(line.registration_max_retries),
        ..Default::default()
    }
}

/// What an internal and an external line's accounts share.
fn account_base(line: &Line) -> pb::Account {
    pb::Account {
        enabled: Some(true),
        register: Some(!line.no_register),
        password: opt(&line.secret),
        passcode: opt(&line.secret),
        caller_id: opt(&line.callerid),
        display: opt(&line.name),
        dial_plan: opt(&line.digit_map),
        plar_number: opt(&line.plar_number),
        outbound_proxy: opt(&line.outboundproxy_address),
        outbound_port: (!line.outboundproxy_address.is_empty())
            .then(|| number(&line.outboundproxy_port).unwrap_or(5060)),
        ..Default::default()
    }
}

/// `add_internal_line_account`.
fn internal_account(line: &Line, net: &Network, index: usize) -> pb::Account {
    let mut a = account_base(line);
    if index == 0 {
        if line.voicemail_uri.is_empty() {
            if !line.mailbox.is_empty() {
                a.visual_voicemail = Some(true);
            }
        } else {
            a.visual_voicemail = Some(false);
            a.voicemail = opt(&line.voicemail_uri);
        }
    }
    let or_name = |v: &[u8]| text(if v.is_empty() { &line.name } else { v });
    a.account_id = opt(&line.name);
    a.username = opt(&line.name);
    a.number = opt(&line.name);
    a.authname = Some(or_name(&line.authname));
    a.line_label = Some(or_name(&line.line_label));
    a.account_type = Some("sip".into());
    a.subscription_extension = Some(format!("auto_hint_{}", text(&line.name)));
    let t = if line.transport == Transport::Unset {
        net.transport
    } else {
        line.transport
    };
    a.primary = host(
        line,
        &net.registration_address,
        net.registration_port_for(t),
        t,
        &line.media_encryption,
    )
    .into();
    if !net.alternate_registration_address.is_empty() {
        let t = if line.secondary_server_transport == Transport::Unset {
            net.alternate_transport
        } else {
            line.secondary_server_transport
        };
        a.alternate = host(
            line,
            &net.alternate_registration_address,
            &net.alternate_registration_port,
            t,
            &line.secondary_media_encryption,
        )
        .into();
    }
    a
}

/// `add_external_line_account`.
fn external_account(line: &Line) -> pb::Account {
    let first = |candidates: &[&Vec<u8>]| {
        text(
            candidates
                .iter()
                .find(|v| !v.is_empty())
                .map_or(&line.name, |v| v),
        )
    };
    let mut a = account_base(line);
    a.visual_voicemail = Some(false);
    a.voicemail = opt(&line.voicemail_uri);
    a.username = Some(first(&[&line.userid]));
    a.authname = Some(first(&[&line.authname, &line.userid]));
    a.line_label = Some(first(&[&line.line_label, &line.exten, &line.userid]));
    a.number = Some(first(&[&line.exten]));
    a.account_type = Some("sip | external".into());
    a.primary = host(
        line,
        &line.server_address,
        &line.server_port,
        line.transport,
        &line.media_encryption,
    )
    .into();
    if !line.secondary_server_address.is_empty() {
        a.alternate = host(
            line,
            &line.secondary_server_address,
            &line.secondary_server_port,
            line.secondary_server_transport,
            &line.secondary_media_encryption,
        )
        .into();
    }
    a
}

/// The phone's accounts on `net`.
fn accounts(reg: &Registry, p: &Phone, net: &Network) -> Vec<pb::Account> {
    p.lines
        .iter()
        .take(MAX_LINES)
        .filter(|slot| !slot.name.is_empty())
        .filter_map(|slot| Some((slot, reg.lines.get(&slot.name)?)))
        .enumerate()
        .map(|(index, (slot, line))| pb::Account {
            index: Some(index as u32 + 1),
            ..if slot.external {
                external_account(line)
            } else {
                internal_account(line, net, index)
            }
        })
        .collect()
}

fn app(
    account_id: &[u8],
    p: &Phone,
    net: &Network,
    id: &[u8],
    settings: &[(&[u8], &[u8])],
) -> pb::App {
    let settings: Vec<pb::AppSetting> = settings
        .iter()
        .map(|(name, value)| pb::AppSetting {
            name: Some(text(name)),
            value: Some(text(value)),
            ..Default::default()
        })
        .collect();
    pb::App {
        id: Some(text(id)),
        account: pb::AppAccount {
            account_id: Some(text(account_id)),
            username: Some(text(&p.name)),
            password: Some(text(&p.pin)),
            appserver: Some(format!("dasp://{}/json", text(&net.registration_address))),
            apiformat: Some(pb::ApiFormat::API_FORMAT_JSON.into()),
            ..Default::default()
        }
        .into(),
        settings: if settings.is_empty() {
            Default::default()
        } else {
            pb::AppSettings {
                items: settings,
                ..Default::default()
            }
            .into()
        },
        ..Default::default()
    }
}

/// The phone's apps on `net`: the document's `<appconfig>`s that have an
/// account.
fn apps(reg: &Registry, p: &Phone, net: &Network) -> Vec<pb::App> {
    let slot0 = p.lines.first().map_or(&b""[..], |l| l.name.as_slice());
    let mut out = Vec::new();
    let mut contacts: Vec<(&[u8], &[u8])> = vec![
        (b"use_local_storage", flag(p.use_local_storage)),
        (b"can_transfer_vm", flag(p.send_to_vm)),
    ];
    if !p.name_format.is_empty() {
        contacts.push((b"name_format", &p.name_format));
    }
    out.push(app(slot0, p, net, b"contacts", &contacts));

    let dnd: Vec<Vec<u8>> = if p.send486_custom {
        (0..7)
            .filter(|state| p.send486_mask & (1 << state) != 0)
            .map(dpma_ast::presence::state2str)
            .collect()
    } else {
        vec![b"dnd".to_vec(), b"xa".to_vec()]
    };
    let dnd: Vec<(&[u8], &[u8])> = dnd.iter().map(|s| (&b"send_dnd"[..], &s[..])).collect();
    out.push(app(slot0, p, net, b"status", &dnd));

    let kinds = || {
        p.applications
            .iter()
            .filter_map(|a| reg.applications.get(a)?.kind.as_ref())
    };
    if kinds().any(|k| matches!(k, AppKind::Queue(_))) {
        out.push(app(slot0, p, net, b"queues", &[]));
    }
    for kind in kinds() {
        let AppKind::Custom(c) = kind else { continue };
        if c.filename.is_empty() || net.file_url_prefix.is_empty() {
            continue;
        }
        let settings: Vec<(&[u8], &[u8])> = c
            .settings
            .iter()
            .map(|(k, v)| (k.as_slice(), v.as_slice()))
            .collect();
        out.push(app(slot0, p, net, &c.name, &settings));
    }

    if let Some(line) = primary_line(reg, p).filter(|l| !l.external) {
        if p.show_call_parking {
            out.push(app(&line.name, p, net, b"parking", &[]));
        }
        if !line.mailbox.is_empty() && line.voicemail_uri.is_empty() {
            let require_password = matches!(
                application_settings(reg, p, "Voicemail").and_then(|a| a.kind.as_ref()),
                Some(AppKind::Voicemail(vm)) if vm.require_password
            );
            let settings: &[(&[u8], &[u8])] = if require_password {
                &[(b"require_password", b"1")]
            } else {
                &[]
            };
            out.push(app(&line.name, p, net, b"voicemail", settings));
        }
    }
    out
}

/// The firmware offered on `net`: the phone's `firmware=` profiles, or
/// without any, the firmware packages.
fn firmwares(reg: &Registry, p: &Phone, net: &Network, dir: &[u8]) -> Vec<pb::Firmware> {
    if p.firmware.is_empty() {
        return crate::firmware::offers(&net.file_url_prefix)
            .unwrap_or_default()
            .into_iter()
            .map(|o| pb::Firmware {
                model: Some(text(&o.model)),
                version: Some(text(&o.version)),
                url: Some(text(&[o.prefix, o.file].concat())),
                checksum: o.checksum,
                ..Default::default()
            })
            .collect();
    }
    let profiles: Vec<&FirmwareOpt> = p
        .firmware
        .iter()
        .filter_map(|name| reg.firmware.get(name))
        .filter(|fw| !fw.version.is_empty() && !fw.file.is_empty())
        .collect();
    let mut out: Vec<pb::Firmware> = profiles
        .iter()
        .filter(|_| !net.file_url_prefix.is_empty())
        .map(|fw| pb::Firmware {
            model: Some(text(&fw.model)),
            version: Some(text(&fw.version)),
            url: Some(url(&net.file_url_prefix, &fw.file)),
            checksum: crate::firmware::checksum(dir, &fw.file),
            ..Default::default()
        })
        .collect();
    let public_prefix: &[u8] = if net.public_firmware_url_prefix.is_empty() {
        b"http://dphone.dl.digium.com/firmware/asterisk/"
    } else {
        &net.public_firmware_url_prefix
    };
    out.extend(
        profiles
            .iter()
            .filter(|fw| fw.public_firmware)
            .map(|fw| pb::Firmware {
                model: Some(text(&fw.model)),
                version: Some(text(&fw.version)),
                url: Some(format!(
                    "{}{}/{}_{}_firmware.eff",
                    text(public_prefix),
                    text(&fw.version),
                    text(&fw.version),
                    text(&fw.model)
                )),
                public: Some(true),
                ..Default::default()
            }),
    );
    out
}

/// The profile of network `net`.
fn network_profile(reg: &Registry, p: &Phone, net: &Network, dir: &[u8]) -> pb::NetworkProfile {
    let mut l = Layer::default();
    let t = match primary_line(reg, p) {
        Some(line) if line.transport != Transport::Unset => line.transport,
        _ => net.transport,
    };
    l.set(
        "provisioning.server_url",
        bformat!(
            "sip:proxy@{}:{}{}",
            net.registration_address,
            net.registration_port_for(t),
            t.uri_option()
        ),
        false,
    );
    if !net.ntp_server.is_empty() {
        l.stock("ntp_server", &net.ntp_server, false);
    }
    if net.syslog_server.is_empty() || net.syslog_level.is_empty() {
        l.stock("enable_logging", "0", false);
    } else {
        l.stock("enable_logging", "1", false);
        l.stock("log_server", &net.syslog_server, false);
        if !net.syslog_port.is_empty() {
            l.stock("log_port", &net.syslog_port, false);
        }
    }
    if !net.syslog_level.is_empty() {
        l.stock("log_level", &net.syslog_level, false);
    }
    if !net.network_vlan_discovery_mode.is_empty() {
        l.stock(
            "network_vlan_discovery_mode",
            &net.network_vlan_discovery_mode,
            false,
        );
        if net.network_vlan_id > 0 {
            l.stock("network_vlan_id", net.network_vlan_id.to_string(), false);
            let rtp_qos = if net.rtp_qos == -1 { 6 } else { net.rtp_qos };
            l.stock("rtp_qos", rtp_qos.to_string(), false);
            l.stock("sip_qos", net.sip_qos.to_string(), false);
        }
    }
    for (id, value) in [
        ("sip_dscp", net.sip_dscp),
        ("rtp_dscp", net.rtp_dscp),
        ("pc_vlan_id", net.pc_vlan_id),
        ("pc_qos", net.pc_qos),
        ("udp_ka_interval", net.udp_ka_interval),
    ] {
        if value >= 0 {
            l.stock(id, value.to_string(), false);
        }
    }

    let c = &mut l.config;
    c.accounts = pb::Accounts {
        items: accounts(reg, p, net),
        ..Default::default()
    }
    .into();
    c.apps = pb::Apps {
        items: apps(reg, p, net),
        ..Default::default()
    }
    .into();
    c.firmwares = pb::Firmwares {
        items: firmwares(reg, p, net, dir),
        ..Default::default()
    }
    .into();

    let tones = p
        .ringtones
        .iter()
        .filter_map(|name| reg.ringtones.get(name))
        .filter(|tone| !tone.filename.is_empty() && !net.file_url_prefix.is_empty())
        .map(|tone| pb::Tone {
            file: pb::Resource {
                id: Some(text(&tone.name)),
                url: Some(url(&net.file_url_prefix, &tone.filename)),
                ..Default::default()
            }
            .into(),
            display: Some(text(if tone.alias.is_empty() {
                &tone.name
            } else {
                &tone.alias
            })),
            ..Default::default()
        })
        .collect();
    c.ringtones.get_or_insert_default().tones = pb::Tones {
        items: tones,
        ..Default::default()
    }
    .into();

    let lists = p
        .contacts
        .iter()
        .enumerate()
        .map(|(i, file)| pb::Resource {
            id: Some(i.to_string()),
            ..resource(dir, file, net)
        })
        .collect();
    c.contacts.get_or_insert_default().lists = pb::ContactLists {
        items: lists,
        ..Default::default()
    }
    .into();

    if !p.wallpaper_file.is_empty() {
        c.display.get_or_insert_default().wallpaper = resource(dir, &p.wallpaper_file, net).into();
    }
    if !p.opendeskphone_palette_file.is_empty() {
        c.display.get_or_insert_default().palette =
            resource(dir, &p.opendeskphone_palette_file, net).into();
    }

    let mut locked = Vec::new();
    if let Some(o) = &net.overrides {
        l.config.overlay(&o.config);
        locked = o.locked.iter().map(|path| locked_path(path)).collect();
    }
    pb::NetworkProfile {
        id: text(&net.name),
        cidr: text(&net.cidr),
        config: l.config.into(),
        locked,
        ..Default::default()
    }
}

/// The idle softkeys of `opendeskphone_idle_softkeys`.
fn idle_softkeys(keys: &[Vec<u8>]) -> pb::IdleSoftkeys {
    use pb::__buffa::oneof::idle_softkey::Action;
    use pb::SoftkeyFunction as F;
    let items = keys
        .iter()
        .filter_map(|key| {
            let action = match key.strip_prefix(b"app:") {
                Some(name) => Action::App(text(name)),
                None => Action::Function(
                    match key.as_slice() {
                        b"call_log" => F::SOFTKEY_FUNCTION_CALL_LOG,
                        b"contacts" => F::SOFTKEY_FUNCTION_CONTACTS,
                        b"status" => F::SOFTKEY_FUNCTION_STATUS,
                        b"menu" => F::SOFTKEY_FUNCTION_MENU,
                        b"apps" => F::SOFTKEY_FUNCTION_APPS,
                        b"dnd" => F::SOFTKEY_FUNCTION_DND,
                        b"forward" => F::SOFTKEY_FUNCTION_FORWARD,
                        b"redial" => F::SOFTKEY_FUNCTION_REDIAL,
                        b"theme" => F::SOFTKEY_FUNCTION_THEME,
                        b"voicemail" => F::SOFTKEY_FUNCTION_VOICEMAIL,
                        _ => return None,
                    }
                    .into(),
                ),
            };
            Some(pb::IdleSoftkey {
                action: Some(action),
                ..Default::default()
            })
        })
        .collect();
    pb::IdleSoftkeys {
        items,
        ..Default::default()
    }
}

fn wifi_network(n: &dpma_proto::opendeskphone::WifiNetwork) -> pb::WifiNetwork {
    let security = if n.passphrase.is_some() {
        pb::WifiSecurity::WIFI_SECURITY_WPA2_PERSONAL
    } else {
        pb::WifiSecurity::WIFI_SECURITY_OPEN
    };
    pb::WifiNetwork {
        ssid: Some(text(&n.ssid)),
        security: Some(security.into()),
        passphrase: n.passphrase.as_deref().map(text),
        hidden: n.hidden.then_some(true),
        static_ipv4: n
            .address
            .as_deref()
            .and_then(|a| a.split_once_str("/"))
            .map(|(address, prefix)| static_ipv4(address, prefix, n.gateway, &n.dns))
            .into(),
        ..Default::default()
    }
}

/// A static address from its parts; `address` and `prefix` are checked
/// already (`dpma_proto::opendeskphone::static_address`).
fn static_ipv4(
    address: &[u8],
    prefix: &[u8],
    gateway: Option<std::net::Ipv4Addr>,
    dns: &[std::net::Ipv4Addr],
) -> pb::StaticIpv4 {
    let dns: Vec<String> = dns.iter().map(|a| a.to_string()).collect();
    pb::StaticIpv4 {
        address: Some(text(address)),
        prefix_length: number(prefix),
        gateway: gateway.map(|g| g.to_string()),
        dns: if dns.is_empty() {
            Default::default()
        } else {
            pb::DnsServers {
                items: dns,
                ..Default::default()
            }
            .into()
        },
        ..Default::default()
    }
}

/// The BLF items of the file `name` in the file directory, a document
/// with `<blf_item>` elements (`<config><smart_blf><blf_items>`).
fn blf_items(dir: &[u8], name: &[u8]) -> Option<pb::BlfItems> {
    let path = crate::util::truncate(&bformat!("{}/{}", dir, name), 0x1000);
    let bytes = std::fs::read(crate::util::path(&path)).ok()?;
    let doc = String::from_utf8_lossy(&bytes);
    let doc = match roxmltree::Document::parse(&doc) {
        Ok(doc) => doc,
        Err(e) => {
            dpma_log!("BLF items file {} is not XML: {}", path, e);
            return None;
        }
    };
    let truthy = |v: &str| matches!(v.trim(), "1" | "true" | "yes");
    let items = doc
        .descendants()
        .filter(|n| n.has_tag_name("blf_item"))
        .map(|e| {
            let attr = |name| e.attribute(name).filter(|v| !v.is_empty());
            let location = attr("location").and_then(|l| match l {
                "main" => Some(pb::BlfLocation::BLF_LOCATION_MAIN.into()),
                "side" => Some(pb::BlfLocation::BLF_LOCATION_SIDE.into()),
                "expansion" => Some(pb::BlfLocation::BLF_LOCATION_EXPANSION.into()),
                _ => None,
            });
            pb::BlfItem {
                location,
                index: attr("index").and_then(|i| i.trim().parse().ok()),
                paging: attr("paging").map(truthy),
                contact_id: attr("contact_id").map(str::to_string),
                app_id: attr("app_id").map(str::to_string),
                blank: attr("blank").map(truthy),
                node: attr("node").and_then(|n| n.trim().parse().ok()),
                ..Default::default()
            }
        })
        .collect();
    Some(pb::BlfItems {
        items,
        ..Default::default()
    })
}

/// The settings of Open Desk Phone's own options.
fn opendeskphone_options(l: &mut Layer, p: &Phone) {
    for (path, value) in [
        ("access.ssh_enabled", &p.opendeskphone_ssh_enabled),
        (
            "provisioning.ignore_firmware",
            &p.opendeskphone_ignore_provisioned_firmware,
        ),
        ("access.metrics_enabled", &p.opendeskphone_metrics_enabled),
        ("access.serial_console", &p.opendeskphone_serial_console),
        ("access.mcp_enabled", &p.opendeskphone_mcp_enabled),
        ("access.mcp_password", &p.opendeskphone_mcp_password),
        ("display.theme", &p.opendeskphone_theme),
    ] {
        if !value.is_empty() {
            l.set(path, value, true);
        }
    }
    if let Some(set) = super::options::tone_set(&p.opendeskphone_tone_set) {
        l.set("region.tone_set", set, true);
    }
    if let Some((address, prefix)) = p.opendeskphone_static_address.split_once_str("/") {
        l.set("network.dhcp", "false", true);
        l.config.network.get_or_insert_default().static_ipv4 = static_ipv4(
            address,
            prefix,
            p.opendeskphone_static_gateway,
            &p.opendeskphone_static_dns,
        )
        .into();
        l.lock("network.static_ipv4");
    }

    let mut disabled: Vec<&[u8]> = p
        .opendeskphone_disabled_apps
        .iter()
        .map(Vec::as_slice)
        .collect();
    if !p.show_call_parking && !disabled.contains(&&b"parking"[..]) {
        disabled.push(b"parking");
    }
    if !disabled.is_empty() {
        let items = disabled
            .iter()
            .map(|id| pb::App {
                id: Some(text(id)),
                disabled: Some(true),
                ..Default::default()
            })
            .collect();
        l.config.apps = pb::Apps {
            items,
            ..Default::default()
        }
        .into();
    }
    for id in &p.opendeskphone_disabled_apps {
        l.lock(&format!("apps.{}.disabled", pb::path_key(&text(id))));
    }

    if !p.opendeskphone_idle_softkeys.is_empty() {
        l.config.display.get_or_insert_default().idle_softkeys =
            idle_softkeys(&p.opendeskphone_idle_softkeys).into();
        l.lock("display.idle_softkeys");
    }
    if !p.wallpaper_file.is_empty() {
        l.lock("display.wallpaper");
    }
    if !p.opendeskphone_palette_file.is_empty() {
        l.lock("display.palette");
    }
    if !p.opendeskphone_ssh_authorized_keys.is_empty() {
        let items = p
            .opendeskphone_ssh_authorized_keys
            .iter()
            .map(|key| pb::SshKey {
                key: Some(text(key)),
                ..Default::default()
            })
            .collect();
        l.config.access.get_or_insert_default().ssh_keys = pb::SshKeys {
            items,
            ..Default::default()
        }
        .into();
    }
    if !p.opendeskphone_wifi_networks.is_empty() {
        l.config.wifi = pb::Wifi {
            networks: p
                .opendeskphone_wifi_networks
                .iter()
                .map(wifi_network)
                .collect(),
            ..Default::default()
        }
        .into();
    }
    if let Some((url, credentials)) = crate::satellite::access(p) {
        l.config.provisioning.get_or_insert_default().satellite = pb::Satellite {
            url: Some(url),
            credentials: Some(credentials),
            ..Default::default()
        }
        .into();
        l.lock("provisioning.satellite.url");
        l.lock("provisioning.satellite.credentials");
    }
}

/// The stock settings that the document gives for every network.
fn stock_settings(l: &mut Layer, p: &Phone) {
    let prefs = p.lock_preferences;
    if p.transport_tls_allowed != -1 {
        l.stock(
            "transport_tls_allowed",
            p.transport_tls_allowed.to_string(),
            false,
        );
    }
    l.stock("enable_check_sync", flag(p.enable_check_sync), false);
    l.stock(
        "enable_blf_on_unused_line_keys",
        flag(p.blf_unused_linekeys),
        false,
    );
    l.stock(
        "blf_page_return_timeout",
        p.blf_page_return_timeout.to_string(),
        false,
    );
    if !p.timezone.is_empty() {
        l.stock("time_zone", &p.timezone, false);
    }
    l.stock("time_source", "ntp", false);
    if p.ntp_resync != 0 {
        l.stock("ntp_resync", (p.ntp_resync as u32).to_string(), false);
    }
    if p.contacts_max_subscriptions != 0 {
        l.stock(
            "contacts_max_subscriptions",
            p.contacts_max_subscriptions.to_string(),
            false,
        );
    }
    l.stock("web_ui_enabled", flag(p.web_ui_enabled), false);
    for (id, value) in [
        ("login_password", &p.login_password),
        ("accept_local_calls", &p.accept_local_calls),
        ("name_format", &p.name_format),
        ("lan_port_mode", &p.lan_port_mode),
        ("pc_port_mode", &p.pc_port_mode),
        ("ehs", &p.ehs),
        ("8021x_passthrough", &p.dot1x_passthrough),
        ("blf_contact_group", &p.blf_contact_group),
    ] {
        if !value.is_empty() {
            l.stock(id, value, false);
        }
    }
    for (id, value, set) in [
        ("brightness", p.brightness, p.brightness >= 0),
        ("contrast", p.contrast, p.contrast >= 0),
        (
            "backlight_dim_level",
            p.backlight_dim_level,
            p.backlight_dim_level >= 0,
        ),
        (
            "backlight_timeout",
            p.backlight_timeout,
            p.backlight_timeout > 0,
        ),
        (
            "dim_backlight",
            i32::from(p.dim_backlight && p.backlight_timeout != 0),
            true,
        ),
        ("ringer_volume", p.ringer_volume, p.ringer_volume >= 0),
        ("speaker_volume", p.speaker_volume, p.speaker_volume != 0),
        ("handset_volume", p.handset_volume, p.handset_volume != 0),
        ("headset_volume", p.headset_volume, p.headset_volume != 0),
        ("call_waiting_tone", i32::from(p.call_waiting_tone), true),
    ] {
        if set {
            l.stock(id, value.to_string(), prefs);
        }
    }
    if !p.active_locale.is_empty() {
        l.stock("locale", &p.active_locale, prefs);
    }
    l.stock(
        "allow_insecure_ssl",
        flag(p.allow_insecure_ssl),
        p.allow_insecure_ssl,
    );
    l.stock("expansion_enable", flag(p.expansion_enabled), false);
    if p.expansion_enabled {
        l.set("expansion.module", "EXP100", false);
    }
    let eapol: &[u8] = if p.dot1x_eapol_on_disconnect.is_empty() {
        b"0"
    } else {
        &p.dot1x_eapol_on_disconnect
    };
    l.stock("8021x_eapol_on_disconnect", eapol, false);
    if !p.parking_exten.is_empty() {
        l.stock("parking_lot_extension", &p.parking_exten, false);
        match p.parking_transfer_type {
            ParkingTransfer::Blind => l.stock("parking_lot_enable_blind_transfer", "1", false),
            ParkingTransfer::Attended => l.stock("parking_lot_enable_blind_transfer", "0", false),
            ParkingTransfer::Default => {}
        }
    }
}

/// The settings that the document gives for every network.
fn base(reg: &Registry, p: &Phone, dir: &[u8]) -> Layer {
    let mut l = Layer::default();
    stock_settings(&mut l, p);
    opendeskphone_options(&mut l, p);
    let active_ringtone: &[u8] = if p.active_ringtone.is_empty() {
        b"Digium"
    } else {
        &p.active_ringtone
    };
    l.stock("active_ringtone", active_ringtone, false);

    let c = &mut l.config;
    let alert = |alert_info: &[u8], ringtone: &[u8], ring_type: &[u8]| pb::Alert {
        alert_info: Some(text(alert_info)),
        ringtone: opt(ringtone),
        ring_type: ring_type_of(ring_type).map(Into::into),
        ..Default::default()
    };
    let mut alerts = vec![
        alert(b"normal", active_ringtone, b"normal"),
        alert(b"ring-answer", active_ringtone, b"ring-answer"),
        alert(b"visual", b"", b"visual"),
        alert(b"intercom", b"", b"answer"),
    ];
    for a in p.alerts.iter().filter_map(|name| reg.alerts.get(name)) {
        if !a.alert_info.is_empty() {
            let ring_type: &[u8] = if a.ring_type.is_empty() {
                b"normal"
            } else {
                &a.ring_type
            };
            alerts.push(alert(&a.alert_info, &a.ringtone, ring_type));
        }
    }
    c.ringtones.get_or_insert_default().alerts = pb::Alerts {
        items: alerts,
        ..Default::default()
    }
    .into();

    let listeners: Vec<pb::PagingListener> = p
        .multicastpages
        .iter()
        .filter(|name| !name.is_empty())
        .filter_map(|name| reg.pages.get(name))
        .enumerate()
        .map(|(i, page)| pb::PagingListener {
            id: Some((i + 1).to_string()),
            name: Some(text(if page.alias.is_empty() {
                &page.name
            } else {
                &page.alias
            })),
            address: opt(&page.address),
            port: number(&page.port),
            priority: number(&page.priority),
            interrupt_calls: match page.interrupt.trim_ascii() {
                b"0" => Some(pb::PageInterrupt::PAGE_INTERRUPT_NO.into()),
                b"1" => Some(pb::PageInterrupt::PAGE_INTERRUPT_HOLD.into()),
                b"2" => Some(pb::PageInterrupt::PAGE_INTERRUPT_DROP.into()),
                _ => None,
            },
            ..Default::default()
        })
        .collect();
    if !listeners.is_empty() {
        c.paging.get_or_insert_default().listeners = pb::PagingListeners {
            items: listeners,
            ..Default::default()
        }
        .into();
    }

    if !p.codecs.is_empty() {
        let items = p
            .codecs
            .iter()
            .map(|codec| {
                let (name, attrs) = CODECS[codec.index];
                let packetization = attrs
                    .split_once("packetization=\"")
                    .and_then(|(_, rest)| rest.split('"').next()?.parse().ok());
                let zero = codec.enabled.then_some(0);
                pb::Codec {
                    name: Some(name.into()),
                    enabled: Some(codec.enabled),
                    packetization_ms: packetization.filter(|_| codec.enabled),
                    jitter_min_ms: zero,
                    jitter_max_ms: zero,
                    jitter_target_ms: zero,
                    ..Default::default()
                }
            })
            .collect();
        c.codecs = pb::Codecs {
            items,
            ..Default::default()
        }
        .into();
    }

    if primary_line(reg, p).is_some_and(|line| !line.external) {
        let event = |id: &str| pb::Event {
            id: Some(id.into()),
            action: Some(pb::EventAction::EVENT_ACTION_APP.into()),
            ..Default::default()
        };
        let mut items = vec![event("digium.incomingCall.voicemail")];
        if p.show_call_parking {
            items.push(event("digium.parkingLot.parked"));
        }
        c.events = pb::Events {
            items,
            ..Default::default()
        }
        .into();
    }

    if !p.blf_items.is_empty() {
        match blf_items(dir, &p.blf_items) {
            Some(items) => c.blf.get_or_insert_default().items = items.into(),
            None => dpma_log!(
                "Phone '{}': the BLF items file '{}' is not in the file directory, so Open Desk Phone devices get no BLF items",
                p.name,
                p.blf_items
            ),
        }
    }
    l
}

/// The stock spellings of an alert's `ring_type`.
const RING_TYPES: [(&str, pb::RingType); 4] = [
    ("normal", pb::RingType::RING_TYPE_NORMAL),
    ("answer", pb::RingType::RING_TYPE_ANSWER),
    ("ring-answer", pb::RingType::RING_TYPE_RING_ANSWER),
    ("visual", pb::RingType::RING_TYPE_VISUAL),
];

/// An alert's `ring_type`; another value is logged and left out.
fn ring_type_of(value: &[u8]) -> Option<pb::RingType> {
    let found = RING_TYPES
        .iter()
        .find(|(name, _)| name.as_bytes() == value.trim_ascii());
    if found.is_none() {
        dpma_log!("Ring type '{}' left out of the configuration", value);
    }
    found.map(|(_, t)| *t)
}

/// The stock spelling of a ring type.
pub(super) fn ring_type_name(t: Option<buffa::EnumValue<pb::RingType>>) -> Option<&'static str> {
    let t = t?.as_known()?;
    RING_TYPES
        .iter()
        .find(|(_, r)| *r == t)
        .map(|(name, _)| *name)
}

/// Leaves out what an ATA does not have.
fn for_ata(phone: &mut pb::PhoneConfig) {
    let top = |path: &str| path.split('.').next().unwrap_or("").to_string();
    let configs = std::iter::once(phone.config.get_or_insert_default()).chain(
        phone
            .networks
            .iter_mut()
            .map(|n| n.config.get_or_insert_default()),
    );
    for config in configs {
        let other: Vec<String> = config
            .settings()
            .into_iter()
            .map(|(path, _)| top(&path))
            .filter(|t| !ATA_DOMAINS.contains(&t.as_str()))
            .collect();
        for t in other {
            let _ = config.clear_path(&t);
        }
        if let Some(p) = config.provisioning.as_option_mut() {
            p.satellite = Default::default();
        }
    }
    let keep = |l: &pb::LockedPath| {
        ATA_DOMAINS.contains(&top(&l.path).as_str())
            && !l.path.starts_with("provisioning.satellite")
    };
    phone.locked.retain(keep);
    for n in &mut phone.networks {
        n.locked.retain(keep);
    }
}

fn locked_path(path: &str) -> pb::LockedPath {
    pb::LockedPath {
        path: path.to_string(),
        ..Default::default()
    }
}

/// The configuration of `p` for a device of `model`.  The settings of a
/// phone of open_dpma.txtpb (`Phone::overrides`) win over those built from
/// the phone's options, and its locked paths come first.
pub(super) fn build(reg: &Registry, p: &Phone, dir: &[u8], model: &[u8]) -> pb::PhoneConfig {
    let mut base = base(reg, p, dir);
    if let Some(o) = &p.overrides {
        base.config.overlay(&o.config);
        let built = std::mem::replace(&mut base.locked, o.locked.clone());
        for path in built {
            base.lock(&path);
        }
    }
    let networks = p
        .networks
        .iter()
        .filter_map(|n| reg.networks.get(n))
        .map(|net| network_profile(reg, p, net, dir))
        .collect();
    let locked = base
        .locked
        .into_iter()
        .map(|path| locked_path(&path))
        .collect();
    let mut phone = pb::PhoneConfig {
        config: base.config.into(),
        networks,
        locked,
        ..Default::default()
    };
    if let Some(ata) = std::str::from_utf8(model).ok().and_then(Model::from_name) {
        for_ata(&mut phone);
        let lines = p
            .lines
            .iter()
            .take(MAX_LINES)
            .filter(|slot| !slot.name.is_empty() && reg.lines.contains(&slot.name))
            .count();
        if lines > ata.ports.len() {
            ast_log!(
                LOG_WARNING,
                "Phone '{}' has {} lines, but the {} has {} ports: the device uses only lines 1 to {}",
                p.name,
                lines,
                ata.name,
                ata.ports.len(),
                ata.ports.len()
            );
        }
    }
    phone
}

/// The configuration of phone `phone` for a device of `model` (from its
/// user agent; an ATA's leaves out what an ATA does not have).  `dir` is
/// the file directory.  As `build_config::get_config`, first synchronizes
/// the phone's applications and afterwards gives the phone's internal
/// lines a CustomPresence state.  `None` when the phone does not exist.
///
/// A phone's `config_file` is a stock firmware document, so it does not
/// apply: the configuration is built from the phone's options.
pub fn get_phone_config(phone: &[u8], dir: &[u8], model: &[u8]) -> Option<pb::PhoneConfig> {
    super::presence::user_application_sync(phone);
    let (config, internal) = {
        let _lines = crate::users::objects::lock_phone_lines(phone);
        let g = read();
        let reg = g.as_ref()?;
        let p = reg.phones.get(phone)?;
        if !p.config_file.is_empty() {
            dpma_log!(
                "Phone '{}': config_file is for stock firmware; an Open Desk Phone device gets the configuration of the phone's options",
                p.name
            );
        }
        // add_internal_line_account gives these lines their state, once
        // per network.
        let internal: Vec<Vec<u8>> = if p.networks.iter().any(|n| reg.networks.contains(n)) {
            p.lines
                .iter()
                .take(MAX_LINES)
                .filter(|slot| !slot.external && reg.lines.contains(&slot.name))
                .map(|slot| slot.name.clone())
                .collect()
        } else {
            Vec::new()
        };
        (build(reg, p, dir, model), internal)
    };
    for line in internal {
        options::init_custom_presence(&line);
    }
    Some(config)
}
