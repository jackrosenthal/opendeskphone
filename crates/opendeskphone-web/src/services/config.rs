//! `ConfigService`, `ContactsService`, and the stored-configuration parts
//! of `AccountsService` and `NetworkService`.

use super::with_config;
use crate::http::Ctx;
use crate::proto::opendeskphone::settings::v1 as settings_pb;
use crate::rpc::ConnectError;
use crate::{App, convert, pb};
use buffa::Enumeration as _;
use opendeskphone_config::contacts::parse_contacts;
use opendeskphone_config::view::Transport;
use opendeskphone_config::{ConfigStore, Element, IdleFunction, IdleSoftkey, Node};
use opendeskphone_state::{self as st, Command};
use std::net::Ipv4Addr;
use std::sync::Arc;

fn config_of(app: &App) -> Arc<opendeskphone_config::Config> {
    app.config
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .config()
}

fn clean(what: &str, s: &str, max: usize) -> Result<(), ConnectError> {
    if s.len() > max {
        return Err(ConnectError::invalid_argument(format!(
            "{what} is too long."
        )));
    }
    if s.chars().any(char::is_control) {
        return Err(ConnectError::invalid_argument(format!(
            "{what} contains an invalid character."
        )));
    }
    Ok(())
}

// -------------------------------------------------------------- settings

/// Settings whose values are not sent to the browser.
fn is_secret(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    ["password", "passcode", "passphrase", "secret"]
        .iter()
        .any(|w| id.rsplit('.').next().is_some_and(|leaf| leaf.contains(w)))
}

fn valid_setting_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .chars()
            .all(|c| c.is_ascii_graphic() && !c.is_ascii_whitespace())
}

/// The static address in effect, when it is the provisioning server's.
fn served_static(
    cfg: &opendeskphone_config::Config,
) -> Option<opendeskphone_config::view::StaticIpv4> {
    cfg.static_ipv4()
        .filter(|s| s.source == opendeskphone_config::SettingSource::Provisioned)
}

/// The settings that say how the phone gets its address.
fn addressing(path: &str) -> bool {
    path == "network.dhcp" || path.starts_with("network.static_ipv4.")
}

pub async fn list_settings(
    ctx: Ctx,
    req: pb::ListSettingsRequest,
) -> Result<pb::ListSettingsResponse, ConnectError> {
    let cfg = config_of(&ctx.app);
    let mut settings: Vec<pb::Setting> = cfg
        .settings()
        .into_iter()
        .filter(|(id, _)| id.starts_with(&req.prefix) && id != ADMIN_PASSWORD)
        .map(|(id, value)| {
            let secret = is_secret(&id);
            pb::Setting {
                value: if secret { String::new() } else { value },
                frozen: cfg.locked(&id),
                secret,
                provisioned: cfg.source(&id) == opendeskphone_config::SettingSource::Provisioned,
                id,
            }
        })
        .collect();
    settings.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(pb::ListSettingsResponse {
        settings,
        generation: cfg.generation(),
    })
}

const ADMIN_PASSWORD: &str = "access.admin_password";

pub async fn set_settings(
    ctx: Ctx,
    req: pb::SetSettingsRequest,
) -> Result<pb::SetSettingsResponse, ConnectError> {
    if req.changes.is_empty() {
        return Err(ConnectError::invalid_argument("no changes"));
    }
    for ch in &req.changes {
        if !valid_setting_id(&ch.id) {
            return Err(ConnectError::invalid_argument(format!(
                "not a setting ID: {:?}",
                ch.id
            )));
        }
        if ch.id == ADMIN_PASSWORD {
            return Err(ConnectError::invalid_argument(
                "use ChangePassword to change the web password",
            ));
        }
        clean(&ch.id, &ch.value, 4096)?;
    }
    with_config(&ctx.app, true, move |c| {
        let changes: Vec<(&str, &str)> = req
            .changes
            .iter()
            .map(|ch| (ch.id.as_str(), ch.value.as_str()))
            .collect();
        let cfg = c
            .set_many(&changes)
            .map_err(crate::services::config_error)?;
        Ok(pb::SetSettingsResponse {
            generation: cfg.generation(),
        })
    })
    .await
}

// ---------------------------------------------------------- idle softkeys

/// A softkey as its message (the settings file's `IdleSoftkey`, as this
/// crate generates it, with JSON).
fn pb_softkey(key: &IdleSoftkey) -> settings_pb::IdleSoftkey {
    use settings_pb::idle_softkey::{Action, Function};
    let action = match key {
        IdleSoftkey::Function(f) => Action::Function(
            Function::from_i32(f.number())
                .unwrap_or(Function::FUNCTION_UNSPECIFIED)
                .into(),
        ),
        IdleSoftkey::App(name) => Action::App(Box::new(settings_pb::App { name: name.clone() })),
    };
    settings_pb::IdleSoftkey {
        action: Some(action),
    }
}

/// The softkey a message stands for.
fn softkey_from(key: &settings_pb::IdleSoftkey) -> Result<IdleSoftkey, ConnectError> {
    use settings_pb::idle_softkey::Action;
    match &key.action {
        Some(Action::Function(f)) => {
            IdleFunction::from_number(f.to_i32()).map(IdleSoftkey::Function)
        }
        Some(Action::App(app)) => (app.name.len() <= 64
            && opendeskphone_config::settings::valid_app_name(&app.name))
        .then(|| IdleSoftkey::App(app.name.clone())),
        None => None,
    }
    .ok_or_else(|| ConnectError::invalid_argument("not a softkey"))
}

fn function_label(function: IdleFunction) -> &'static str {
    match function {
        IdleFunction::CallLog => "Call Log",
        IdleFunction::Contacts => "Contacts",
        IdleFunction::Status => "Status",
        IdleFunction::Menu => "Menu",
        IdleFunction::Apps => "Apps",
        IdleFunction::Dnd => "DND",
        IdleFunction::Forward => "Forward",
        IdleFunction::Redial => "Redial",
        IdleFunction::Theme => "Theme",
        IdleFunction::Voicemail => "Voicemail",
    }
}

/// The softkeys in effect and every softkey the phone offers: the
/// functions the model has (the theme selector only on a color model),
/// then an entry per app but the contacts and voicemail apps, which the
/// functions of those names stand for.
fn idle_softkeys(app: &App, cfg: &opendeskphone_config::Config) -> pb::IdleSoftkeys {
    let set = cfg.idle_softkeys();
    let choice = |key: &IdleSoftkey, label: &str| pb::IdleSoftkeyChoice {
        softkey: Some(pb_softkey(key)).into(),
        label: label.to_owned(),
    };
    let functions = IdleFunction::ALL
        .into_iter()
        .filter(|f| f.on_model(cfg.model()));
    let mut offered: Vec<IdleSoftkey> = functions.clone().map(IdleSoftkey::Function).collect();
    let mut choices: Vec<pb::IdleSoftkeyChoice> = functions
        .map(|f| choice(&IdleSoftkey::Function(f), function_label(f)))
        .collect();
    // The apps the phone has (one that is switched off is not among them).
    let apps = app.store.get::<st::Apps>();
    let app_label = |a: &st::AppInfo| {
        format!(
            "{} (app)",
            if a.display_name.is_empty() {
                &a.name
            } else {
                &a.display_name
            }
        )
    };
    for a in apps
        .installed
        .iter()
        .filter(|a| !matches!(a.name.as_str(), "contacts" | "voicemail"))
    {
        let key = IdleSoftkey::App(a.name.clone());
        choices.push(choice(&key, &app_label(a)));
        offered.push(key);
    }
    // A softkey in effect for an app that is not offered keeps its entry:
    // one for the contacts or the voicemail app, labeled as the other apps
    // are, and one for an app the phone does not have (the phone does not
    // show it), labeled with the app's name.
    for key in &set.keys {
        if let IdleSoftkey::App(name) = key
            && !offered.contains(key)
        {
            let label = apps
                .installed
                .iter()
                .find(|a| &a.name == name)
                .map(app_label)
                .unwrap_or_else(|| name.clone());
            choices.push(choice(key, &label));
            offered.push(key.clone());
        }
    }
    pb::IdleSoftkeys {
        softkeys: set.keys.iter().map(pb_softkey).collect(),
        source: super::ssh::setting_source(set.source).into(),
        locked: set.locked,
        choices,
    }
}

pub async fn get_idle_softkeys(
    ctx: Ctx,
    _req: pb::GetIdleSoftkeysRequest,
) -> Result<pb::GetIdleSoftkeysResponse, ConnectError> {
    let keys = idle_softkeys(&ctx.app, &config_of(&ctx.app));
    Ok(pb::GetIdleSoftkeysResponse {
        idle_softkeys: Some(keys).into(),
    })
}

pub async fn set_idle_softkeys(
    ctx: Ctx,
    req: pb::SetIdleSoftkeysRequest,
) -> Result<pb::SetIdleSoftkeysResponse, ConnectError> {
    if req.softkeys.len() > 64 {
        return Err(ConnectError::invalid_argument("too many softkeys"));
    }
    let list = req
        .softkeys
        .iter()
        .map(softkey_from)
        .collect::<Result<Vec<IdleSoftkey>, ConnectError>>()?;
    let app = ctx.app.clone();
    let keys = with_config(&ctx.app, true, move |c| {
        if c.config().idle_softkeys().locked {
            return Err(super::ssh::locked());
        }
        // An empty list drops the phone's list.
        let config = if list.is_empty() {
            c.unset("display.idle_softkeys")
                .map_err(crate::services::config_error)?
        } else {
            c.update_local(|l| {
                l.display.get_or_insert_default().idle_softkeys =
                    opendeskphone_config::pb::IdleSoftkeys {
                        items: list.iter().map(IdleSoftkey::to_config).collect(),
                        ..Default::default()
                    }
                    .into();
            })
            .map_err(crate::services::config_error)?
        };
        Ok(idle_softkeys(&app, &config))
    })
    .await?;
    Ok(pb::SetIdleSoftkeysResponse {
        idle_softkeys: Some(keys).into(),
    })
}

// ------------------------------------------------------------------ theme

/// The theme in effect and every built-in one.  A name the firmware does
/// not have is the default theme, as on the phone's screen.
fn theme(cfg: &opendeskphone_config::Config) -> pb::Theme {
    let set = cfg.theme();
    let (name, picture) = match &set.choice {
        opendeskphone_config::ThemeChoice::Builtin(name) => (name.as_str(), false),
        opendeskphone_config::ThemeChoice::Picture => (set.builtin.as_str(), true),
    };
    let id = st::THEMES
        .iter()
        .find(|w| w.id == name)
        .map_or(st::DEFAULT_THEME, |w| w.id);
    pb::Theme {
        id: id.to_owned(),
        source: super::ssh::setting_source(set.source).into(),
        locked: set.locked,
        choices: st::THEMES
            .iter()
            .map(|w| pb::ThemeChoice {
                id: w.id.to_owned(),
                name: w.name.to_owned(),
                family: w.family.to_owned(),
            })
            .collect(),
        picture,
    }
}

pub async fn get_theme(
    ctx: Ctx,
    _req: pb::GetThemeRequest,
) -> Result<pb::GetThemeResponse, ConnectError> {
    Ok(pb::GetThemeResponse {
        theme: Some(theme(&config_of(&ctx.app))).into(),
    })
}

pub async fn set_theme(
    ctx: Ctx,
    req: pb::SetThemeRequest,
) -> Result<pb::SetThemeResponse, ConnectError> {
    let id = req.id;
    if !id.is_empty() && !st::THEMES.iter().any(|w| w.id == id) {
        return Err(ConnectError::invalid_argument("not a theme"));
    }
    let set = with_config(&ctx.app, true, move |c| {
        if c.config().theme().locked {
            return Err(super::ssh::locked());
        }
        let config = c
            .update_local(|l| {
                l.display.get_or_insert_default().theme = (!id.is_empty()).then_some(id);
            })
            .map_err(crate::services::config_error)?;
        Ok(theme(&config))
    })
    .await?;
    Ok(pb::SetThemeResponse {
        theme: Some(set).into(),
    })
}

// --------------------------------------------------------------- network

/// The view's spelling of the VLAN discovery mode.
fn vlan_discovery_mode(stored: &str) -> pb::VlanDiscoveryMode {
    match stored.to_ascii_uppercase().as_str() {
        "MANUAL" => pb::VlanDiscoveryMode::Manual,
        "LLDP" => pb::VlanDiscoveryMode::Lldp,
        _ => pb::VlanDiscoveryMode::None,
    }
}

/// The setting value for a port mode as the view spells it.
fn port_mode_name(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "auto" => "PORT_MODE_AUTO",
        "10hd" => "PORT_MODE_10_HALF",
        "10fd" => "PORT_MODE_10_FULL",
        "100hd" => "PORT_MODE_100_HALF",
        "100fd" => "PORT_MODE_100_FULL",
        "1000fd" => "PORT_MODE_1000_FULL",
        "off" => "PORT_MODE_OFF",
        _ => return None,
    })
}

pub(crate) fn network_settings(app: &App) -> pb::NetworkSettings {
    let cfg = config_of(app);
    let n = cfg.network();
    let t = cfg.time();
    let ip = |a: Option<Ipv4Addr>| a.map(|a| a.to_string()).unwrap_or_default();
    // The server's static address, when in effect, is what the form shows.
    let served = served_static(&cfg);
    let (dhcp, static_ip, subnet_mask, gateway, dns) = match &served {
        Some(s) => (
            false,
            Some(s.address),
            Some(crate::convert::subnet_mask(s.prefix_len)),
            s.gateway,
            s.dns.clone(),
        ),
        None => (n.dhcp, n.static_ip, n.subnet_mask, n.gateway, n.dns.clone()),
    };
    pb::NetworkSettings {
        addressing_provisioned: served.is_some(),
        dhcp,
        static_ip: ip(static_ip),
        subnet_mask: ip(subnet_mask),
        gateway: ip(gateway),
        primary_dns: ip(dns.first().copied()),
        secondary_dns: ip(dns.get(1).copied()),
        domain: n.domain.unwrap_or_default(),
        vlan_discovery_mode: vlan_discovery_mode(&n.vlan_discovery_mode).into(),
        vlan_id: n.vlan_id.map(u32::from),
        pc_vlan_id: n.pc_vlan_id.map(u32::from),
        pc_qos: n.pc_qos as u32,
        pc_port_mode: n.pc_port_mode,
        lan_port_mode: n.lan_port_mode,
        sip_dscp: n.sip_dscp as u32,
        rtp_dscp: n.rtp_dscp as u32,
        sip_qos: n.sip_qos as u32,
        rtp_qos: n.rtp_qos as u32,
        dot1x_passthrough: n.dot1x_passthrough,
        ntp_server: t.ntp_server,
        time_zone: t.time_zone,
        ipv6_enabled: n.ipv6_enabled,
    }
}

pub async fn set_network_settings(
    ctx: Ctx,
    req: pb::SetNetworkSettingsRequest,
) -> Result<pb::SetNetworkSettingsResponse, ConnectError> {
    let s = req
        .settings
        .ok_or_else(|| ConnectError::invalid_argument("no settings"))?;
    let ip = |what: &str, v: &str| -> Result<(), ConnectError> {
        if v.is_empty() || v.parse::<Ipv4Addr>().is_ok() {
            Ok(())
        } else {
            Err(ConnectError::invalid_argument(format!(
                "{what} is not a valid IPv4 address."
            )))
        }
    };
    ip("The address", &s.static_ip)?;
    ip("The subnet mask", &s.subnet_mask)?;
    ip("The gateway", &s.gateway)?;
    ip("The primary DNS server", &s.primary_dns)?;
    ip("The secondary DNS server", &s.secondary_dns)?;
    if !s.dhcp {
        if s.static_ip.is_empty() || s.subnet_mask.is_empty() {
            return Err(ConnectError::invalid_argument(
                "A static IP address and subnet mask are required.",
            ));
        }
        let mask = u32::from(s.subnet_mask.parse::<Ipv4Addr>().expect("checked"));
        if mask == 0 || mask.leading_ones() + mask.trailing_zeros() != 32 {
            return Err(ConnectError::invalid_argument("Invalid subnet mask."));
        }
    }
    let vlan = |what: &str, v: Option<u32>| match v {
        Some(id) if !(1..=4094).contains(&id) => Err(ConnectError::invalid_argument(format!(
            "{what} must be 1 to 4094."
        ))),
        _ => Ok(()),
    };
    vlan("The VLAN ID", s.vlan_id)?;
    vlan("The PC port VLAN ID", s.pc_vlan_id)?;
    if s.sip_dscp > 63 || s.rtp_dscp > 63 {
        return Err(ConnectError::invalid_argument("DSCP must be 0 to 63."));
    }
    if s.sip_qos > 7 || s.rtp_qos > 7 || s.pc_qos > 7 {
        return Err(ConnectError::invalid_argument(
            "802.1p priority must be 0 to 7.",
        ));
    }
    let mode = match s.vlan_discovery_mode.as_known() {
        Some(pb::VlanDiscoveryMode::None) => "VLAN_DISCOVERY_NONE",
        Some(pb::VlanDiscoveryMode::Manual) => "VLAN_DISCOVERY_MANUAL",
        Some(pb::VlanDiscoveryMode::Lldp) => "VLAN_DISCOVERY_LLDP",
        Some(pb::VlanDiscoveryMode::Unspecified) | None => {
            return Err(ConnectError::invalid_argument("no VLAN discovery mode"));
        }
    };
    if mode == "VLAN_DISCOVERY_MANUAL" && s.vlan_id.is_none() {
        return Err(ConnectError::invalid_argument("Enter a voice VLAN ID."));
    }
    for (what, v) in [
        ("The domain", &s.domain),
        ("The NTP server", &s.ntp_server),
        ("The time zone", &s.time_zone),
    ] {
        clean(what, v, 255)?;
    }
    let port_mode = |what: &str, v: &str| -> Result<Option<String>, ConnectError> {
        if v.is_empty() {
            return Ok(None);
        }
        port_mode_name(v)
            .map(|m| Some(m.to_owned()))
            .ok_or_else(|| ConnectError::invalid_argument(format!("{what} is not a port mode.")))
    };
    let text = |v: &str| (!v.is_empty()).then(|| v.to_owned());
    let num = |v: Option<u32>| v.map(|v| v.to_string());
    let prefix = (!s.subnet_mask.is_empty()).then(|| {
        u32::from(s.subnet_mask.parse::<Ipv4Addr>().expect("checked"))
            .leading_ones()
            .to_string()
    });
    let dns: Vec<String> = [&s.primary_dns, &s.secondary_dns]
        .into_iter()
        .filter_map(|d| text(d))
        .collect();
    // `None` unsets the setting on the phone.
    let mut changes: Vec<(&'static str, Option<String>)> = vec![
        ("network.dhcp", Some(s.dhcp.to_string())),
        ("network.static_ipv4.address", text(&s.static_ip)),
        ("network.static_ipv4.prefix_length", prefix),
        ("network.static_ipv4.gateway", text(&s.gateway)),
        (
            "network.static_ipv4.dns",
            (!dns.is_empty()).then(|| opendeskphone_config::pb::list_text(&dns)),
        ),
        ("network.static_ipv4.domain", text(&s.domain)),
        ("network.vlan.discovery", Some(mode.to_owned())),
        ("network.vlan.id", num(s.vlan_id)),
        ("network.vlan.pc_id", num(s.pc_vlan_id)),
        ("network.vlan.pc_priority", num(Some(s.pc_qos))),
        ("network.qos.sip_dscp", num(Some(s.sip_dscp))),
        ("network.qos.rtp_dscp", num(Some(s.rtp_dscp))),
        ("network.qos.sip_priority", num(Some(s.sip_qos))),
        ("network.qos.rtp_priority", num(Some(s.rtp_qos))),
        (
            "network.dot1x.passthrough",
            Some(s.dot1x_passthrough.to_string()),
        ),
        ("network.ipv6.enabled", Some(s.ipv6_enabled.to_string())),
    ];
    // Left alone when the form sends them empty.
    for (path, v) in [
        (
            "network.pc_port_mode",
            port_mode("The PC port mode", &s.pc_port_mode)?,
        ),
        (
            "network.lan_port_mode",
            port_mode("The LAN port mode", &s.lan_port_mode)?,
        ),
        ("time.ntp_server", text(&s.ntp_server)),
        ("time.time_zone", text(&s.time_zone)),
    ] {
        if v.is_some() {
            changes.push((path, v));
        }
    }
    with_config(&ctx.app, true, move |c| {
        let cfg = c.config();
        // Write only what differs, so untouched settings stay provisioned
        // (and locked ones do not fail the whole save).  While the server's
        // static address is in effect the form shows it, not the phone's
        // address settings, which stay as they are.
        let served = served_static(&cfg).is_some();
        let diff: Vec<(&str, Option<String>)> = changes
            .into_iter()
            .filter(|(path, _)| !(served && addressing(path)))
            .filter(|(path, v)| cfg.get(path) != *v)
            .collect();
        let set: Vec<(&str, &str)> = diff
            .iter()
            .filter_map(|(path, v)| Some((*path, v.as_deref()?)))
            .collect();
        if !set.is_empty() {
            c.set_many(&set).map_err(crate::services::config_error)?;
        }
        for (path, _) in diff.iter().filter(|(_, v)| v.is_none()) {
            c.unset(path).map_err(crate::services::config_error)?;
        }
        Ok(())
    })
    .await?;
    if req.apply {
        // Not awaited: the address may change under this very connection.
        ctx.app.store.post(Command::ReconfigureNetwork);
    }
    Ok(pb::SetNetworkSettingsResponse {})
}

// -------------------------------------------------------------- accounts

fn pb_transport(t: Transport) -> buffa::EnumValue<pb::SipTransport> {
    (match t {
        Transport::Udp => pb::SipTransport::Udp,
        Transport::Tcp => pb::SipTransport::Tcp,
        Transport::Tls => pb::SipTransport::Tls,
    })
    .into()
}

fn transport_name(t: buffa::EnumValue<pb::SipTransport>) -> &'static str {
    match t.as_known().unwrap_or(pb::SipTransport::Udp) {
        pb::SipTransport::Tcp => "tcp",
        pb::SipTransport::Tls => "tls",
        _ => "udp",
    }
}

fn account_config(a: &opendeskphone_config::view::Account) -> pb::AccountConfig {
    let primary = a.primary.clone().unwrap_or_default();
    let alt = a.alternate.clone();
    pb::AccountConfig {
        index: a.index,
        account_id: a.account_id.clone(),
        enabled: a.enabled,
        register: a.register,
        username: a.username.clone(),
        authname: a.authname.clone(),
        password: String::new(),
        has_password: !a.password.is_empty() || primary.password.is_some(),
        display_name: if a.caller_id.is_empty() {
            a.display.clone()
        } else {
            a.caller_id.clone()
        },
        line_label: a.line_label.clone(),
        server: primary.server.clone(),
        port: primary.port as u32,
        transport: pb_transport(primary.transport),
        alternate_server: alt.as_ref().map(|h| h.server.clone()).unwrap_or_default(),
        alternate_port: alt.as_ref().map(|h| h.port as u32).unwrap_or(0),
        alternate_transport: alt
            .as_ref()
            .map(|h| pb_transport(h.transport))
            .unwrap_or_default(),
        outbound_proxy: a.outbound_proxy.clone().unwrap_or_default(),
        outbound_port: a.outbound_port.map(u32::from).unwrap_or(0),
        voicemail: a.voicemail.clone().unwrap_or_default(),
        srtp: primary.srtp,
        reregister_secs: primary.reregister,
    }
}

pub async fn list_accounts(
    ctx: Ctx,
    _req: pb::ListAccountsRequest,
) -> Result<pb::ListAccountsResponse, ConnectError> {
    let status = convert::accounts(&ctx.app.store.get::<st::Accounts>());
    let cfg = config_of(&ctx.app);
    Ok(pb::ListAccountsResponse {
        accounts: cfg.accounts().iter().map(account_config).collect(),
        status,
        max_accounts: cfg.max_accounts() as u32,
        local: cfg.source("accounts") == opendeskphone_config::SettingSource::Local,
    })
}

fn port(what: &str, p: u32) -> Result<u32, ConnectError> {
    if p > 65535 {
        Err(ConnectError::invalid_argument(format!(
            "{what} is not a valid port."
        )))
    } else {
        Ok(p)
    }
}

fn nonempty(v: &str) -> Option<String> {
    (!v.is_empty()).then(|| v.to_owned())
}

fn transport(t: buffa::EnumValue<pb::SipTransport>) -> opendeskphone_config::pb::Transport {
    use opendeskphone_config::pb::Transport;
    match transport_name(t) {
        "tcp" => Transport::TRANSPORT_TCP,
        "tls" => Transport::TRANSPORT_TLS,
        _ => Transport::TRANSPORT_UDP,
    }
}

/// Fills in a host from the form, keeping what the form does not model.
fn set_host(
    h: &mut opendeskphone_config::pb::Host,
    what: &str,
    server: &str,
    p: u32,
    t: buffa::EnumValue<pb::SipTransport>,
    srtp: bool,
) -> Result<(), ConnectError> {
    let p = match port(what, p)? {
        0 if transport_name(t) == "tls" => 5061,
        0 => 5060,
        p => p,
    };
    h.server = Some(server.to_owned());
    h.port = Some(p);
    h.transport = Some(transport(t).into());
    h.media_encryption = Some(
        if srtp {
            opendeskphone_config::pb::MediaEncryption::MEDIA_ENCRYPTION_SDES
        } else {
            opendeskphone_config::pb::MediaEncryption::MEDIA_ENCRYPTION_NONE
        }
        .into(),
    );
    Ok(())
}

/// The account for an edited form, starting from the account in effect so
/// fields the form does not model survive.
fn account_message(
    a: &pb::AccountConfig,
    existing: Option<&opendeskphone_config::pb::Account>,
) -> Result<opendeskphone_config::pb::Account, ConnectError> {
    for (what, v) in [
        ("The user name", &a.username),
        ("The authentication name", &a.authname),
        ("The password", &a.password),
        ("The display name", &a.display_name),
        ("The line label", &a.line_label),
        ("The server", &a.server),
        ("The alternate server", &a.alternate_server),
        ("The outbound proxy", &a.outbound_proxy),
        ("The voicemail number", &a.voicemail),
        ("The account ID", &a.account_id),
    ] {
        clean(what, v, 255)?;
    }
    if a.username.is_empty() {
        return Err(ConnectError::invalid_argument(format!(
            "Line {}: a username is required.",
            a.index + 1
        )));
    }
    if a.server.is_empty() {
        return Err(ConnectError::invalid_argument(format!(
            "Line {}: a server is required.",
            a.index + 1
        )));
    }
    let mut e = existing.cloned().unwrap_or_default();
    e.enabled = Some(a.enabled);
    e.register = Some(a.register);
    e.account_id = Some(if a.account_id.is_empty() {
        a.username.clone()
    } else {
        a.account_id.clone()
    });
    e.username = Some(a.username.clone());
    e.authname = if a.authname == a.username {
        None
    } else {
        nonempty(&a.authname)
    };
    if !a.password.is_empty() || existing.is_none() {
        e.password = Some(a.password.clone());
    }
    e.caller_id = nonempty(&a.display_name);
    e.display = nonempty(&a.display_name);
    e.line_label = nonempty(&a.line_label);
    e.voicemail = nonempty(&a.voicemail);
    e.outbound_proxy = nonempty(&a.outbound_proxy);
    let out_port = port("The outbound proxy port", a.outbound_port)?;
    e.outbound_port = (out_port != 0).then_some(out_port);
    let reregister = if a.reregister_secs == 0 {
        300
    } else {
        a.reregister_secs.clamp(30, 86_400)
    };
    let primary = e.primary.get_or_insert_default();
    set_host(
        primary,
        "The server port",
        &a.server,
        a.port,
        a.transport,
        a.srtp,
    )?;
    primary.reregister_seconds = Some(reregister);
    if a.alternate_server.is_empty() {
        e.alternate = Default::default();
    } else {
        let alternate = e.alternate.get_or_insert_default();
        set_host(
            alternate,
            "The backup server port",
            &a.alternate_server,
            a.alternate_port,
            a.alternate_transport,
            a.srtp,
        )?;
        alternate.reregister_seconds.get_or_insert(reregister);
    }
    Ok(e)
}

pub async fn set_accounts(
    ctx: Ctx,
    req: pb::SetAccountsRequest,
) -> Result<pb::SetAccountsResponse, ConnectError> {
    with_config(&ctx.app, true, move |c| {
        let cfg = c.config();
        let existing = &cfg.effective().accounts.items;
        let max = cfg.max_accounts() as u32;
        let mut items: Vec<opendeskphone_config::pb::Account> = Vec::new();
        for a in &req.accounts {
            if a.index >= max {
                return Err(ConnectError::invalid_argument(format!(
                    "This model supports {max} accounts."
                )));
            }
            let line = a.index + 1;
            if items.iter().any(|i| i.index == Some(line)) {
                return Err(ConnectError::invalid_argument(format!(
                    "account {line} is given twice"
                )));
            }
            let mut item = account_message(a, existing.iter().find(|e| e.index == Some(line)))?;
            item.index = Some(line);
            items.push(item);
        }
        c.set_local_accounts(items)
            .map_err(crate::services::config_error)?;
        Ok(pb::SetAccountsResponse {})
    })
    .await
}

pub async fn clear_local_accounts(
    ctx: Ctx,
    _req: pb::ClearLocalAccountsRequest,
) -> Result<pb::ClearLocalAccountsResponse, ConnectError> {
    with_config(&ctx.app, true, |c| {
        c.clear_local_accounts()
            .map_err(crate::services::config_error)?;
        Ok(pb::ClearLocalAccountsResponse {})
    })
    .await
}

// -------------------------------------------------------------- contacts

fn set_or_remove(e: &mut Element, name: &str, value: &str) {
    if value.is_empty() {
        e.remove_attr(name)
    } else {
        e.set_attr(name, value)
    }
}

fn list_name(name: &str) -> Result<(), ConnectError> {
    let ok = !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && !name.ends_with(".tmp")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if ok {
        Ok(())
    } else {
        Err(ConnectError::invalid_argument(
            "List names may contain only letters, digits, '-', '_', and '.'.",
        ))
    }
}

fn read_list(c: &ConfigStore, name: &str) -> Result<String, ConnectError> {
    let data = c
        .nvdata()
        .contact_list(name)
        .map_err(|e| ConnectError::internal(e.to_string()))?
        .ok_or_else(|| ConnectError::not_found(format!("no contact list named {name}")))?;
    String::from_utf8(data)
        .map_err(|_| ConnectError::new(crate::rpc::Code::DataLoss, "the list is not text"))
}

pub async fn list_contact_lists(
    ctx: Ctx,
    _req: pb::ListContactListsRequest,
) -> Result<pb::ListContactListsResponse, ConnectError> {
    with_config(&ctx.app, false, |c| {
        let mut names = c.nvdata().contact_list_names().unwrap_or_default();
        names.retain(|n| list_name(n).is_ok());
        names.sort();
        // A list the server supplies is stored under its ID, spelled as
        // stock spells an ID in a file name.
        let served: Vec<String> = c
            .config()
            .contact_sources()
            .iter()
            .map(|s| {
                s.id.replace('%', "%25")
                    .replace('.', "%2E")
                    .replace('/', "%2F")
            })
            .collect();
        let lists = names
            .into_iter()
            .map(|name| {
                match read_list(c, &name).and_then(|t| {
                    parse_contacts(&t).map_err(|e| ConnectError::invalid_argument(e.to_string()))
                }) {
                    Ok(groups) => pb::ContactListInfo {
                        provisioned: served.contains(&name),
                        name,
                        groups: groups.len() as u32,
                        contacts: groups.iter().map(|g| g.contacts.len() as u32).sum(),
                        error: String::new(),
                    },
                    Err(e) => pb::ContactListInfo {
                        provisioned: served.contains(&name),
                        name,
                        groups: 0,
                        contacts: 0,
                        error: e.message.unwrap_or_default(),
                    },
                }
            })
            .collect();
        Ok(pb::ListContactListsResponse { lists })
    })
    .await
}

pub async fn get_contact_list(
    ctx: Ctx,
    req: pb::GetContactListRequest,
) -> Result<pb::GetContactListResponse, ConnectError> {
    list_name(&req.name)?;
    with_config(&ctx.app, false, move |c| {
        let text = read_list(c, &req.name)?;
        let groups = parse_contacts(&text)
            .map_err(|e| ConnectError::new(crate::rpc::Code::DataLoss, e.to_string()))?;
        Ok(pb::GetContactListResponse {
            groups: groups
                .into_iter()
                .map(|g| pb::ContactGroup {
                    id: g.id,
                    name: g.group_name,
                    contacts: g
                        .contacts
                        .into_iter()
                        .map(|k| pb::Contact {
                            id: k.id,
                            first_name: k.first_name,
                            last_name: k.last_name,
                            organization: k.organization,
                            contact_type: k.contact_type,
                            subscribe_to: k.subscribe_to.unwrap_or_default(),
                            numbers: k
                                .numbers
                                .into_iter()
                                .map(|n| pb::ContactNumber {
                                    dial: n.dial,
                                    label: n.label,
                                    primary: n.primary,
                                })
                                .collect(),
                        })
                        .collect(),
                })
                .collect(),
        })
    })
    .await
}

/// Serializes groups in the stock shape, reusing stored elements so that
/// attributes this form does not model survive an edit.
fn contacts_document(
    groups: &[pb::ContactGroup],
    old: &[opendeskphone_config::contacts::ContactGroup],
) -> Result<Element, ConnectError> {
    let mut root = Element::new("phonebooks");
    let mut used_ids = std::collections::HashSet::new();
    for (gi, g) in groups.iter().enumerate() {
        clean("A group name", &g.name, 255)?;
        clean("A group ID", &g.id, 255)?;
        let mut ge = Element::new("contacts");
        ge.set_attr("group_name", &g.name);
        ge.set_attr("editable", "1");
        ge.set_attr("id", if g.id.is_empty() { "local" } else { &g.id });
        let old_group = old.iter().find(|o| o.id == g.id).or(old.get(gi));
        for k in &g.contacts {
            for (what, v) in [
                ("A first name", &k.first_name),
                ("A last name", &k.last_name),
                ("An organization", &k.organization),
                ("A contact ID", &k.id),
                ("A contact type", &k.contact_type),
                ("A presence extension", &k.subscribe_to),
            ] {
                clean(what, v, 255)?;
            }
            if k.first_name.is_empty() && k.last_name.is_empty() && k.organization.is_empty() {
                return Err(ConnectError::invalid_argument(
                    "Enter a name or organization.",
                ));
            }
            let old_contact = old_group.and_then(|og| {
                og.contacts
                    .iter()
                    .find(|oc| !k.id.is_empty() && oc.id == k.id)
            });
            let mut ce = old_contact
                .map(|oc| oc.raw.clone())
                .unwrap_or_else(|| Element::new("contact"));
            let mut id = k.id.clone();
            if id.is_empty() || !used_ids.insert(id.clone()) {
                // New contact (or a duplicated ID): give it a fresh one.
                id = format!("web-{}", &crate::auth::random_token()[..12]);
                used_ids.insert(id.clone());
            }
            ce.set_attr("id", &id);
            ce.set_attr("first_name", &k.first_name);
            ce.set_attr("last_name", &k.last_name);
            ce.set_attr("organization", &k.organization);
            ce.set_attr(
                "contact_type",
                if k.contact_type.is_empty() {
                    "sip"
                } else {
                    &k.contact_type
                },
            );
            set_or_remove(&mut ce, "subscribe_to", &k.subscribe_to);
            ce.remove_children(|c| c.name == "numbers");
            let mut numbers = Element::new("numbers");
            let primary_index = k.numbers.iter().position(|n| n.primary).unwrap_or(0);
            for (ni, n) in k.numbers.iter().enumerate() {
                clean("A number", &n.dial, 255)?;
                clean("A number label", &n.label, 255)?;
                if n.dial.is_empty() {
                    continue;
                }
                let mut ne = old_contact
                    .and_then(|oc| oc.numbers.iter().find(|on| on.dial == n.dial))
                    .map(|on| on.raw.clone())
                    .unwrap_or_else(|| Element::new("number"));
                ne.set_attr("dial", &n.dial);
                ne.set_attr("label", &n.label);
                if ni == primary_index {
                    ne.set_attr("primary", "1")
                } else {
                    ne.remove_attr("primary")
                }
                numbers.children.push(Node::Element(ne));
            }
            ce.children.push(Node::Element(numbers));
            ge.children.push(Node::Element(ce));
        }
        root.children.push(Node::Element(ge));
    }
    Ok(root)
}

pub async fn put_contact_list(
    ctx: Ctx,
    req: pb::PutContactListRequest,
) -> Result<pb::PutContactListResponse, ConnectError> {
    list_name(&req.name)?;
    let app = ctx.app.clone();
    with_config(&ctx.app, false, move |c| {
        let old = read_list(c, &req.name)
            .ok()
            .and_then(|t| parse_contacts(&t).ok())
            .unwrap_or_default();
        let doc = contacts_document(&req.groups, &old)?;
        c.nvdata()
            .write_contact_list(&req.name, doc.to_document().as_bytes())
            .map_err(|e| ConnectError::internal(e.to_string()))?;
        Ok(())
    })
    .await?;
    app.store.post(Command::ReloadContacts);
    Ok(pb::PutContactListResponse {})
}

pub async fn delete_contact_list(
    ctx: Ctx,
    req: pb::DeleteContactListRequest,
) -> Result<pb::DeleteContactListResponse, ConnectError> {
    list_name(&req.name)?;
    let app = ctx.app.clone();
    with_config(&ctx.app, false, move |c| {
        read_list(c, &req.name)?;
        c.nvdata()
            .remove(&format!("contact_lists/{}", req.name))
            .map_err(|e| ConnectError::internal(e.to_string()))
    })
    .await?;
    app.store.post(Command::ReloadContacts);
    Ok(pb::DeleteContactListResponse {})
}

pub async fn export_contact_list(
    ctx: Ctx,
    req: pb::ExportContactListRequest,
) -> Result<pb::ExportContactListResponse, ConnectError> {
    list_name(&req.name)?;
    with_config(&ctx.app, false, move |c| {
        Ok(pb::ExportContactListResponse {
            xml: read_list(c, &req.name)?,
        })
    })
    .await
}

pub async fn import_contact_list(
    ctx: Ctx,
    req: pb::ImportContactListRequest,
) -> Result<pb::ImportContactListResponse, ConnectError> {
    list_name(&req.name)?;
    let groups = parse_contacts(&req.xml)
        .map_err(|e| ConnectError::invalid_argument(format!("Invalid contact list: {e}")))?;
    if groups.is_empty() {
        return Err(ConnectError::invalid_argument(
            "No contacts found in the file.",
        ));
    }
    let contacts = groups.iter().map(|g| g.contacts.len() as u32).sum();
    let app = ctx.app.clone();
    with_config(&ctx.app, false, move |c| {
        c.nvdata()
            .write_contact_list(&req.name, req.xml.as_bytes())
            .map_err(|e| ConnectError::internal(e.to_string()))
    })
    .await?;
    app.store.post(Command::ReloadContacts);
    Ok(pb::ImportContactListResponse { contacts })
}
