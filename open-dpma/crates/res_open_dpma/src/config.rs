//! The `[general]` section of res_digium_phone.conf (`general` of
//! open_dpma.txtpb).

use crate::server_config::{Loaded, Source};
use dpma_ast::config::Category;
use dpma_ast::log::{LOG_ERROR, LOG_WARNING};
use dpma_ast::{ast_log, bformat, dpma_log};
use dpma_proto::config::server as srv;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, RwLock};

/// Authentication flags (shared with the session layer).
pub mod auth {
    /// A user must be selected (everything except plain `mac`).
    pub const USER: u32 = 1 << 0;
    /// The phone's own pin must be supplied.
    pub const PIN: u32 = 1 << 1;
    /// The global pin (or the phone's group_pin) must be supplied.
    pub const GLOBALPIN: u32 = 1 << 2;
    /// The MAC address must match.
    pub const MAC: u32 = 1 << 3;
    /// The global pin is required to fetch the user list.
    pub const USERLIST_GLOBALPIN: u32 = 1 << 4;
    /// Not in the official DPMA: the session was created while
    /// `config_auth` or `userlist_auth` had an invalid value, so its
    /// requests are checked with the flags of the configuration in effect
    /// when they arrive (see `General::invalid_config_auth`).  The other
    /// flags of such a session are what the official DPMA would have
    /// used, so that its HandshakeResponse is the same.
    pub const USE_CURRENT: u32 = 1 << 5;
}

/// A `config_auth` or `userlist_auth` line whose value is none of the
/// option's values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidAuth {
    pub value: Vec<u8>,
    pub lineno: i32,
}

pub use dpma_proto::cert::{DEFAULT_APPSERVER_CERTIFICATE, DEFAULT_PHONE_CA};

pub const DEFAULT_SERVICE_NAME: &str = "Digium Phone Config Server";
pub const DEFAULT_PJSIP_MESSAGE_CONTEXT: &str = "dpma_pjsip_message_context";
pub const DEFAULT_PORT: &str = "5060";
pub const DEFAULT_INITIAL_THREADS: u32 = 1;
pub const DEFAULT_MAX_THREADS: u32 = 4;
pub const DEFAULT_MESSAGE_DELAY: u32 = 5;
pub const DEFAULT_SATELLITE_BIND: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), 8090);

#[derive(Debug, Clone)]
pub struct General {
    pub auth_flags: u32,
    /// The first `config_auth` line with an invalid value.  While there is
    /// one, every TokenRequest is refused.
    ///
    /// Deviation: the official DPMA ignores such a line without a word,
    /// which leaves the authentication of the other lines in effect, or
    /// none (`disabled`): a misspelled value can hand out every phone's
    /// configuration.
    pub invalid_config_auth: Option<InvalidAuth>,
    /// The first `userlist_auth` line with an invalid value.  While there
    /// is one, every UserlistRequest is refused (deviation, as for
    /// `invalid_config_auth`).
    pub invalid_userlist_auth: Option<InvalidAuth>,
    pub discovery_enabled: bool,
    pub initial_threads: u32,
    pub max_threads: u32,
    pub message_delay: u32,
    pub globalpin: Vec<u8>,
    pub mdns_address: Vec<u8>,
    pub mdns_port: Vec<u8>,
    pub mdns_transport: Vec<u8>,
    pub service_name: Vec<u8>,
    pub pjsip_message_context: Vec<u8>,
    pub file_directory: Vec<u8>,
    pub firmware_package_file: Vec<u8>,
    pub firmware_package_directory: Vec<u8>,
    pub server_uuid: Vec<u8>,
    pub registration_address: Vec<u8>,
    pub registration_port: Vec<u8>,
    pub firmware_url_prefix: Vec<u8>,
    /// Path to a PEM file with the server certificate sent to phones during
    /// the handshake; empty (the default) uses the embedded
    /// [`DEFAULT_APPSERVER_CERTIFICATE`].
    pub appserver_certificate: Vec<u8>,
    /// Path to a PEM bundle of the CA certificates phone certificates are
    /// verified against; empty (the default) uses the embedded
    /// [`DEFAULT_PHONE_CA`].
    pub phone_ca_file: Vec<u8>,
    /// Not in the official DPMA: when the firmware package contains an
    /// Open Desk Phone image, migrate phones that contact the server
    /// running stock firmware (see `crate::d80_migrate`).
    pub d80_stock_firmware_migration: bool,
    /// Only in open_dpma.txtpb: the URL that satellite phones connect to
    /// (see `crate::satellite`).
    pub satellite_url: Option<String>,
    pub satellite_bind: SocketAddr,
}

impl General {
    fn defaults() -> General {
        let file_dir = bformat!("{}/digium_phones", dpma_ast::var_dir());
        General {
            auth_flags: auth::USER,
            invalid_config_auth: None,
            invalid_userlist_auth: None,
            discovery_enabled: true,
            initial_threads: DEFAULT_INITIAL_THREADS,
            max_threads: DEFAULT_MAX_THREADS,
            message_delay: DEFAULT_MESSAGE_DELAY,
            globalpin: Vec::new(),
            mdns_address: Vec::new(),
            mdns_port: Vec::new(),
            mdns_transport: Vec::new(),
            service_name: DEFAULT_SERVICE_NAME.into(),
            pjsip_message_context: DEFAULT_PJSIP_MESSAGE_CONTEXT.into(),
            file_directory: file_dir,
            firmware_package_file: Vec::new(),
            firmware_package_directory: Vec::new(),
            server_uuid: Vec::new(),
            registration_address: Vec::new(),
            registration_port: Vec::new(),
            firmware_url_prefix: Vec::new(),
            appserver_certificate: Vec::new(),
            phone_ca_file: Vec::new(),
            d80_stock_firmware_migration: true,
            satellite_url: None,
            satellite_bind: DEFAULT_SATELLITE_BIND,
        }
    }

    /// The pjsip message context, never empty.
    pub fn message_context(&self) -> &[u8] {
        if self.pjsip_message_context.is_empty() {
            DEFAULT_PJSIP_MESSAGE_CONTEXT.as_bytes()
        } else {
            &self.pjsip_message_context
        }
    }

    pub fn service_name(&self) -> &[u8] {
        if self.service_name.is_empty() {
            DEFAULT_SERVICE_NAME.as_bytes()
        } else {
            &self.service_name
        }
    }

    pub fn mdns_port(&self) -> &[u8] {
        if self.mdns_port.is_empty() {
            DEFAULT_PORT.as_bytes()
        } else {
            &self.mdns_port
        }
    }

    pub fn registration_port(&self) -> &[u8] {
        if self.registration_port.is_empty() {
            DEFAULT_PORT.as_bytes()
        } else {
            &self.registration_port
        }
    }

    /// The flags that a request of a session with `session_flags` is
    /// checked with: the session's, or this configuration's for a session
    /// created while `config_auth` or `userlist_auth` was invalid
    /// ([`auth::USE_CURRENT`]).
    pub fn effective_auth_flags(&self, session_flags: u32) -> u32 {
        if session_flags & auth::USE_CURRENT != 0 {
            self.auth_flags
        } else {
            session_flags
        }
    }
}

static CURRENT: RwLock<Option<Arc<General>>> = RwLock::new(None);

/// The current general configuration (defaults if never loaded).
pub fn get() -> Arc<General> {
    if let Some(c) = CURRENT.read().unwrap().as_ref() {
        return c.clone();
    }
    Arc::new(General::defaults())
}

fn parse_uint(name: &str, value: &[u8]) -> Option<u32> {
    match std::str::from_utf8(value.trim_ascii())
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
    {
        Some(v) => Some(v),
        None => {
            ast_log!(
                LOG_WARNING,
                "Invalid value '{}' - '{}' must be an an integer greater or equal to zero",
                value,
                name
            );
            None
        }
    }
}

/// A whole number, as Rust's `str::parse` reads it (surrounding white
/// space ignored).
fn parse_i64(value: &[u8]) -> Option<i64> {
    std::str::from_utf8(value.trim_ascii()).ok()?.parse().ok()
}

/// Load (or reload) the general configuration, after reading the
/// configuration file again (`server_config::reload`).  Returns the
/// previous configuration, if any, so callers can react to changes.
pub fn load() -> Result<(Option<Arc<General>>, Arc<General>), ()> {
    let source = match crate::server_config::reload() {
        Loaded::Ok(s) => s,
        Loaded::Missing => {
            dpma_log!("'{}' is missing.", crate::server_config::file());
            return Err(());
        }
        Loaded::Invalid => {
            dpma_log!("'{}' is invalid.", crate::server_config::file());
            return Err(());
        }
    };
    let mut g = General::defaults();
    match &*source {
        Source::Conf(cats) => from_conf(&mut g, cats),
        Source::Txtpb(t) => {
            if let Some(general) = t.config.general.as_option() {
                from_txtpb(&mut g, general);
            }
        }
    }

    if g.initial_threads > g.max_threads {
        g.initial_threads = g.max_threads;
    }
    // A session created now must not keep this configuration's flags once
    // the value is corrected: those flags lack the check that the invalid
    // line was meant to ask for.
    if g.invalid_config_auth.is_some() || g.invalid_userlist_auth.is_some() {
        g.auth_flags |= auth::USE_CURRENT;
    }

    let new = Arc::new(g);
    let old = CURRENT.write().unwrap().replace(new.clone());
    Ok((old, new))
}

pub fn unload() {
    CURRENT.write().unwrap().take();
}

/// The settings as the official DPMA holds them for `digium_phones show
/// settings` and service discovery: each text cut to the size of the
/// official DPMA's buffer for it, and its defaults for empty texts.
#[derive(Debug, Clone)]
pub struct Settings {
    pub auth_flags: u32,
    /// Not in the official DPMA: [`General::invalid_config_auth`].
    pub invalid_config_auth: Option<InvalidAuth>,
    /// Not in the official DPMA: [`General::invalid_userlist_auth`].
    pub invalid_userlist_auth: Option<InvalidAuth>,
    pub enable_discovery: bool,
    pub delay: u32,
    /// `password` (the global pin), 0x100 bytes.
    pub password: Vec<u8>,
    pub mdns_addr: Vec<u8>,
    /// "5060" when empty.
    pub mdns_port: Vec<u8>,
    pub mdns_transport: Vec<u8>,
    /// "Digium Phone Config Server" when empty.
    pub service_name: Vec<u8>,
    /// "dpma_pjsip_message_context" when empty.
    pub pjsip_message_context: Vec<u8>,
    /// "<astvarlibdir>/digium_phones" when empty.
    pub file_dir: Vec<u8>,
    pub firmware_package_dir: Vec<u8>,
    pub server_uuid: Vec<u8>,
}

impl Settings {
    /// The announced SIP URI of this server; None without an
    /// `mdns_address`.
    pub fn sip_url(&self) -> Option<Vec<u8>> {
        let sep = if self.mdns_transport.is_empty() {
            ""
        } else {
            ";transport="
        };
        (!self.mdns_addr.is_empty()).then(|| {
            bformat!(
                "sip:proxy@{}:{}{}{}",
                self.mdns_addr,
                self.mdns_port,
                sep,
                self.mdns_transport
            )
        })
    }
}

/// `ast_copy_string` into a buffer of `size` bytes: at most `size - 1`
/// bytes, up to a NUL.
fn cut(value: &[u8], size: usize) -> Vec<u8> {
    let v = dpma_ast::dpma_bytes::c_view(value);
    v[..v.len().min(size - 1)].to_vec()
}

/// `value`, or `default` when it is empty.
fn or(value: Vec<u8>, default: &str) -> Vec<u8> {
    if value.is_empty() {
        default.as_bytes().to_vec()
    } else {
        value
    }
}

/// The settings of the current configuration; None while none is loaded.
pub fn settings() -> Option<Settings> {
    let g = CURRENT.read().unwrap().clone()?;
    Some(Settings {
        auth_flags: g.auth_flags,
        invalid_config_auth: g.invalid_config_auth.clone(),
        invalid_userlist_auth: g.invalid_userlist_auth.clone(),
        enable_discovery: g.discovery_enabled,
        delay: g.message_delay,
        password: cut(&g.globalpin, 0x100),
        mdns_addr: cut(&g.mdns_address, 0x200),
        mdns_port: or(cut(g.mdns_port(), 10), DEFAULT_PORT),
        mdns_transport: cut(&g.mdns_transport, 10),
        service_name: or(cut(&g.service_name, 0x80), DEFAULT_SERVICE_NAME),
        pjsip_message_context: or(
            cut(&g.pjsip_message_context, 0x50),
            DEFAULT_PJSIP_MESSAGE_CONTEXT,
        ),
        file_dir: match cut(&g.file_directory, 0x1000) {
            d if d.is_empty() => default_file_dir(),
            d => d,
        },
        firmware_package_dir: cut(&g.firmware_package_directory, 0x1000),
        server_uuid: cut(&g.server_uuid, 0x200),
    })
}

/// "<astvarlibdir>/digium_phones", cut to 0x1000 bytes.
pub fn default_file_dir() -> Vec<u8> {
    cut(&bformat!("{}/digium_phones", dpma_ast::var_dir()), 0x1000)
}

/// The `[general]` section of res_digium_phone.conf.
fn from_conf(g: &mut General, cats: &[Category]) {
    let mut mdns_port_set = false;
    if let Some(cat) = cats
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(b"general"))
    {
        for v in &cat.vars {
            let name = v.name.to_ascii_lowercase();
            let value = v.value.as_slice();
            match name.as_slice() {
                b"globalpin" => g.globalpin = value.into(),
                b"userlist_auth" => {
                    if value.eq_ignore_ascii_case(b"disabled") {
                        g.auth_flags &= !auth::USERLIST_GLOBALPIN;
                    } else if value.eq_ignore_ascii_case(b"globalpin") {
                        g.auth_flags |= auth::USERLIST_GLOBALPIN;
                    } else {
                        ast_log!(
                            LOG_ERROR,
                            "Invalid value '{}' for userlist_auth at line {} of {}: user list requests are refused until the value is disabled or globalpin",
                            value,
                            v.lineno,
                            crate::server_config::file()
                        );
                        g.invalid_userlist_auth.get_or_insert(InvalidAuth {
                            value: value.into(),
                            lineno: v.lineno,
                        });
                    }
                }
                b"mdns_address" => g.mdns_address = value.into(),
                b"mdns_port" => {
                    g.mdns_port = value.into();
                    mdns_port_set = true;
                }
                b"mdns_transport" => g.mdns_transport = value.into(),
                b"registration_address" => {
                    g.registration_address = value.into();
                    if g.mdns_address.is_empty() {
                        g.mdns_address = value.into();
                    }
                }
                b"registration_port" => {
                    g.registration_port = value.into();
                    if !mdns_port_set {
                        g.mdns_port = value.into();
                    }
                }
                b"service_name" => g.service_name = value.into(),
                b"service_discovery_enabled" => {
                    g.discovery_enabled = dpma_ast::util::ast_true(value)
                }
                b"config_auth" => {
                    let mode = value.to_ascii_lowercase();
                    match mode.as_slice() {
                        b"mac_pin" => g.auth_flags |= auth::USER | auth::PIN | auth::MAC,
                        b"mac_globalpin" => {
                            g.auth_flags |= auth::USER | auth::GLOBALPIN | auth::MAC
                        }
                        b"mac" => g.auth_flags = (g.auth_flags & !auth::USER) | auth::MAC,
                        b"pin" => g.auth_flags |= auth::USER | auth::PIN,
                        b"globalpin" => g.auth_flags |= auth::USER | auth::GLOBALPIN,
                        b"disabled" => g.auth_flags |= auth::USER,
                        _ => {
                            ast_log!(
                                LOG_ERROR,
                                "Invalid value '{}' for config_auth at line {} of {}: configuration token requests are refused until the value is disabled, mac, pin, globalpin, mac_pin, or mac_globalpin",
                                value,
                                v.lineno,
                                crate::server_config::file()
                            );
                            g.invalid_config_auth.get_or_insert(InvalidAuth {
                                value: value.into(),
                                lineno: v.lineno,
                            });
                        }
                    }
                }
                b"file_directory" => g.file_directory = value.into(),
                b"firmware_url_prefix" => g.firmware_url_prefix = value.into(),
                b"firmware_package_directory" => set_package_directory(g, value),
                b"server_uuid" => g.server_uuid = value.into(),
                b"pjsip_message_context" => g.pjsip_message_context = value.into(),
                b"transaction_max_threads" => match parse_i64(value) {
                    Some(n) if n >= 1 => g.max_threads = n as u32,
                    _ => {
                        dpma_log!(
                            "transaction_max_threads must be numerical value >= 1. Forcing to default value ({}).",
                            DEFAULT_MAX_THREADS
                        );
                        g.max_threads = DEFAULT_MAX_THREADS;
                    }
                },
                b"transaction_initial_threads" => match parse_i64(value) {
                    Some(n) if n >= 1 => g.initial_threads = n as u32,
                    _ => {
                        dpma_log!(
                            "transaction_initial_threads must be numerical value >= 1. Forcing to default value ({}).",
                            DEFAULT_INITIAL_THREADS
                        );
                        g.initial_threads = DEFAULT_INITIAL_THREADS;
                    }
                },
                b"message_delay" => {
                    if let Some(n) = parse_uint("message_delay", value) {
                        g.message_delay = n;
                    }
                }
                // Additions of this implementation.
                b"appserver_certificate" => g.appserver_certificate = value.into(),
                b"phone_ca_file" => g.phone_ca_file = value.into(),
                b"d80_stock_firmware_migration" => {
                    g.d80_stock_firmware_migration = dpma_ast::util::ast_true(value)
                }
                _ => dpma_log!("Unknown configuration parameter '{}'", v.name),
            }
        }
    }
}

/// `general` of open_dpma.txtpb.
fn from_txtpb(g: &mut General, t: &srv::General) {
    use srv::{ConfigAuth as C, UserlistAuth as U};
    let text = |v: &Option<String>| v.as_deref().map(|s| s.as_bytes().to_vec());
    let port = |v: Option<u32>| v.map(|p| p.to_string().into_bytes());
    if let Some(v) = text(&t.globalpin) {
        g.globalpin = v;
    }
    match t.userlist_auth.and_then(|v| v.as_known()) {
        Some(U::USERLIST_AUTH_DISABLED) => g.auth_flags &= !auth::USERLIST_GLOBALPIN,
        Some(U::USERLIST_AUTH_GLOBALPIN) => g.auth_flags |= auth::USERLIST_GLOBALPIN,
        _ => {}
    }
    match t.config_auth.and_then(|v| v.as_known()) {
        Some(C::CONFIG_AUTH_MAC_PIN) => g.auth_flags |= auth::USER | auth::PIN | auth::MAC,
        Some(C::CONFIG_AUTH_MAC_GLOBALPIN) => {
            g.auth_flags |= auth::USER | auth::GLOBALPIN | auth::MAC
        }
        Some(C::CONFIG_AUTH_MAC) => g.auth_flags = (g.auth_flags & !auth::USER) | auth::MAC,
        Some(C::CONFIG_AUTH_PIN) => g.auth_flags |= auth::USER | auth::PIN,
        Some(C::CONFIG_AUTH_GLOBALPIN) => g.auth_flags |= auth::USER | auth::GLOBALPIN,
        Some(C::CONFIG_AUTH_DISABLED) => g.auth_flags |= auth::USER,
        _ => {}
    }
    if let Some(v) = t.service_discovery_enabled {
        g.discovery_enabled = v;
    }
    if let Some(v) = text(&t.service_name) {
        g.service_name = v;
    }
    if let Some(v) = text(&t.registration.server) {
        g.registration_address = v;
    }
    if let Some(v) = port(t.registration.port) {
        g.registration_port = v;
    }
    g.mdns_address = text(&t.mdns.server).unwrap_or_else(|| g.registration_address.clone());
    g.mdns_port = port(t.mdns.port).unwrap_or_else(|| g.registration_port.clone());
    if let Some(v) = t.mdns.transport.and_then(|v| v.as_known()) {
        g.mdns_transport = crate::users::Transport::from(v).type_str().into();
    }
    if let Some(v) = text(&t.server_uuid) {
        g.server_uuid = v;
    }
    if let Some(v) = text(&t.file_directory) {
        g.file_directory = v;
    }
    if let Some(v) = text(&t.firmware_url_prefix) {
        g.firmware_url_prefix = v;
    }
    if let Some(v) = &t.firmware_package_directory {
        set_package_directory(g, v.as_bytes());
    }
    if let Some(v) = text(&t.pjsip_message_context) {
        g.pjsip_message_context = v;
    }
    if let Some(n) = t.transaction_initial_threads {
        g.initial_threads = if n >= 1 { n } else { DEFAULT_INITIAL_THREADS };
    }
    if let Some(n) = t.transaction_max_threads {
        g.max_threads = if n >= 1 { n } else { DEFAULT_MAX_THREADS };
    }
    if let Some(n) = t.message_delay {
        g.message_delay = n;
    }
    if let Some(v) = text(&t.appserver_certificate) {
        g.appserver_certificate = v;
    }
    if let Some(v) = text(&t.phone_ca_file) {
        g.phone_ca_file = v;
    }
    if let Some(v) = t.d80_stock_firmware_migration {
        g.d80_stock_firmware_migration = v;
    }
    if let Some(v) = &t.satellite_url {
        set_satellite_url(g, v);
    }
    if let Some(v) = &t.satellite_bind {
        set_satellite_bind(g, v);
    }
}

fn set_satellite_url(g: &mut General, value: &str) {
    g.satellite_url = None;
    if value.trim().is_empty() {
        return;
    }
    match value.parse::<opendeskphone_satellite::Url>() {
        Ok(url) => g.satellite_url = Some(url.to_string()),
        Err(e) => ast_log!(
            LOG_ERROR,
            "Invalid value '{}' for satellite_url in {}: {}: satellite phones cannot connect",
            value,
            crate::server_config::TXTPB_FILE,
            e
        ),
    }
}

fn set_satellite_bind(g: &mut General, value: &str) {
    match value.trim().parse() {
        Ok(bind) => g.satellite_bind = bind,
        Err(_) => ast_log!(
            LOG_ERROR,
            "Invalid value '{}' for satellite_bind in {}: not an IP address and port, e.g., {}",
            value,
            crate::server_config::TXTPB_FILE,
            DEFAULT_SATELLITE_BIND
        ),
    }
}

fn set_package_directory(g: &mut General, value: &[u8]) {
    let sep = if value.ends_with(b"/") { "" } else { "/" };
    g.firmware_package_directory = bformat!("{}{}", value, sep);
    g.firmware_package_file = bformat!("{}{}{}", value, sep, crate::firmware::PACKAGE_CONFIG_FILE);
}
