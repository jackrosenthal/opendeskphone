//! The phone configuration document, and the phone settings it is built
//! from (the primary line, the application settings, and whether the
//! phone shows call parking).
//!
//! The document is built as text with the official DPMA's format strings,
//! one append per `ast_str_append` of the official DPMA, in the same order
//! and under the same conditions.  The only libxml2 round trip is the one
//! the official DPMA makes to merge a `contacts_display_rules` file.
//!
//! The settings that the devices' schema has come from the phone's
//! configuration (`build_proto`), which carries the settings of a phone of
//! open_dpma.txtpb, so the document of a phone of either file is the same.
//! A value that the stock setting table cannot convert is left out.

use super::*;
use crate::xmlutil;
use dpma_ast::dpma_bytes::{ByteSlice, ByteVec};
use dpma_ast::xml::Doc;
use dpma_ast::{bformat, dpma_log};
use dpma_proto::config::{self as pb, stock, Fields};

/// Size of the official DPMA's escape buffers.
const ESC_BUF: usize = 0x100;

/// Escape buffer for an SSH public key line, which does not fit the
/// official DPMA's 256 bytes: every character of the longest accepted line
/// as a six-byte entity.
const SSH_KEY_ESC_BUF: usize = 0xc001;

/// Allocated size of the `ast_str` the official DPMA's ConfigRequest
/// handler builds the document in (`ast_str_create(0x400)`).
pub const INITIAL_BUF: usize = 0x400;

fn esc(s: &[u8]) -> Vec<u8> {
    xmlutil::escape(s, ESC_BUF)
}

/// A text of the configuration for a place where the official DPMA writes
/// the text as it is (see `dpma_proto::xml::attr_value`): the same bytes
/// unless the document would not be well formed with them.
///
/// Deviation: the official DPMA writes these texts unchanged, so a `"`, a
/// `<`, or an `&` that begins no reference, e.g., in `idle_company_text`,
/// makes a document that no phone can read.
fn val(s: impl AsRef<[u8]>) -> Vec<u8> {
    dpma_proto::xml::attr_value(s.as_ref())
}

/// The output buffer.  Besides the text it tracks the allocation size the
/// official DPMA's `ast_str` would have, because `insert_display_rules`
/// stores the merged document with `ast_str_set(buf, len, ...)`, which
/// drops the last character when the buffer has to grow (see
/// `insert_display_rules`).
struct Out<'a> {
    s: &'a mut Vec<u8>,
    cap: usize,
}

impl Out<'_> {
    /// `ast_str_append(&buf, 0, "%s", text)` as `__ast_str_helper` sizes it.
    fn ap(&mut self, text: &[u8]) {
        let need = self.s.len() + text.len() + 1;
        if need > self.cap {
            self.cap = need + 16 + need / 4;
        }
        self.s.push_str(text);
    }
}

macro_rules! ap {
    ($o:expr, $($arg:tt)*) => {
        $o.ap(&bformat!($($arg)*))
    };
}

/// The URL prefix to put in front of `path`: none when the path is
/// absolute or already a URL (contains "//").
fn url_prefix<'a>(path: &[u8], prefix: &'a [u8]) -> &'a [u8] {
    if path.starts_with(b"/") || path.contains_str("//") {
        b""
    } else {
        prefix
    }
}

/// The value of a certificate or file setting: `value`, or else the file
/// name part of `url` (empty when the URL has no '/').
fn file_value<'a>(url: &'a [u8], value: &'a [u8]) -> &'a [u8] {
    if !value.is_empty() {
        return value;
    }
    match url.rfind_byte(b'/') {
        Some(i) => &url[i + 1..],
        None => b"",
    }
}

/// `phone_user_get_primary_line`: the line object named by the phone's
/// first line slot.
pub fn primary_line<'a>(reg: &'a Registry, phone: &Phone) -> Option<&'a Line> {
    let name = phone.lines.first().map_or(&b""[..], |l| l.name.as_slice());
    if name.is_empty() {
        return None;
    }
    reg.lines.get(name)
}

/// `phone_user_has_queue`.
fn has_queue(reg: &Registry, phone: &Phone) -> bool {
    phone.applications.iter().any(|a| {
        matches!(
            reg.applications.get(a).and_then(|a| a.kind.as_ref()),
            Some(AppKind::Queue(_))
        )
    })
}

/// `phone_user_get_application_settings`: the first of the phone's
/// applications of the given type (`AppKind::type_name`), logging every
/// application name that does not exist on the way.
pub fn application_settings<'a>(
    reg: &'a Registry,
    phone: &Phone,
    type_name: &str,
) -> Option<&'a Application> {
    for name in &phone.applications {
        match reg.applications.get(name) {
            None => dpma_log!("Failed to find application '{}'", name),
            Some(app) => {
                if app
                    .kind
                    .as_ref()
                    .is_some_and(|k| k.type_name() == type_name)
                {
                    return Some(app);
                }
            }
        }
    }
    None
}

/// The text of an optional string of the configuration ("" when absent).
fn text(v: &Option<String>) -> &[u8] {
    v.as_deref().unwrap_or("").as_bytes()
}

/// The stock value of setting `id` (`dpma_proto::config::stock`) in
/// `config`.
pub(super) fn stock_value(config: &pb::Config, id: &str) -> Option<String> {
    let s = stock::find(id)?;
    s.to_stock(&config.get_path(s.path).ok()??).ok()
}

/// Is the setting at `path` in one of `locked`, or under one?
fn is_locked<'a>(mut locked: impl Iterator<Item = &'a pb::LockedPath>, path: &str) -> bool {
    locked.any(|l| pb::path_covers(&l.path, path))
}

/// The settings of the document that the devices' schema has, from the
/// phone's configuration (`build_proto::build`).
struct Settings<'a> {
    phone: &'a pb::PhoneConfig,
    server_uuid: &'a [u8],
}

impl<'a> Settings<'a> {
    fn base(&self) -> &'a pb::Config {
        &self.phone.config
    }

    /// The stock value of `id` in the base configuration.
    fn get(&self, id: &str) -> Option<String> {
        stock_value(self.base(), id)
    }

    /// The stock value of `id` on a network: the network's, or else the
    /// base configuration's.
    fn on(&self, profile: &pb::NetworkProfile, id: &str) -> Option<String> {
        stock_value(&profile.config, id).or_else(|| self.get(id))
    }

    fn locked(&self, profile: Option<&pb::NetworkProfile>, id: &str) -> bool {
        let path = stock::find(id).map_or(id, |s| s.path);
        let network = profile.into_iter().flat_map(|n| n.locked.iter());
        is_locked(self.phone.locked.iter().chain(network), path)
    }

    /// Is the setting at `path` of the base configuration locked?
    fn locked_path(&self, path: &str) -> bool {
        is_locked(self.phone.locked.iter(), path)
    }
}

/// `<setting id="id" value="value" />`, frozen when `locked`, on
/// `network` when given.
fn setting(o: &mut Out, id: &str, value: &str, locked: bool, network: Option<&str>) {
    let freeze = if locked { " conflict=\"freeze\"" } else { "" };
    let network = network.map_or(Vec::new(), |n| bformat!(" network_id=\"{}\"", val(n)));
    ap!(
        o,
        "<setting id=\"{}\" value=\"{}\"{}{} />\n",
        id,
        val(value),
        freeze,
        network
    );
}

/// A setting of the phone's preferences, which the phone's user may change
/// unless it is locked.
fn preference(o: &mut Out, id: &str, value: &str, locked: bool) {
    ap!(
        o,
        "<setting id=\"{}\" value=\"{}\" conflict=\"{}\" />\n",
        id,
        val(value),
        if locked { "freeze" } else { "replace" }
    );
}

/// The `<account .../>` element of the phone's applications.
fn app_account(o: &mut Out, server_uuid: &[u8], account_id: &[u8], phone: &Phone, net: &Network) {
    ap!(o, "<account ");
    if !server_uuid.is_empty() {
        ap!(o, "server_uuid=\"{}\" ", val(server_uuid));
    }
    ap!(o, "account_id=\"{}\" ", esc(account_id));
    ap!(o, "username=\"{}\" ", esc(&phone.name));
    ap!(o, "password=\"{}\" ", esc(&phone.pin));
    ap!(
        o,
        "appserver=\"dasp://{}/json\" apiformat=\"json\" />\n",
        val(&net.registration_address)
    );
}

/// The phone's networks that exist, in the phone's order.
fn networks<'a>(reg: &'a Registry, phone: &'a Phone) -> impl Iterator<Item = &'a Network> + 'a {
    phone.networks.iter().filter_map(|n| reg.networks.get(n))
}

/// `parking_lot_extension` and the parking transfer type.
fn parking_settings(o: &mut Out, s: &Settings) {
    let Some(exten) = s.get("parking_lot_extension") else {
        return;
    };
    ap!(
        o,
        "<setting id=\"parking_lot_extension\" value=\"{}\" />\n",
        val(exten)
    );
    if let Some(blind) = s.get("parking_lot_enable_blind_transfer") {
        ap!(
            o,
            "<setting id=\"parking_lot_enable_blind_transfer\" value=\"{}\" />\n",
            blind
        );
    }
}

/// `<host_primary>` or `<host_alternate>`.
fn host(o: &mut Out, element: &str, h: &pb::Host) {
    ap!(o, "<{} server=\"{}\" ", element, esc(text(&h.server)));
    let port = h.port.map_or(Vec::new(), |p| p.to_string().into_bytes());
    ap!(o, "port=\"{}\" ", esc(&port));
    let transport = match h.transport.and_then(|t| t.as_known()) {
        Some(pb::Transport::TRANSPORT_TCP) => "tcp",
        Some(pb::Transport::TRANSPORT_TLS) => "tls",
        _ => "udp",
    };
    ap!(o, "transport=\"{}\" ", transport);
    if let Some(e) = super::build_proto::media_encryption_name(h.media_encryption) {
        ap!(o, "media_encryption=\"{}\" ", e);
    }
    if let Some(v) = h.reregister_seconds {
        ap!(o, "reregister=\"{}\" ", v);
    }
    if let Some(v) = h.retry_seconds {
        ap!(o, "retry=\"{}\" ", v);
    }
    if let Some(v) = h.retries {
        ap!(o, "num_retries=\"{}\" ", v);
    }
    ap!(o, "/>\n");
}

/// The outbound proxy attributes of a line account.
fn outbound_proxy(o: &mut Out, a: &pb::Account) {
    let Some(proxy) = &a.outbound_proxy else {
        return;
    };
    ap!(o, "outbound_proxy=\"{}\"\n", esc(proxy.as_bytes()));
    ap!(o, "outbound_port=\"{}\"\n", a.outbound_port.unwrap_or(5060));
}

/// `add_internal_line_account`: account `a` of `line`.
fn add_internal_line_account(
    o: &mut Out,
    s: &Settings,
    phone: &Phone,
    line: &Line,
    a: &pb::Account,
    net: &Network,
    index: i32,
) {
    ap!(o, "<account \n");
    if !s.server_uuid.is_empty() {
        ap!(o, "server_uuid=\"{}\" ", val(s.server_uuid));
    }
    ap!(o, "network_id=\"{}\"\n", val(&net.name));
    ap!(o, "index=\"{}\"\n", index);
    match a.visual_voicemail {
        Some(true) => ap!(o, "visual_voicemail=\"1\"\n"),
        Some(false) => {
            ap!(o, "visual_voicemail=\"0\"\n");
            ap!(o, "voicemail=\"{}\"\n", val(text(&a.voicemail)));
        }
        None => {}
    }
    ap!(o, "account_id=\"{}\"\n", esc(text(&a.account_id)));
    ap!(o, "username=\"{}\"\n", esc(text(&a.username)));
    ap!(o, "password=\"{}\"\n", esc(text(&a.password)));
    ap!(o, "passcode=\"{}\"\n", esc(text(&a.passcode)));
    ap!(o, "caller_id=\"{}\"\n", esc(text(&a.caller_id)));
    ap!(o, "number=\"{}\"\n", esc(text(&a.number)));
    ap!(o, "server=\"{}\"\n", esc(text(&a.primary.server)));
    ap!(o, "dial_plan=\"{}\"\n", esc(text(&a.dial_plan)));
    ap!(o, "display=\"{}\"\n", esc(text(&a.display)));
    ap!(o, "first_name=\"{}\"\n", esc(&line.first_name));
    ap!(o, "last_name=\"{}\"\n", esc(&line.last_name));
    ap!(o, "title=\"{}\"\n", esc(&line.title));
    ap!(o, "status=\"{}\"\n", "1");
    ap!(o, "type=\"{}\"\n", "sip");
    ap!(o, "type_display=\"{}\"\n", "SIP Extension");
    ap!(o, "location=\"{}\"\n", esc(&line.location));
    ap!(o, "authname=\"{}\"\n", esc(text(&a.authname)));
    ap!(o, "line_label=\"{}\"\n", esc(text(&a.line_label)));
    ap!(
        o,
        "subscription_extension=\"{}\"\n",
        esc(text(&a.subscription_extension))
    );
    outbound_proxy(o, a);
    ap!(o, "plar_number=\"{}\"\n", esc(text(&a.plar_number)));
    ap!(o, "register=\"{}\"", i32::from(a.register.unwrap_or(true)));
    ap!(o, ">\n");
    host(o, "host_primary", &a.primary);
    if a.alternate.is_set() {
        host(o, "host_alternate", &a.alternate);
    }
    parking_settings(o, s);
    ap!(
        o,
        "<permission id=\"use_voicemail\" value=\"{}\" />\n",
        i32::from(!line.mailbox.is_empty())
    );
    ap!(
        o,
        "<permission id=\"send_to_voicemail\" value=\"{}\" />\n",
        i32::from(phone.send_to_vm)
    );
    ap!(
        o,
        "<permission id=\"record_own_calls\" value=\"{}\" />\n",
        i32::from(phone.record_own_calls)
    );
    ap!(o, "</account>\n");
}

/// `add_external_line_account`: account `a` of `line`.
fn add_external_line_account(o: &mut Out, line: &Line, a: &pb::Account, net: &Network, index: i32) {
    ap!(o, "<account \n");
    ap!(o, "network_id=\"{}\"\n", val(&net.name));
    ap!(o, "index=\"{}\"\n", index);
    ap!(o, "visual_voicemail=\"0\"\n");
    ap!(o, "voicemail=\"{}\"\n", val(text(&a.voicemail)));
    ap!(o, "username=\"{}\"\n", esc(text(&a.username)));
    ap!(o, "authname=\"{}\"\n", esc(text(&a.authname)));
    ap!(o, "caller_id=\"{}\"\n", esc(text(&a.caller_id)));
    ap!(o, "line_label=\"{}\"\n", esc(text(&a.line_label)));
    ap!(o, "password=\"{}\"\n", esc(text(&a.password)));
    ap!(o, "passcode=\"{}\"\n", esc(text(&a.passcode)));
    ap!(o, "number=\"{}\"\n", esc(text(&a.number)));
    ap!(o, "dial_plan=\"{}\"\n", esc(text(&a.dial_plan)));
    ap!(o, "display=\"{}\"\n", esc(text(&a.display)));
    ap!(o, "first_name=\"{}\"\n", esc(&line.first_name));
    ap!(o, "last_name=\"{}\"\n", esc(&line.last_name));
    ap!(o, "title=\"{}\"\n", esc(&line.title));
    ap!(o, "status=\"{}\"\n", "1");
    ap!(o, "type=\"{}\"\n", "sip | external");
    ap!(o, "type_display=\"{}\"\n", "SIP Extension");
    ap!(o, "location=\"{}\"\n", esc(&line.location));
    outbound_proxy(o, a);
    ap!(o, "register=\"{}\" ", i32::from(a.register.unwrap_or(true)));
    ap!(o, "plar_number=\"{}\"\n", esc(text(&a.plar_number)));
    ap!(o, ">\n");
    host(o, "host_primary", &a.primary);
    if a.alternate.is_set() {
        host(o, "host_alternate", &a.alternate);
    }
    ap!(o, "<setting id=\"parking_lot_extension\" value=\"\" />\n");
    ap!(o, "</account>\n");
}

/// `add_firmware_settings` (with `add_option_firmware_settings` and the
/// firmware package fallback).
fn add_firmware_settings(o: &mut Out, reg: &Registry, phone: &Phone, nets: &[Net]) {
    for net_name in &phone.networks {
        if !reg.networks.contains(net_name) {
            dpma_log!("Failed to find network '{}'", net_name);
        }
    }
    for (net, profile) in nets {
        if phone.firmware.is_empty() {
            crate::firmware::no_option_settings(&mut |s| o.ap(s), &net.file_url_prefix, &net.name);
            continue;
        }
        for fw_name in &phone.firmware {
            if !reg.firmware.contains(fw_name) {
                dpma_log!(
                    "Could not find firmware profile '{}' for phone '{}'",
                    fw_name,
                    phone.name
                );
            }
        }
        for (element, public) in [("firmware", false), ("public_firmware", true)] {
            ap!(o, "<{}s>\n", element);
            for fw in &profile.config.firmwares.items {
                if fw.public.unwrap_or(false) != public {
                    continue;
                }
                let checksum = fw
                    .checksum
                    .as_ref()
                    .map_or(Vec::new(), |c| bformat!(" checksum=\"{}\"", val(c)));
                ap!(
                    o,
                    "<{} model=\"{}\" version=\"{}\" url=\"{}\" network_id=\"{}\"{} />\n",
                    element,
                    val(text(&fw.model)),
                    val(text(&fw.version)),
                    val(text(&fw.url)),
                    val(&net.name),
                    checksum
                );
            }
            ap!(o, "</{}s>\n", element);
        }
    }
}

/// A network of the phone with its profile in the phone's configuration.
type Net<'a> = (&'a Network, &'a pb::NetworkProfile);

/// A file setting of the configuration (`display.wallpaper`): a file of
/// the file directory (`file://`) once, otherwise each network's URL.
fn image(
    o: &mut Out,
    s: &Settings,
    nets: &[Net],
    id: &str,
    path: &str,
    resource: impl Fn(&pb::Config) -> Option<&str>,
) {
    let mut any = false;
    for (net, profile) in nets {
        let Some(url) = resource(&profile.config) else {
            continue;
        };
        any = true;
        if url.starts_with("file://") {
            ap!(
                o,
                "<setting id=\"{}\" value=\"user\" url=\"{}\" path=\"{}\" conflict=\"freeze\" />\n",
                id,
                val(url),
                path
            );
            return;
        }
        ap!(
            o,
            "<setting id=\"{}\" value=\"user\" url=\"{}\" path=\"{}\" conflict=\"freeze\" network_id=\"{}\" />\n",
            id,
            val(url),
            path,
            val(&net.name)
        );
    }
    if !any {
        if let Some(url) = resource(s.base()) {
            ap!(
                o,
                "<setting id=\"{}\" value=\"user\" url=\"{}\" path=\"{}\" conflict=\"freeze\" />\n",
                id,
                val(url),
                path
            );
        }
    }
}

/// Does `dir/name` exist (and can it be opened)?
fn file_exists(dir: &[u8], name: &[u8]) -> bool {
    std::fs::File::open(crate::util::path(&crate::util::truncate(
        &bformat!("{}/{}", dir, name),
        0x1000,
    )))
    .is_ok()
}

/// A user image setting (`logo_file`): served from the file directory when
/// the file is there, otherwise from every network's file URL prefix.
fn user_image(
    o: &mut Out,
    reg: &Registry,
    phone: &Phone,
    dir: &[u8],
    id: &str,
    file: &[u8],
    path: &str,
) {
    if file_exists(dir, file) {
        ap!(
            o,
            "<setting id=\"{}\" value=\"user\" url=\"file://{}\" path=\"{}\" conflict=\"freeze\" />\n",
            id,
            val(file),
            path
        );
        return;
    }
    for net in networks(reg, phone) {
        ap!(
            o,
            "<setting id=\"{}\" value=\"user\" url=\"{}{}\" path=\"{}\" conflict=\"freeze\" network_id=\"{}\" />\n",
            id,
            val(url_prefix(file, &net.file_url_prefix)),
            val(file),
            path,
            val(&net.name)
        );
    }
}

/// `phone_user_build_config`.  What the devices' schema has comes from
/// the phone's configuration (`build_proto::build`); the rest, which only
/// the stock firmware reads, from the phone's options.  Returns the
/// internal lines whose CustomPresence state must be initialized, which
/// the official DPMA does while adding their accounts.
fn build_config(
    reg: &Registry,
    phone: &Phone,
    out: &mut Vec<u8>,
    dir: &[u8],
    model: &[u8],
    migration: Migration<'_>,
) -> Vec<Vec<u8>> {
    let p = phone;
    let general = crate::config::get();
    let uuid = general.server_uuid.as_slice();
    let built = super::build_proto::build(reg, p, dir, model);
    let s = Settings {
        phone: &built,
        server_uuid: uuid,
    };
    let nets: Vec<Net> = networks(reg, p).zip(&built.networks).collect();
    out.clear();
    let mut o = Out {
        s: out,
        cap: INITIAL_BUF,
    };
    let has_queue = has_queue(reg, p);
    let primary = primary_line(reg, p);
    // What only the stock firmware reads follows `lock_preferences`.
    let conflict = if p.lock_preferences {
        "freeze"
    } else {
        "replace"
    };
    let slot0 = p.lines.first().map_or(&b""[..], |l| l.name.as_slice());
    let base_setting = |o: &mut Out, id: &str| {
        if let Some(v) = s.get(id) {
            setting(o, id, &v, s.locked(None, id), None);
        }
    };
    let base_preference = |o: &mut Out, id: &str| {
        if let Some(v) = s.get(id) {
            preference(o, id, &v, s.locked(None, id));
        }
    };

    // Softkeys.
    ap!(o, "<config>\n");
    ap!(o, "<keymap>\n");
    ap!(o, "<state id=\"idle\" conflict=\"freeze\">\n");
    ap!(o, "<softkeys>\n");
    let mut key = 0;
    if p.show_call_log {
        ap!(o, "<key id=\"{}\" action=\"missed_or_call_log\" />\n", 0);
        key = 1;
    }
    ap!(
        o,
        "<key id=\"{}\" action=\"show_application\" label1=\"_CONTACTS\">\n",
        key
    );
    ap!(o, "<arg>contacts</arg>\n");
    ap!(o, "</key>\n");
    ap!(
        o,
        "<key id=\"{}\" action=\"show_application\" label1=\"_STATUS\">\n",
        key + 1
    );
    ap!(o, "<arg>status</arg>\n");
    ap!(o, "</key>\n");
    ap!(o, "<key id=\"{}\" action=\"info\" />\n", key + 2);
    key += 3;
    if p.show_call_parking {
        ap!(
            o,
            "<key id=\"{}\" action=\"show_application\" label1=\"_PARKED_CALLS\">\n",
            key
        );
        ap!(o, "<arg>parking</arg>\n");
        ap!(o, "</key>\n");
        key += 1;
    }
    if has_queue {
        ap!(
            o,
            "<key id=\"{}\" action=\"show_application\" label1=\"_QUEUES\">\n",
            key
        );
        ap!(o, "<arg>queues</arg>\n");
        ap!(o, "</key>\n");
        key += 1;
    }
    for name in &p.applications {
        let Some(app) = reg.applications.get(name) else {
            dpma_log!("Failed to find application '{}'", name);
            continue;
        };
        if let Some(AppKind::Custom(c)) = &app.kind {
            if c.idlescreen_softkey {
                ap!(
                    o,
                    "<key id=\"{}\" action=\"show_application\" label1=\"{}\">\n",
                    key,
                    val(&c.name)
                );
                key += 1;
                ap!(o, "<arg>{}</arg>\n", val(&c.name));
                ap!(o, "</key>\n");
            }
        }
    }
    if p.can_forward_calls {
        ap!(
            o,
            "<key id=\"{}\" action=\"forward_calls\" label1=\"_FORWARD\" />\n",
            key
        );
        key += 1;
    }
    ap!(o, "<key id=\"{}\" action=\"menu\" />\n", key);
    ap!(o, "</softkeys>\n");
    ap!(o, "</state>\n");

    ap!(o, "<state id=\"incoming\" conflict=\"freeze\">\n");
    ap!(o, "<softkeys>\n");
    ap!(o, "<key id=\"0\" action=\"accept_call\" />\n");
    ap!(o, "<key id=\"1\" action=\"reject_call\" />\n");
    ap!(o, "<key id=\"2\" action=\"transfer_call\" />\n");
    if p.send_to_vm {
        ap!(o, "<key id=\"3\" action=\"send_to_vmail\" />\n");
    } else {
        ap!(o, "<key id=\"3\" action=\"none\" />\n");
    }
    ap!(o, "</softkeys>\n");
    ap!(o, "</state>\n");

    ap!(o, "<state id=\"dialing\" conflict=\"freeze\">\n");
    ap!(o, "<softkeys>\n");
    ap!(o, "<key id=\"0\" action=\"make_call\" />\n");
    ap!(
        o,
        "<key id=\"1\" action=\"show_application\" label1=\"_CONTACTS\">\n"
    );
    ap!(o, "<arg>contacts</arg>\n");
    ap!(o, "</key>\n");
    ap!(o, "<key id=\"2\" action=\"backspace\" />\n");
    ap!(o, "<key id=\"3\" action=\"cancel_call\" />\n");
    ap!(o, "</softkeys>\n");
    ap!(o, "</state>\n");

    let record = |o: &mut Out| {
        if p.record_own_calls {
            ap!(o, "<key id=\"2\" action=\"record_call\" />\n");
        } else {
            ap!(o, "<key id=\"2\" action=\"none\" />\n");
        }
    };
    ap!(o, "<state id=\"connected\" conflict=\"freeze\">\n");
    ap!(o, "<softkeys>\n");
    ap!(o, "<key id=\"0\" action=\"conference\" />\n");
    if s.get("parking_lot_extension").is_some() {
        ap!(o, "<key id=\"1\" action=\"park_call\" />\n");
    } else {
        ap!(o, "<key id=\"1\" action=\"none\" />\n");
    }
    record(&mut o);
    ap!(o, "<key id=\"3\" action=\"end_call\" />\n");
    ap!(o, "</softkeys>\n");
    ap!(o, "</state>\n");

    ap!(
        o,
        "<state id=\"connected/conference\" conflict=\"freeze\">\n"
    );
    ap!(o, "<softkeys>\n");
    ap!(o, "<key id=\"0\" action=\"none\" />\n");
    ap!(o, "<key id=\"1\" action=\"split_conference\" />\n");
    record(&mut o);
    ap!(o, "<key id=\"3\" action=\"end_call\" />\n");
    ap!(o, "</softkeys>\n");
    ap!(o, "</state>\n");
    ap!(o, "</keymap>\n");

    // Networks.
    ap!(o, "<networks>\n");
    for (net, _) in &nets {
        ap!(
            o,
            "<network id=\"{}\" display_name=\"{}\" cidr=\"{}\" />\n",
            val(&net.name),
            val(&net.alias),
            val(&net.cidr)
        );
    }
    ap!(o, "</networks>\n");

    // Application screen and phone menu.
    ap!(o, "<appconfig id=\"appscreen\">\n");
    if primary.is_some_and(|l| !l.mailbox.is_empty()) {
        ap!(o, "<application id=\"voicemail\"/>\n");
    }
    if p.show_call_parking {
        ap!(o, "<application id=\"parking\"/>\n");
    }
    ap!(o, "<application id=\"status\"/>\n");
    ap!(o, "<application id=\"contacts\"/>\n");
    if has_queue {
        ap!(o, "<application id=\"queues\"/>\n");
    }
    if p.can_forward_calls {
        ap!(o, "<application id=\"forward_calls\"/>\n");
    }
    if p.show_call_log {
        ap!(o, "<application id=\"call_log\"/>\n");
    }
    if p.logout_enabled {
        ap!(o, "<application id=\"LogOut\"/>\n");
    }
    ap!(o, "<auto_start />\n");
    ap!(o, "</appconfig>\n");
    if !p.show_call_parking {
        ap!(o, "<appconfig id=\"parking\">\n");
        ap!(o, "<disabled />\n");
        ap!(o, "</appconfig>\n");
    }
    if p.logout_enabled {
        ap!(o, "<appconfig id=\"LogOut\">\n");
        ap!(o, "<auto_start />\n");
        ap!(o, "</appconfig>\n");
    }
    ap!(o, "<appconfig id=\"phonemenu\">\n");
    ap!(o, "<auto_start/>\n");
    ap!(o, "<hide_options id=\"admin\">\n");
    ap!(o, "<option id=\"sipLines\"/>\n");
    ap!(o, "</hide_options>\n");
    if p.lock_preferences {
        ap!(o, "<hide_options id=\"preferences\">\n");
        ap!(o, "<option id=\"display\"/>\n");
        ap!(o, "<option id=\"sound\"/>\n");
        ap!(o, "<option id=\"answering\"/>\n");
        ap!(o, "<option id=\"localization\"/>\n");
        ap!(o, "<option id=\"network_select\"/>\n");
        ap!(o, "</hide_options>\n");
    }
    ap!(o, "</appconfig>\n");

    // General settings.
    base_setting(&mut o, "transport_tls_allowed");
    ap!(o, "<setting id=\"server_environment\" value=\"DPMA\" />\n");
    base_setting(&mut o, "enable_check_sync");
    if p.default_fontsize != 0 {
        ap!(
            o,
            "<setting id=\"default_fontsize\" value=\"{}\" />\n",
            p.default_fontsize as u32
        );
    }
    for id in [
        "enable_blf_on_unused_line_keys",
        "blf_page_return_timeout",
        "time_zone",
        "time_source",
        "ntp_resync",
        "contacts_max_subscriptions",
    ] {
        base_setting(&mut o, id);
    }

    // Contacts application and per-network settings.
    for (net, profile) in &nets {
        let on = |id: &str| s.on(profile, id);
        let network_setting = |o: &mut Out, id: &str, value: &str| {
            setting(o, id, value, s.locked(Some(profile), id), Some(&profile.id));
        };
        ap!(o, "<appconfig id=\"contacts\">\n");
        app_account(&mut o, uuid, slot0, p, net);
        ap!(o, "<auto_start/>\n");
        ap!(o, "<settings \n");
        ap!(
            o,
            "use_local_storage=\"{}\" \n",
            i32::from(p.use_local_storage)
        );
        ap!(o, "can_transfer_vm=\"{}\" \n", i32::from(p.send_to_vm));
        if let Some(v) = on("name_format") {
            ap!(o, "name_format=\"{}\" \n", val(v));
        }
        ap!(o, "/>\n");
        ap!(o, "</appconfig>\n");
        if let Some(url) = &profile.config.provisioning.server_url {
            ap!(
                o,
                "<setting id=\"config_server_url\" value=\"{}\" network_id=\"{}\" />\n",
                val(url),
                val(&net.name)
            );
        }
        if let Some(v) = on("ntp_server") {
            network_setting(&mut o, "ntp_server", &v);
        }
        let logging = on("enable_logging");
        network_setting(&mut o, "enable_logging", logging.as_deref().unwrap_or("0"));
        for id in [
            "log_server",
            "log_port",
            "log_level",
            "network_vlan_discovery_mode",
            "network_vlan_id",
            "rtp_qos",
            "sip_qos",
            "sip_dscp",
            "rtp_dscp",
            "pc_vlan_id",
            "pc_qos",
            "udp_ka_interval",
        ] {
            if let Some(v) = on(id) {
                network_setting(&mut o, id, &v);
            }
        }
    }

    // Phone settings.
    let web_ui = s.get("web_ui_enabled");
    setting(
        &mut o,
        "web_ui_enabled",
        web_ui.as_deref().unwrap_or("0"),
        s.locked(None, "web_ui_enabled"),
        None,
    );
    base_setting(&mut o, "login_password");
    opendeskphone_settings(&mut o, &s);
    base_setting(&mut o, "accept_local_calls");
    base_setting(&mut o, "name_format");
    // A migration document carries its payload in `lan_port_mode`, which
    // the stock config daemon executes as root without validation, and
    // empties `pc_port_mode`: with a `down` value, the stock daemon takes
    // a different code path that never runs `lan_port_mode`.  Both are
    // frozen: the stock merge takes the phone's own files (`ui-config.xml`,
    // which has the setting once it was saved on the phone) after the
    // server's document, and a later value replaces any that is not frozen.
    if let Some(payload) = migration {
        ap!(
            o,
            "<setting id=\"lan_port_mode\" value=\"{}\" conflict=\"freeze\" />\n",
            val(payload)
        );
        ap!(
            o,
            "<setting id=\"pc_port_mode\" value=\"\" conflict=\"freeze\" />\n"
        );
    } else {
        base_setting(&mut o, "lan_port_mode");
        base_setting(&mut o, "pc_port_mode");
    }
    for id in [
        "brightness",
        "contrast",
        "backlight_dim_level",
        "backlight_timeout",
    ] {
        base_preference(&mut o, id);
    }
    let dim = s.get("dim_backlight");
    preference(
        &mut o,
        "dim_backlight",
        dim.as_deref().unwrap_or("0"),
        s.locked(None, "dim_backlight"),
    );
    ap!(
        o,
        "<setting id=\"display_mc_notification\" value=\"{}\" conflict=\"{}\" />\n",
        i32::from(p.display_mc_notification),
        conflict
    );
    if !p.idle_company_text.is_empty() {
        ap!(
            o,
            "<setting id=\"idle_company_text\" value=\"{}\" />\n",
            val(&p.idle_company_text)
        );
    }
    if p.small_clock {
        ap!(
            o,
            "<setting id=\"small_clock\" value=\"{}\" conflict=\"{}\" />\n",
            1,
            conflict
        );
    }
    ap!(
        o,
        "<setting id=\"handshake_timeout\" value=\"{}\" />\n",
        p.handshake_timeout
    );
    let insecure = s.get("allow_insecure_ssl");
    setting(
        &mut o,
        "allow_insecure_ssl",
        insecure.as_deref().unwrap_or("0"),
        s.locked(None, "allow_insecure_ssl"),
        None,
    );
    // Deviation: without a locale the setting is left out.  The official
    // DPMA writes it with an empty value; the stock firmware's boot
    // configuration finds no locale named "" and throws (it logs
    // "Initializing bootconfig language: fetched-config.xml does not
    // exist").  Without the setting a phone uses its own locale (en_US
    // unless one was chosen on the phone).
    for id in [
        "locale",
        "ringer_volume",
        "speaker_volume",
        "handset_volume",
        "headset_volume",
    ] {
        base_preference(&mut o, id);
    }
    if p.handset_sidetone_db != 0 {
        let v = if p.handset_sidetone_db == -1 {
            -25
        } else {
            p.handset_sidetone_db
        };
        ap!(
            o,
            "<setting id=\"handset_sidetone_db\" value=\"{}\" />\n",
            v
        );
    }
    if p.headset_sidetone_db != 0 {
        let v = if p.headset_sidetone_db == -1 {
            -15
        } else {
            p.headset_sidetone_db
        };
        ap!(
            o,
            "<setting id=\"headset_sidetone_db\" value=\"{}\" />\n",
            v
        );
    }
    ap!(
        o,
        "<setting id=\"reset_call_volume\" value=\"{}\" conflict=\"{}\" />\n",
        i32::from(p.reset_call_volume),
        conflict
    );
    ap!(
        o,
        "<setting id=\"headset_answer\" value=\"{}\" conflict=\"{}\" />\n",
        i32::from(p.headset_answer),
        conflict
    );
    ap!(
        o,
        "<setting id=\"ring_headset_only\" value=\"{}\" conflict=\"{}\" />\n",
        i32::from(p.ring_headset_only),
        conflict
    );
    let waiting = s.get("call_waiting_tone");
    preference(
        &mut o,
        "call_waiting_tone",
        waiting.as_deref().unwrap_or("1"),
        s.locked(None, "call_waiting_tone"),
    );
    base_setting(&mut o, "ehs");
    ap!(
        o,
        "<setting id=\"expansion_enable\" value=\"{}\" type=\"EXP100\" page_indicators=\"{}\"/>\n",
        s.get("expansion_enable").as_deref().unwrap_or("0"),
        i32::from(p.expansion_page_indicators_enabled)
    );
    let passthrough = s.get("8021x_passthrough");
    setting(
        &mut o,
        "8021x_passthrough",
        passthrough.as_deref().unwrap_or(""),
        s.locked(None, "8021x_passthrough"),
        None,
    );
    ap!(
        o,
        "<setting id=\"8021x_method\" value=\"{}\" />\n",
        val(&p.dot1x_method)
    );
    let eapol = s.get("8021x_eapol_on_disconnect");
    setting(
        &mut o,
        "8021x_eapol_on_disconnect",
        eapol.as_deref().unwrap_or("0"),
        s.locked(None, "8021x_eapol_on_disconnect"),
        None,
    );
    ap!(
        o,
        "<setting id=\"8021x_identity\" value=\"{}\" />\n",
        val(&p.dot1x_identity)
    );
    ap!(
        o,
        "<setting id=\"8021x_anonymous_identity\" value=\"{}\" />\n",
        val(&p.dot1x_anonymous_identity)
    );
    ap!(
        o,
        "<setting id=\"8021x_password\" value=\"{}\" />\n",
        val(&p.dot1x_password)
    );
    ap!(
        o,
        "<setting id=\"8021x_client_cert\" url=\"{}\" value=\"{}\" />\n",
        val(&p.dot1x_client_cert_url),
        val(file_value(
            &p.dot1x_client_cert_url,
            &p.dot1x_client_cert_value
        ))
    );
    ap!(
        o,
        "<setting id=\"8021x_root_cert\" url=\"{}\" value=\"{}\" />\n",
        val(&p.dot1x_root_cert_url),
        val(file_value(&p.dot1x_root_cert_url, &p.dot1x_root_cert_value))
    );
    if !p.dot1x_debug.is_empty() {
        ap!(
            o,
            "<setting id=\"8021x_debug\" value=\"{}\" />\n",
            val(&p.dot1x_debug)
        );
    }
    ap!(
        o,
        "<setting id=\"network_default_enable_openvpn\" value=\"{}\" />\n",
        p.openvpn_enable
    );
    ap!(
        o,
        "<setting id=\"openvpn_config_file\" url=\"{}\" value=\"{}\" />\n",
        val(&p.openvpn_config_file_url),
        val(file_value(
            &p.openvpn_config_file_url,
            &p.openvpn_config_file_value
        ))
    );
    ap!(
        o,
        "<setting id=\"openvpn_root_cert\" url=\"{}\" value=\"{}\" />\n",
        val(&p.openvpn_root_cert_url),
        val(file_value(
            &p.openvpn_root_cert_url,
            &p.openvpn_root_cert_value
        ))
    );
    ap!(
        o,
        "<setting id=\"openvpn_client_cert\" url=\"{}\" value=\"{}\" />\n",
        val(&p.openvpn_client_cert_url),
        val(file_value(
            &p.openvpn_client_cert_url,
            &p.openvpn_client_cert_value
        ))
    );
    ap!(
        o,
        "<setting id=\"openvpn_client_key\" url=\"{}\" value=\"{}\" />\n",
        val(&p.openvpn_client_key_url),
        val(file_value(
            &p.openvpn_client_key_url,
            &p.openvpn_client_key_value
        ))
    );
    if !p.openvpn_logging.is_empty() {
        ap!(
            o,
            "<setting id=\"openvpn_logging\" value=\"{}\" />\n",
            val(&p.openvpn_logging)
        );
    }

    // Status (and queues) applications, per network.
    for (net, _) in &nets {
        ap!(
            o,
            "<appconfig id=\"status\" network_id=\"{}\">\n",
            val(&net.name)
        );
        if p.send486_custom {
            for state in 0..7 {
                if p.send486_mask & (1 << state) != 0 {
                    ap!(
                        o,
                        "<send_dnd status=\"{}\" />",
                        dpma_ast::presence::state2str(state)
                    );
                }
            }
        } else {
            ap!(o, "<send_dnd status=\"dnd\" />");
            ap!(o, "<send_dnd status=\"xa\" />");
        }
        app_account(&mut o, uuid, slot0, p, net);
        ap!(o, "<auto_start />\n");
        ap!(o, "<full_application />\n");
        ap!(o, "</appconfig>\n");
        if has_queue {
            ap!(
                o,
                "<appconfig id=\"queues\" network_id=\"{}\">\n",
                val(&net.name)
            );
            app_account(&mut o, uuid, slot0, p, net);
            ap!(o, "<auto_start />\n");
            ap!(o, "</appconfig>\n");
        }
    }

    // Custom applications.
    for name in &p.applications {
        let Some(app) = reg.applications.get(name) else {
            dpma_log!("Failed to find application '{}'", name);
            continue;
        };
        let Some(AppKind::Custom(c)) = &app.kind else {
            continue;
        };
        for (net, _) in &nets {
            if c.filename.is_empty() || net.file_url_prefix.is_empty() {
                continue;
            }
            ap!(
                o,
                "<appconfig id=\"{}\" network_id=\"{}\">\n",
                val(&c.name),
                val(&net.name)
            );
            ap!(
                o,
                "<url url=\"{}{}\" ",
                val(url_prefix(&c.filename, &net.file_url_prefix)),
                val(&c.filename)
            );
            if !c.md5.is_empty() {
                ap!(o, "md5=\"{}\" ", val(&c.md5));
            }
            ap!(o, "/>\n");
            app_account(&mut o, uuid, slot0, p, net);
            if c.autostart {
                ap!(o, "<auto_start/>\n");
            }
            if !c.settings.is_empty() {
                ap!(o, "<settings \n");
                for (k, v) in &c.settings {
                    ap!(o, "{}=\"{}\" \n", k, val(v));
                }
                ap!(o, "/>\n");
            }
            ap!(o, "</appconfig>\n");
        }
    }

    // Contacts: a file of the file directory once, else each network's
    // URL, list by list.
    let count = nets
        .iter()
        .map(|(_, n)| lists(&n.config).len())
        .max()
        .unwrap_or(0);
    let mut shared = Vec::new();
    for i in 0..count {
        for (net, profile) in &nets {
            let Some(list) = lists(&profile.config).get(i) else {
                continue;
            };
            let url = text(&list.url);
            let id = text(&list.id);
            if url.starts_with(b"file://") {
                if !shared.contains(&id) {
                    shared.push(id);
                    ap!(o, "<contacts url=\"{}\" id=\"{}\" />\n", val(url), val(id));
                }
                continue;
            }
            ap!(
                o,
                "<contacts id=\"{}\" url=\"{}\" network_id=\"{}\" />\n",
                val(id),
                val(url),
                val(&net.name)
            );
        }
    }
    for list in lists(s.base()) {
        ap!(
            o,
            "<contacts url=\"{}\" id=\"{}\" />\n",
            val(text(&list.url)),
            val(text(&list.id))
        );
    }
    if count == 0 && lists(s.base()).is_empty() {
        ap!(o, "<contacts url=\"file://{}\" id=\"{}\" />\n", "null", 0);
    }
    ap!(
        o,
        "<setting id=\"default_blf_contact_group\" value=\"{}\" />\n",
        "Internal Extensions"
    );
    base_setting(&mut o, "blf_contact_group");
    parking_settings(&mut o, &s);

    // Ringtones and alerts.
    let ringtones = &s.base().ringtones;
    let active_ringtone = s.get("active_ringtone").unwrap_or_else(|| "Digium".into());
    ap!(o, "<ringtones>\n");
    ap!(o, "<tones>\n");
    let tone = |o: &mut Out, t: &pb::Tone, network: Option<&str>| {
        let network = network.map_or(Vec::new(), |n| bformat!(" network_id=\"{}\"", val(n)));
        ap!(
            o,
            "<tone id=\"{}\" display=\"{}\" url=\"{}\" type=\"user\"{} />\n",
            val(text(&t.file.id)),
            val(text(&t.display)),
            val(text(&t.file.url)),
            network
        );
    };
    let count = nets
        .iter()
        .map(|(_, n)| tones(&n.config).len())
        .max()
        .unwrap_or(0);
    for i in 0..count {
        for (net, profile) in &nets {
            if let Some(t) = tones(&profile.config).get(i) {
                tone(&mut o, t, Some(&String::from_utf8_lossy(&net.name)));
            }
        }
    }
    for t in tones(s.base()) {
        tone(&mut o, t, None);
    }
    ap!(o, "</tones>\n");
    ap!(o, "<alerts>\n");
    for a in &ringtones.alerts.items {
        ap!(
            o,
            "<alert alert_info=\"{}\" ringtone_id=\"{}\" ring_type=\"{}\" />\n",
            val(text(&a.alert_info)),
            val(text(&a.ringtone)),
            super::build_proto::ring_type_name(a.ring_type).unwrap_or("")
        );
    }
    ap!(o, "</alerts>\n");
    ap!(o, "</ringtones>\n");
    ap!(
        o,
        "<setting id=\"active_ringtone\" value=\"{}\" />\n",
        val(active_ringtone)
    );

    // Multicast pages.
    let listeners = &s.base().paging.listeners.items;
    if !listeners.is_empty() {
        ap!(o, "<multicastpage>\n");
    }
    for l in listeners {
        let interrupt = match l.interrupt_calls.and_then(|v| v.as_known()) {
            Some(pb::PageInterrupt::PAGE_INTERRUPT_NO) => "0",
            Some(pb::PageInterrupt::PAGE_INTERRUPT_HOLD) => "1",
            Some(pb::PageInterrupt::PAGE_INTERRUPT_DROP) => "2",
            _ => "",
        };
        let number = |v: Option<u32>| v.map_or(String::new(), |n| n.to_string());
        ap!(
            o,
            "<listener id=\"{}\" name=\"{}\" addr=\"{}\" port=\"{}\" priority=\"{}\" interrupt_calls=\"{}\" />\n",
            val(text(&l.id)),
            val(text(&l.name)),
            val(text(&l.address)),
            number(l.port),
            number(l.priority),
            interrupt
        );
    }
    if !listeners.is_empty() {
        ap!(o, "</multicastpage>\n");
    }

    // Codecs.
    let codecs = &s.base().codecs.items;
    for (i, codec) in codecs.iter().enumerate() {
        if i == 0 {
            ap!(o, "<codecs>\n");
        }
        let name = text(&codec.name);
        if codec.enabled != Some(true) {
            ap!(o, "<codec id=\"{}\" enabled=\"{}\"/>\n", val(name), 0);
            continue;
        }
        // The stock attributes of the codec besides its packetization.
        let extra = CODECS
            .iter()
            .find(|(n, _)| n.as_bytes() == name)
            .and_then(|(_, attrs)| attrs.split_once("\" "))
            .map_or(String::new(), |(_, rest)| format!(" {rest}"));
        let number = |v: Option<u32>| v.unwrap_or(0);
        ap!(
            o,
            "<codec id=\"{}\" enabled=\"{}\" priority=\"{}\" jitter_min=\"{}\" jitter_max=\"{}\" jitter_target=\"{}\" packetization=\"{}\"{}/>\n",
            val(name),
            1,
            255usize.saturating_sub(i),
            number(codec.jitter_min_ms),
            number(codec.jitter_max_ms),
            number(codec.jitter_target_ms),
            codec.packetization_ms.unwrap_or(20),
            extra
        );
    }
    if !codecs.is_empty() {
        ap!(o, "</codecs>\n");
    }

    // A phone being migrated is offered no firmware, because a stock
    // phone cannot install the Open Desk Phone image and would only
    // refuse it.
    if migration.is_none() {
        add_firmware_settings(&mut o, reg, p, &nets);
    }

    // Logo for the requesting phone's model, and wallpaper.
    if let Some((_, file)) = p.logos.iter().find(|(m, _)| m.eq_ignore_ascii_case(model)) {
        if !file.is_empty() {
            user_image(&mut o, reg, p, dir, "logo_file", file, "/user_image.png");
        }
    }
    image(
        &mut o,
        &s,
        &nets,
        "wallpaper_file",
        "/user_wallpaper.png",
        |c| c.display.wallpaper.url.as_deref(),
    );
    image(
        &mut o,
        &s,
        &nets,
        "opendeskphone_palette_file",
        "/wallpaper_palette.txtpb",
        |c| c.display.palette.url.as_deref(),
    );

    // Parking and voicemail applications of the primary line.
    if let Some(line) = primary.filter(|l| !l.external) {
        for (net, _) in &nets {
            if p.show_call_parking {
                ap!(
                    o,
                    "<appconfig id=\"parking\" network_id=\"{}\">\n",
                    val(&net.name)
                );
                app_account(&mut o, uuid, &line.name, p, net);
                ap!(o, "<auto_start />\n");
                ap!(o, "</appconfig>\n");
            }
            if !line.mailbox.is_empty() {
                let require_password = matches!(
                    application_settings(reg, p, "Voicemail").and_then(|a| a.kind.as_ref()),
                    Some(AppKind::Voicemail(vm)) if vm.require_password
                );
                if line.voicemail_uri.is_empty() {
                    ap!(
                        o,
                        "<appconfig id=\"voicemail\" network_id=\"{}\">\n",
                        val(&net.name)
                    );
                    app_account(&mut o, uuid, &line.name, p, net);
                    if require_password {
                        ap!(o, "<settings require_password=\"1\"/>\n");
                    }
                    ap!(o, "</appconfig>\n");
                }
            }
        }
        ap!(o, "<events>");
        ap!(
            o,
            "<event id=\"digium.incomingCall.voicemail\" action=\"app\" />"
        );
        if p.show_call_parking {
            ap!(
                o,
                "<event id=\"digium.parkingLot.parked\" action=\"app\" />"
            );
        }
        ap!(o, "</events>\n");
    }

    // Line accounts.
    let mut presence_lines = Vec::new();
    ap!(o, "<accounts>\n");
    let mut index = 0;
    for slot in p.lines.iter().take(MAX_LINES) {
        if slot.name.is_empty() {
            continue;
        }
        let Some(line) = reg.lines.get(&slot.name) else {
            continue;
        };
        for (net, profile) in &nets {
            let items = &profile.config.accounts.items;
            let Some(a) = items.iter().find(|a| a.index == Some(index as u32 + 1)) else {
                continue;
            };
            if slot.external {
                add_external_line_account(&mut o, line, a, net, index);
            } else {
                if !presence_lines.contains(&line.name) {
                    presence_lines.push(line.name.clone());
                }
                add_internal_line_account(&mut o, &s, p, line, a, net, index);
            }
        }
        index += 1;
    }
    ap!(o, "</accounts>\n");

    // Smart BLF.
    ap!(o, "<smart_blf>\n");
    for (net, _) in &nets {
        if !p.blf_items.is_empty() && !net.file_url_prefix.is_empty() {
            ap!(
                o,
                "<blf_items url=\"{}{}\" network_id=\"{}\"/>\n",
                val(url_prefix(&p.blf_items, &net.file_url_prefix)),
                val(&p.blf_items),
                val(&net.name)
            );
        }
    }
    ap!(o, "</smart_blf>\n");
    opendeskphone_elements(&mut o, &s);
    ap!(o, "</config>\n");

    insert_display_rules(&p.contacts_display_rules, &mut o, dir);
    presence_lines
}

/// The `opendeskphone_*` settings, for Open Desk Phone 3.2.0 and earlier,
/// which read this document rather than the protobuf configuration.  Only
/// the settings the configuration has, so that the document of a phone
/// without them is what the official DPMA builds.  Stock firmware ignores
/// them.
fn opendeskphone_settings(o: &mut Out, s: &Settings) {
    let base = s.base();
    let mut odp = |id: &str, value: &str, locked: bool| setting(o, id, value, locked, None);
    for (id, path) in [
        ("opendeskphone_ssh_enabled", "access.ssh_enabled"),
        (
            "opendeskphone_ignore_provisioned_firmware",
            "provisioning.ignore_firmware",
        ),
        ("opendeskphone_metrics_enabled", "access.metrics_enabled"),
        ("opendeskphone_serial_console", "access.serial_console"),
        ("opendeskphone_mcp_enabled", "access.mcp_enabled"),
    ] {
        if let Some(v) = base.get_path(path).ok().flatten() {
            let flag = if v == "true" { "1" } else { "0" };
            odp(id, flag, s.locked_path(path));
        }
    }
    if let Some(v) = &base.access.mcp_password {
        odp(
            "opendeskphone_mcp_password",
            v,
            s.locked_path("access.mcp_password"),
        );
    }
    let static_ip = &base.network.static_ipv4;
    if let (Some(false), Some(address), Some(len)) = (
        base.network.dhcp,
        &static_ip.address,
        static_ip.prefix_length,
    ) {
        let locked = s.locked_path("network.dhcp") || s.locked_path("network.static_ipv4");
        odp(
            "opendeskphone_static_address",
            &format!("{address}/{len}"),
            locked,
        );
        if let Some(gateway) = &static_ip.gateway {
            odp("opendeskphone_static_gateway", gateway, locked);
        }
        if !static_ip.dns.items.is_empty() {
            odp(
                "opendeskphone_static_dns",
                &static_ip.dns.items.join(","),
                locked,
            );
        }
    }
    let disabled: Vec<&str> = base
        .apps
        .items
        .iter()
        .filter(|a| a.disabled == Some(true))
        .filter_map(|a| a.id.as_deref())
        .collect();
    if !disabled.is_empty() {
        // One setting holds the list, so a lock on any of the apps
        // freezes it.
        let locked = disabled
            .iter()
            .any(|id| s.locked_path(&format!("apps.{}.disabled", pb::path_key(id))));
        odp("opendeskphone_disabled_apps", &disabled.join(","), locked);
    }
    let softkeys = idle_softkeys(&base.display.idle_softkeys);
    if !softkeys.is_empty() {
        odp(
            "opendeskphone_idle_softkeys",
            &softkeys.join(","),
            s.locked_path("display.idle_softkeys"),
        );
    }
    if let Some(v) = &base.display.theme {
        odp("opendeskphone_theme", v, s.locked_path("display.theme"));
    }
}

/// The `opendeskphone_idle_softkeys` names of `keys`.
fn idle_softkeys(keys: &pb::IdleSoftkeys) -> Vec<String> {
    use pb::__buffa::oneof::idle_softkey::Action;
    use pb::SoftkeyFunction as F;
    keys.items
        .iter()
        .filter_map(|key| {
            Some(match key.action.as_ref()? {
                Action::App(name) => format!("app:{name}"),
                Action::Function(f) => match f.as_known()? {
                    F::SOFTKEY_FUNCTION_CALL_LOG => "call_log",
                    F::SOFTKEY_FUNCTION_CONTACTS => "contacts",
                    F::SOFTKEY_FUNCTION_STATUS => "status",
                    F::SOFTKEY_FUNCTION_MENU => "menu",
                    F::SOFTKEY_FUNCTION_APPS => "apps",
                    F::SOFTKEY_FUNCTION_DND => "dnd",
                    F::SOFTKEY_FUNCTION_FORWARD => "forward",
                    F::SOFTKEY_FUNCTION_REDIAL => "redial",
                    F::SOFTKEY_FUNCTION_THEME => "theme",
                    F::SOFTKEY_FUNCTION_VOICEMAIL => "voicemail",
                    _ => return None,
                }
                .into(),
            })
        })
        .collect()
}

/// The SSH keys and Wi-Fi networks, for the firmware of
/// `opendeskphone_settings`.
fn opendeskphone_elements(o: &mut Out, s: &Settings) {
    let keys = &s.base().access.ssh_keys.items;
    if !keys.is_empty() {
        ap!(o, "<opendeskphone_ssh_authorized_keys>\n");
        for (i, key) in keys.iter().enumerate() {
            ap!(
                o,
                "<key id=\"{}\" value=\"{}\" />\n",
                i + 1,
                xmlutil::escape(text(&key.key), SSH_KEY_ESC_BUF)
            );
        }
        ap!(o, "</opendeskphone_ssh_authorized_keys>\n");
    }
    let wifi = &s.base().wifi.networks;
    if !wifi.is_empty() {
        ap!(o, "<opendeskphone_wifi_networks>\n");
        for (i, n) in wifi.iter().enumerate() {
            add_wifi_network(o, i + 1, n);
        }
        ap!(o, "</opendeskphone_wifi_networks>\n");
    }
}

/// The `<network>` element of an Open Desk Phone Wi-Fi network; `id`
/// counts from 1.
fn add_wifi_network(o: &mut Out, id: usize, n: &pb::WifiNetwork) {
    let escape = dpma_proto::xml::escape;
    let mut attrs = bformat!("id=\"{}\" ssid=\"{}\"", id, escape(text(&n.ssid)));
    match &n.passphrase {
        Some(p) => attrs.push_str(bformat!(
            " security=\"wpa2\" passphrase=\"{}\"",
            escape(p.as_bytes())
        )),
        None => attrs.push_str(" security=\"open\""),
    }
    if n.hidden == Some(true) {
        attrs.push_str(" hidden=\"1\"");
    }
    let s = &n.static_ipv4;
    if let (Some(address), Some(prefix)) = (&s.address, s.prefix_length) {
        attrs.push_str(format!(" address=\"{address}/{prefix}\""));
        if let Some(gateway) = &s.gateway {
            attrs.push_str(format!(" gateway=\"{gateway}\""));
        }
        if !s.dns.items.is_empty() {
            attrs.push_str(format!(" dns=\"{}\"", s.dns.items.join(",")));
        }
    }
    ap!(o, "<network {} />\n", attrs);
}

fn lists(c: &pb::Config) -> &[pb::Resource] {
    &c.contacts.lists.items
}

fn tones(c: &pb::Config) -> &[pb::Tone] {
    &c.ringtones.tones.items
}

/// `insert_display_rules`: merge the phone's `contacts_display_rules` file
/// into the first contacts application of the document.
///
/// The official DPMA parses the document with libxml2, adds the file's root
/// element to `//config/appconfig[@id='contacts']`, and replaces the text
/// with the formatted dump (`xmlDocDumpFormatMemory`, which also adds the
/// XML declaration and normalizes the markup).  It stores the dump with
/// `ast_str_set(&buf, len, "%s", dump)`; when the dump does not fit in the
/// buffer's current allocation, that caps the buffer at `len` bytes and the
/// last character (the final newline) is lost.  Reproduced.
fn insert_display_rules(rules: &[u8], o: &mut Out, dir: &[u8]) {
    if rules.is_empty() {
        return;
    }
    let Some(doc) = Doc::parse_memory(o.s) else {
        dpma_log!("Error Parsing phone user config, phone configuration may be invalid.");
        return;
    };
    let Some(contacts) = xmlutil::xml_find(&doc, "//config/appconfig[@id='contacts']") else {
        drop(doc);
        dpma_ast::dpma_debug!(
            3,
            "Contacts not found in phone config, display rules not added."
        );
        return;
    };
    let path = crate::util::truncate(&bformat!("{}/{}", dir, rules), 0x1000);
    xmlutil::xml_add_file(contacts, &path, None);
    let mut dump = doc.dump_format();
    if dump.len() >= o.cap {
        dump.pop();
        o.cap = dump.len() + 1;
    }
    *o.s = dump;
}

/// `phone_user_read_config`: append the file `dir/file` to `out`, the way
/// the official DPMA does (in 2047 byte reads, each cut at its first NUL).
pub fn read_config(out: &mut Vec<u8>, dir: &[u8], file: &[u8]) -> Result<(), ()> {
    use std::io::Read;
    let path = crate::util::truncate(&bformat!("{}/{}", dir, file), 0x1000);
    let mut f = match std::fs::File::open(crate::util::path(&path)) {
        Ok(f) => f,
        Err(_) => {
            dpma_log!("Failed to open file {}", path);
            return Err(());
        }
    };
    let mut bytes = Vec::new();
    let mut chunk = vec![0u8; 0x7ff];
    loop {
        // fread(buf, 1, 0x7ff, fp): fill the chunk unless the file ends.
        let mut n = 0;
        while n < chunk.len() {
            match f.read(&mut chunk[n..]) {
                Ok(0) | Err(_) => break,
                Ok(k) => n += k,
            }
        }
        if n == 0 {
            break;
        }
        let end = chunk[..n].iter().position(|&b| b == 0).unwrap_or(n);
        bytes.extend_from_slice(&chunk[..end]);
        if n < chunk.len() {
            break;
        }
    }
    out.extend_from_slice(&bytes);
    Ok(())
}

/// The migration payload (`opendeskphone_recovery::migrate::LAN_PORT_MODE`),
/// carried in `lan_port_mode` in the configuration document of a phone
/// being migrated.
type Migration<'a> = Option<&'a [u8]>;

/// `phone_user_get_config`: put the configuration document of phone `phone`
/// into `out` (replacing what is there, as the official DPMA's
/// `ast_str_set` does), or, when the phone has `config_file` set, append
/// that file from `file_dir`.  `file_dir` is the file directory
/// (`dpma_append_config_file_dir(buf, len, NULL, cfg)`, i.e., the
/// `file_directory` setting); `model` is the requesting phone's model from
/// its user agent (e.g., "D65"), which selects the `<model>_logo_file`.
/// Calls `users::presence::user_application_sync` first, as the official
/// DPMA does.  Err when the phone does not exist.
pub fn get_config(
    phone: &[u8],
    out: &mut Vec<u8>,
    file_dir: &[u8],
    model: &[u8],
) -> Result<(), ()> {
    get_config_for(phone, out, file_dir, model, None)
}

/// Like [`get_config`], but for a phone being migrated by
/// [`crate::d80_migrate`]: the document carries the migration payload in
/// `lan_port_mode` and offers no firmware, which a stock phone could only
/// refuse.  Everything else is the same as [`get_config`].
pub fn get_config_migration(
    phone: &[u8],
    out: &mut Vec<u8>,
    file_dir: &[u8],
    model: &[u8],
    payload: &[u8],
) -> Result<(), ()> {
    get_config_for(phone, out, file_dir, model, Some(payload))
}

fn get_config_for(
    phone: &[u8],
    out: &mut Vec<u8>,
    file_dir: &[u8],
    model: &[u8],
    migration: Migration<'_>,
) -> Result<(), ()> {
    super::presence::user_application_sync(phone);
    let presence_lines = {
        // The phone's lines are locked while they are read (the official
        // DPMA locks each line in add_internal_line_account and
        // add_external_line_account): the PJSIP helper updates lines with
        // their lock held.
        let _lines = crate::users::objects::lock_phone_lines(phone);
        let g = read();
        let reg = g.as_ref().ok_or(())?;
        let p = reg.phones.get(phone).ok_or(())?;
        if !p.config_file.is_empty() {
            let file = p.config_file.clone();
            drop(g);
            let _ = read_config(out, file_dir, &file);
            return Ok(());
        }
        build_config(reg, p, out, file_dir, model, migration)
    };
    // add_internal_line_account: give a line without a CustomPresence
    // state "available", so its hint works.
    for line in presence_lines {
        options::init_custom_presence(&line);
    }
    Ok(())
}

/// `phone_user_get_primary_line_name`: the name in the phone's first line
/// slot (empty when it has none).  None when the phone does not exist.
pub fn primary_line_name(phone: &[u8]) -> Option<Vec<u8>> {
    let g = read();
    let p = g.as_ref()?.phones.get(phone)?;
    Some(p.lines.first().map(|l| l.name.clone()).unwrap_or_default())
}

/// `phone_user_get_show_call_parking`: `show_call_parking` of the first
/// phone (in container order) that has `line` in any of its line slots
/// (an empty name matches a phone with a free slot); true when no phone
/// has it.
pub fn show_call_parking(line: &[u8]) -> bool {
    let g = read();
    let Some(reg) = g.as_ref() else { return true };
    let found = reg.phones.values().find(|p| {
        (0..MAX_LINES).any(|i| {
            p.lines
                .get(i)
                .map_or(&b""[..], |l| l.name.as_slice())
                .eq_ignore_ascii_case(line)
        })
    });
    found.is_none_or(|p| p.show_call_parking)
}

#[cfg(feature = "devtest")]
mod devtest {
    use dpma_ast::bformat;
    use dpma_ast::cli::{CliArgs, CliCommand, CliResult};

    /// `dpmadev config <phone> [model] [migrate]`: the document a
    /// ConfigRequest from a phone of `model` would receive (file
    /// directory from the current configuration); with `migrate`, the
    /// document sent to a stock-firmware phone while it is being migrated
    /// to Open Desk Phone.
    fn config(a: &CliArgs) -> CliResult {
        if a.argc() < 3 || a.argc() > 5 {
            return CliResult::ShowUsage;
        }
        let model = a.argv.get(3).map_or(&b""[..], |s| s.as_slice());
        let dir = crate::util::truncate(&crate::config::get().file_directory, 0x1000);
        let mut out = Vec::new();
        let result = match a.argv.get(4).map(|s| s.as_slice()) {
            Some(b"migrate") => super::get_config_migration(
                &a.argv[2],
                &mut out,
                &dir,
                model,
                opendeskphone_recovery::migrate::LAN_PORT_MODE.as_bytes(),
            ),
            _ => super::get_config(&a.argv[2], &mut out, &dir, model),
        };
        if result.is_err() {
            a.out(bformat!("No such phone '{}'\n", a.argv[2]));
            return CliResult::Failure;
        }
        a.out(&out);
        CliResult::Success
    }

    /// `dpmadev protoconfig <phone> [model]`: the Open Desk Phone
    /// configuration of a phone, in protobuf text format, without the
    /// satellite credentials.
    fn protoconfig(a: &CliArgs) -> CliResult {
        if a.argc() < 3 || a.argc() > 4 {
            return CliResult::ShowUsage;
        }
        let model = a.argv.get(3).map_or(&b""[..], |s| s.as_slice());
        let dir = crate::util::truncate(&crate::config::get().file_directory, 0x1000);
        let text = {
            let g = super::read();
            g.as_ref()
                .and_then(|reg| Some((reg, reg.phones.get(&a.argv[2])?)))
                .map(|(reg, p)| {
                    let mut phone = super::super::build_proto::build(reg, p, &dir, model);
                    let satellite = phone
                        .config
                        .as_option_mut()
                        .and_then(|c| c.provisioning.as_option_mut())
                        .and_then(|p| p.satellite.as_option_mut());
                    if let Some(s) = satellite {
                        // They hold a private key.
                        s.credentials = s.credentials.as_ref().map(|_| "<set>".into());
                    }
                    buffa::text::encode_to_string_pretty(&phone)
                })
        };
        let Some(text) = text else {
            a.out(bformat!("No such phone '{}'\n", a.argv[2]));
            return CliResult::Failure;
        };
        a.out(text);
        CliResult::Success
    }

    /// `dpmadev contacts`: the `file://default` contacts document.
    fn contacts(a: &CliArgs) -> CliResult {
        let mut out = Vec::new();
        crate::users::contacts::default_contacts_xml(&mut out);
        a.out(&out);
        CliResult::Success
    }

    /// `dpmadev userlist [config password]`: the UserlistResponse body, with
    /// the password check of `handle_request_userlist`.
    fn userlist(a: &CliArgs) -> CliResult {
        if a.argc() > 3 {
            return CliResult::ShowUsage;
        }
        let pass = a.argv.get(2).map_or(&b""[..], |s| s.as_slice());
        let general = crate::config::get();
        let filter = pass != general.globalpin
            && general.auth_flags & crate::config::auth::USERLIST_GLOBALPIN != 0;
        let mut out = Vec::new();
        match crate::users::userlist::build_userlist_json(&mut out, filter, pass) {
            Ok(n) => a.out(bformat!(
                "{} user(s), group pin filter {}\n{}\n",
                n,
                if filter { "on" } else { "off" },
                out
            )),
            Err(()) => a.out("Failed to build the user list\n"),
        }
        CliResult::Success
    }

    pub fn commands() -> Vec<CliCommand> {
        vec![
            CliCommand {
                command: "dpmadev config",
                summary: "Print a phone's configuration document",
                usage: "Usage: dpmadev config <phone> [model] [migrate]\n",
                exec: config,
                complete: None,
            },
            CliCommand {
                command: "dpmadev protoconfig",
                summary: "Print a phone's Open Desk Phone configuration in protobuf text format",
                usage: "Usage: dpmadev protoconfig <phone> [model]\n",
                exec: protoconfig,
                complete: None,
            },
            CliCommand {
                command: "dpmadev contacts",
                summary: "Print the default contacts document",
                usage: "Usage: dpmadev contacts\n",
                exec: contacts,
                complete: None,
            },
            CliCommand {
                command: "dpmadev userlist",
                summary: "Print the user list",
                usage: "Usage: dpmadev userlist [config password]\n",
                exec: userlist,
                complete: None,
            },
        ]
    }
}

/// Test hooks (feature "devtest").
#[cfg(feature = "devtest")]
pub fn devtest_commands() -> Vec<dpma_ast::cli::CliCommand> {
    devtest::commands()
}
