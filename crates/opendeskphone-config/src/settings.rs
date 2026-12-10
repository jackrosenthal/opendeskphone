//! Typed forms of settings that the firmware reads in more than one place:
//! where a value came from, the theme, the idle softkeys, and the Wi-Fi
//! networks.
//!
//! `opendeskphone.settings.v1` ([`pb`]) keeps the alarms, call log, and
//! feature settings the D-series saves, the web interface's idle softkey
//! messages, and the old settings file (`settings.txtpb`) that the
//! migration reads.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use buffa::Enumeration as _;
use dpma_proto::config as cfg;
use dpma_proto::config::layers::Source;

#[cfg(feature = "std")]
#[allow(unused_imports, clippy::all)]
pub mod pb {
    include!(concat!(env!("OUT_DIR"), "/opendeskphone.settings.v1.rs"));
}

#[cfg(feature = "std")]
pub use pb::ThemeSync;

/// The settings file of firmware before the store; the migration reads it.
#[cfg(feature = "std")]
pub const SETTINGS_FILE: &str = "opendeskphone/settings.txtpb";

/// Where an effective setting value came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingSource {
    /// Neither set locally nor provisioned.
    Default,
    /// Set on the phone.
    Local,
    /// Supplied by the provisioning server.
    Provisioned,
}

impl From<Source> for SettingSource {
    fn from(s: Source) -> Self {
        match s {
            Source::Default => SettingSource::Default,
            Source::Local => SettingSource::Local,
            Source::Provisioned => SettingSource::Provisioned,
        }
    }
}

/// An effective setting: its value, where it came from, and whether the
/// provisioning server locked it (local changes then have no effect).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolved<T> {
    pub value: T,
    pub source: SettingSource,
    pub locked: bool,
}

/// What the theme of a color model is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemeChoice {
    /// A built-in theme by name; empty is the default one.  The name
    /// is as it was set, trimmed and in lower case: whether the firmware
    /// has such a theme is the UI's to say (it shows the default one
    /// for a name it does not know).
    Builtin(String),
    /// The provisioning server's picture (`display.wallpaper`), with the
    /// palette file that came with it, if one did.
    Picture,
}

/// The theme in effect, where the choice came from, and whether the
/// provisioning server locked it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theme {
    pub choice: ThemeChoice,
    pub source: SettingSource,
    pub locked: bool,
    /// The built-in theme shown while a chosen picture cannot be (not
    /// downloaded yet, or not a picture): the name in effect, else empty.
    pub builtin: String,
}

/// A function an idle softkey can have.  The discriminants are the values
/// of the `SoftkeyFunction` enum of the configuration and of the
/// `IdleSoftkey.Function` enum of `settings.proto`, which the web
/// interface's messages use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleFunction {
    /// The call log; labeled "Missed Calls" while there are unseen ones.
    CallLog = 1,
    Contacts = 2,
    /// Phone information.
    Status = 3,
    Menu = 4,
    /// The app launcher.
    Apps = 5,
    /// Switches Do Not Disturb.
    Dnd = 6,
    /// The call forwarding menu.
    Forward = 7,
    Redial = 8,
    /// The theme selector.  Only the color models have themes; on the
    /// others the softkey is not shown.
    Theme = 9,
    Voicemail = 10,
}

impl IdleFunction {
    pub const ALL: [IdleFunction; 10] = {
        use IdleFunction::*;
        [
            CallLog, Contacts, Status, Menu, Apps, Dnd, Forward, Redial, Voicemail, Theme,
        ]
    };

    /// The value of the protobuf enums.
    pub fn number(self) -> i32 {
        self as i32
    }

    pub fn from_number(number: i32) -> Option<IdleFunction> {
        Self::ALL.into_iter().find(|f| f.number() == number)
    }

    /// Whether `model` has the function: every model has every one but
    /// the theme selector, which only the color models have.
    pub fn on_model(self, model: crate::Model) -> bool {
        self != IdleFunction::Theme || model.is_color()
    }
}

/// A softkey of the idle screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdleSoftkey {
    Function(IdleFunction),
    /// Opens the app of this name.
    App(String),
}

/// True for a name an app softkey can carry.
pub fn valid_app_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

impl IdleSoftkey {
    /// The softkey in the web interface's messages.
    #[cfg(feature = "std")]
    pub fn to_setting(&self) -> pb::IdleSoftkey {
        use pb::idle_softkey::{Action, Function};
        let action = match self {
            IdleSoftkey::Function(f) => Action::Function(
                Function::from_i32(f.number())
                    .expect("the proto enum has every function")
                    .into(),
            ),
            IdleSoftkey::App(name) => Action::App(Box::new(pb::App { name: name.clone() })),
        };
        pb::IdleSoftkey {
            action: Some(action),
        }
    }

    /// `None` for an entry that is empty, or names no app.
    #[cfg(feature = "std")]
    pub fn from_setting(entry: &pb::IdleSoftkey) -> Option<IdleSoftkey> {
        use pb::idle_softkey::Action;
        match entry.action.as_ref()? {
            Action::Function(f) => IdleFunction::from_number(f.to_i32()).map(IdleSoftkey::Function),
            Action::App(app) => {
                valid_app_name(&app.name).then(|| IdleSoftkey::App(app.name.clone()))
            }
        }
    }

    /// The softkey in the configuration.
    pub fn to_config(&self) -> cfg::IdleSoftkey {
        use cfg::idle_softkey::Action;
        let action = match self {
            IdleSoftkey::Function(f) => Action::Function(
                cfg::SoftkeyFunction::from_i32(f.number())
                    .expect("the proto enum has every function")
                    .into(),
            ),
            IdleSoftkey::App(name) => Action::App(name.clone()),
        };
        cfg::IdleSoftkey {
            action: Some(action),
            ..Default::default()
        }
    }

    /// `None` for an entry that is empty, or names no app.
    pub fn from_config(entry: &cfg::IdleSoftkey) -> Option<IdleSoftkey> {
        use cfg::idle_softkey::Action;
        match entry.action.as_ref()? {
            Action::Function(f) => IdleFunction::from_number(f.to_i32()).map(IdleSoftkey::Function),
            Action::App(name) => valid_app_name(name).then(|| IdleSoftkey::App(name.clone())),
        }
    }
}

/// The D80's defaults are the home buttons that the touch skin shows
/// before the phone has a configuration (`IdleSoftkey::touch_defaults` in
/// opendeskphone-ui), so the two lists must stay the same.
pub fn default_idle_softkeys(model: crate::Model) -> Vec<IdleSoftkey> {
    use IdleFunction::*;
    let keys: &[IdleFunction] = match model {
        crate::Model::D80 => &[
            CallLog, Contacts, Voicemail, Redial, Dnd, Forward, Apps, Menu,
        ],
        _ => &[CallLog, Contacts, Status, Menu, Apps, Dnd, Forward, Theme],
    };
    keys.iter()
        .copied()
        .filter(|f| f.on_model(model))
        .map(IdleSoftkey::Function)
        .collect()
}

/// The idle screen's softkeys in effect, where they came from, and whether
/// the provisioning server locked them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdleSoftkeys {
    pub keys: Vec<IdleSoftkey>,
    pub source: SettingSource,
    pub locked: bool,
    /// Entries that name no softkey this firmware has.
    pub skipped: usize,
}

/// True for a plain public-key line: `<type> <base64> [comment]`, one line,
/// no options field.
pub fn valid_public_key_line(line: &str) -> bool {
    let mut f = line.split(' ');
    let kind = f.next().unwrap_or("");
    let blob = f.next().unwrap_or("");
    !line.contains(['\n', '\r', '\0'])
        && (kind.starts_with("ssh-") || kind.starts_with("ecdsa-sha2-") || kind.starts_with("sk-"))
        && blob.len() >= 16
        && blob
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'='))
}

/// How a saved Wi-Fi network is secured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WifiSecurity {
    Open,
    Wpa2Personal,
}

/// IPv4 addressing on a Wi-Fi network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WifiIpv4 {
    Dhcp,
    Static {
        address: Ipv4Addr,
        prefix_len: u8,
        gateway: Option<Ipv4Addr>,
        dns: Vec<Ipv4Addr>,
    },
}

/// A saved Wi-Fi network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiNetwork {
    pub ssid: String,
    pub security: WifiSecurity,
    /// Empty for an open network.
    pub passphrase: String,
    pub hidden: bool,
    pub ipv4: WifiIpv4,
    /// [`SettingSource::Local`] or [`SettingSource::Provisioned`].
    pub source: SettingSource,
}

/// 1 to 32 bytes.
pub fn valid_ssid(ssid: &str) -> bool {
    (1..=32).contains(&ssid.len())
}

/// 8 to 63 printable ASCII characters, or 64 hexadecimal digits.
pub fn valid_wpa2_passphrase(passphrase: &str) -> bool {
    let printable = (8..=63).contains(&passphrase.len())
        && passphrase.bytes().all(|c| (0x20..=0x7e).contains(&c));
    let hex = passphrase.len() == 64 && passphrase.bytes().all(|c| c.is_ascii_hexdigit());
    printable || hex
}

impl WifiNetwork {
    /// What is wrong with the network, if anything: the SSID, the
    /// passphrase of a WPA2 network, or a static address that is not a host
    /// on its network.
    pub fn problem(&self) -> Option<String> {
        if !valid_ssid(&self.ssid) {
            return Some("an SSID is 1 to 32 bytes".into());
        }
        if self.security == WifiSecurity::Wpa2Personal && !valid_wpa2_passphrase(&self.passphrase) {
            return Some(
                "a WPA2 passphrase is 8 to 63 printable ASCII characters, or 64 hexadecimal digits"
                    .into(),
            );
        }
        if let WifiIpv4::Static {
            address,
            prefix_len,
            gateway,
            dns,
        } = &self.ipv4
        {
            if crate::view::host_with_prefix(&format!("{address}/{prefix_len}")).is_none() {
                return Some(format!(
                    "{address}/{prefix_len} is not a host address on its network"
                ));
            }
            if let Some(bad) = gateway
                .iter()
                .chain(dns)
                .find(|a| crate::view::host_ipv4(&a.to_string()).is_none())
            {
                return Some(format!("{bad} is not a host address"));
            }
        }
        None
    }

    /// The network in the configuration.
    pub fn to_config(&self) -> cfg::WifiNetwork {
        let security = match self.security {
            WifiSecurity::Open => cfg::WifiSecurity::WIFI_SECURITY_OPEN,
            WifiSecurity::Wpa2Personal => cfg::WifiSecurity::WIFI_SECURITY_WPA2_PERSONAL,
        };
        let mut entry = cfg::WifiNetwork {
            ssid: Some(self.ssid.clone()),
            security: Some(security.into()),
            passphrase: (self.security != WifiSecurity::Open).then(|| self.passphrase.clone()),
            hidden: Some(self.hidden),
            ..Default::default()
        };
        if let WifiIpv4::Static {
            address,
            prefix_len,
            gateway,
            dns,
        } = &self.ipv4
        {
            entry.static_ipv4 = cfg::StaticIpv4 {
                address: Some(address.to_string()),
                prefix_length: Some(u32::from(*prefix_len)),
                gateway: gateway.map(|g| g.to_string()),
                dns: cfg::DnsServers {
                    items: dns.iter().map(|d| d.to_string()).collect(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }
            .into();
        }
        entry
    }

    /// The network an entry of the configuration stands for; `None` for an
    /// entry with a [`problem`](Self::problem), or an address that does not
    /// parse.
    pub fn from_config(entry: &cfg::WifiNetwork, source: SettingSource) -> Option<WifiNetwork> {
        let security = match entry.security.as_ref().and_then(|s| s.as_known()) {
            None
            | Some(cfg::WifiSecurity::WIFI_SECURITY_UNSPECIFIED)
            | Some(cfg::WifiSecurity::WIFI_SECURITY_OPEN) => WifiSecurity::Open,
            Some(cfg::WifiSecurity::WIFI_SECURITY_WPA2_PERSONAL) => WifiSecurity::Wpa2Personal,
        };
        let ipv4 = wifi_ipv4(entry.static_ipv4.as_option())?;
        let passphrase = if security == WifiSecurity::Open {
            String::new()
        } else {
            entry.passphrase.clone().unwrap_or_default()
        };
        let n = WifiNetwork {
            ssid: entry.ssid.clone().unwrap_or_default(),
            security,
            passphrase,
            hidden: entry.hidden.unwrap_or(false),
            ipv4,
            source,
        };
        n.problem().is_none().then_some(n)
    }
}

/// `None` when any of the addresses does not parse.
fn wifi_ipv4(s: Option<&cfg::StaticIpv4>) -> Option<WifiIpv4> {
    let Some(s) = s else {
        return Some(WifiIpv4::Dhcp);
    };
    let parse = |v: &str| v.trim().parse().ok();
    Some(WifiIpv4::Static {
        address: parse(s.address.as_deref()?)?,
        prefix_len: u8::try_from(s.prefix_length?).ok()?,
        gateway: match s.gateway.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(g) => Some(parse(g)?),
        },
        dns: s
            .dns
            .items
            .iter()
            .map(|d| parse(d))
            .collect::<Option<_>>()?,
    })
}
