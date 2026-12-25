//! The objects of open_dpma.txtpb (`dpma_proto::config::server`) as the
//! registry's objects: what the options of res_digium_phone.conf set, set
//! from the typed fields.

use super::build_config::stock_value;
use super::build_proto::{media_encryption_name, ring_type_name};
use super::options::{self, UserCtx};
use super::*;
use crate::server_config::Overrides;
use crate::util::truncate;
use dpma_ast::log::LOG_ERROR;
use dpma_proto::config as pb;
use dpma_proto::config::server as srv;

fn bytes(v: &Option<String>) -> Option<Vec<u8>> {
    v.as_deref().map(|s| s.as_bytes().to_vec())
}

fn set(field: &mut Vec<u8>, v: &Option<String>) {
    if let Some(v) = bytes(v) {
        *field = v;
    }
}

fn set_name(field: &mut Vec<u8>, v: Option<&str>) {
    if let Some(v) = v {
        *field = v.into();
    }
}

fn set_flag(field: &mut bool, v: Option<bool>) {
    if let Some(v) = v {
        *field = v;
    }
}

fn set_number(field: &mut i32, v: Option<u32>) {
    if let Some(v) = v {
        *field = v as i32;
    }
}

fn port(v: Option<u32>) -> Option<Vec<u8>> {
    v.map(|p| p.to_string().into_bytes())
}

impl From<pb::Transport> for Transport {
    fn from(t: pb::Transport) -> Transport {
        match t {
            pb::Transport::TRANSPORT_UNSPECIFIED => Transport::Unset,
            pb::Transport::TRANSPORT_UDP => Transport::Udp,
            pb::Transport::TRANSPORT_TCP => Transport::Tcp,
            pb::Transport::TRANSPORT_TLS => Transport::Tls,
        }
    }
}

fn transport(field: &mut Transport, v: Option<buffa::EnumValue<pb::Transport>>) {
    if let Some(t) = v.and_then(|t| t.as_known()) {
        *field = t.into();
    }
}

/// The options of phone `p` and its checked `config` and `locked`
/// (`overrides`).  `external` says whether a line name is an external
/// line's.
pub(super) fn apply_phone(
    ctx: &mut UserCtx,
    phone: &mut Phone,
    p: &srv::Phone,
    overrides: &Arc<Overrides>,
    external: impl Fn(&str) -> bool,
) {
    let config = &overrides.config;
    if let Some(v) = &p.mac {
        options::set_mac(phone, v.as_bytes());
    }
    if let Some(v) = &p.pin {
        options::set_pin(phone, v.as_bytes());
    }
    set(&mut phone.group_pin, &p.group_pin);
    set(&mut phone.full_name, &p.full_name);
    for line in &p.line {
        options::add_line(ctx, phone, line.as_bytes(), external(line));
    }
    for (list, items, size) in [
        (&mut phone.networks, &p.network, 0x80),
        (&mut phone.firmware, &p.firmware, 0x80),
        (&mut phone.applications, &p.application, 0x80),
        (&mut phone.contacts, &p.contact, 0x400),
        (&mut phone.alerts, &p.alert, 0x80),
        (&mut phone.multicastpages, &p.multicastpage, 0x80),
    ] {
        list.extend(items.iter().map(|v| truncate(v.as_bytes(), size)));
    }
    // Ahead of the ringtones, so a built-in one does not replace it.
    set(&mut phone.active_ringtone, &config.audio.ringtone);
    for tone in &p.ringtone {
        options::add_ringtone(phone, tone.as_bytes());
    }
    // What the phone's apps and stock document take from the settings.
    if let Some(v) = stock_value(config, "name_format") {
        phone.name_format = v.into_bytes();
    }
    set(&mut phone.config_file, &p.config_file);
    set(&mut phone.wallpaper_file, &p.wallpaper_file);
    set(&mut phone.opendeskphone_palette_file, &p.palette_file);
    set(&mut phone.blf_items, &p.blf_items);
    set_flag(&mut phone.satellite, p.satellite);
    if let Some(v) = &p.app_data_tenant {
        if options::set_app_data_tenant(phone, v.as_bytes()).is_err() {
            dpma_ast::ast_log!(
                LOG_ERROR,
                "Invalid app_data_tenant for phone '{}' in {}: the phone has no app data",
                p.name,
                crate::server_config::TXTPB_FILE
            );
        }
    }
    set_flag(&mut phone.use_local_storage, p.use_local_storage);
    set_flag(&mut phone.send_to_vm, p.send_to_vm);
    set_flag(&mut phone.show_call_parking, p.show_call_parking);
    if let Some(s) = p.stock.as_option() {
        stock(phone, s);
    }
    phone.overrides = Some(overrides.clone());
}

fn stock(phone: &mut Phone, s: &srv::StockPhone) {
    set_flag(&mut phone.show_call_log, s.show_call_log);
    set_flag(&mut phone.can_forward_calls, s.can_forward_calls);
    set_flag(&mut phone.record_own_calls, s.record_own_calls);
    set_flag(&mut phone.logout_enabled, s.logout_enabled);
    set_flag(&mut phone.lock_preferences, s.lock_preferences);
    set_number(&mut phone.default_fontsize, s.default_fontsize);
    set_flag(
        &mut phone.display_mc_notification,
        s.display_mc_notification,
    );
    set(&mut phone.idle_company_text, &s.idle_company_text);
    set_flag(&mut phone.small_clock, s.small_clock);
    set_number(&mut phone.handshake_timeout, s.handshake_timeout);
    if let Some(v) = s.handset_sidetone_db {
        phone.handset_sidetone_db = v;
    }
    if let Some(v) = s.headset_sidetone_db {
        phone.headset_sidetone_db = v;
    }
    set_flag(&mut phone.reset_call_volume, s.reset_call_volume);
    set_flag(&mut phone.headset_answer, s.headset_answer);
    set_flag(&mut phone.ring_headset_only, s.ring_headset_only);
    set_flag(
        &mut phone.expansion_page_indicators_enabled,
        s.expansion_page_indicators_enabled,
    );
    set(&mut phone.contacts_display_rules, &s.contacts_display_rules);
    for logo in &s.logo {
        options::add_logo(phone, logo.model.as_bytes(), logo.file.as_bytes());
    }
    let d = &s.dot1x;
    for (field, v) in [
        (&mut phone.dot1x_method, &d.method),
        (&mut phone.dot1x_identity, &d.identity),
        (&mut phone.dot1x_anonymous_identity, &d.anonymous_identity),
        (&mut phone.dot1x_password, &d.password),
        (&mut phone.dot1x_client_cert_url, &d.client_cert_url),
        (&mut phone.dot1x_client_cert_value, &d.client_cert_value),
        (&mut phone.dot1x_root_cert_url, &d.root_cert_url),
        (&mut phone.dot1x_root_cert_value, &d.root_cert_value),
        (&mut phone.dot1x_debug, &d.debug),
    ] {
        set(field, v);
    }
    let v = &s.openvpn;
    if let Some(enable) = v.enable {
        phone.openvpn_enable = if enable { "1" } else { "0" }.into();
    }
    for (field, value) in [
        (&mut phone.openvpn_config_file_url, &v.config_file_url),
        (&mut phone.openvpn_config_file_value, &v.config_file_value),
        (&mut phone.openvpn_root_cert_url, &v.root_cert_url),
        (&mut phone.openvpn_root_cert_value, &v.root_cert_value),
        (&mut phone.openvpn_client_cert_url, &v.client_cert_url),
        (&mut phone.openvpn_client_cert_value, &v.client_cert_value),
        (&mut phone.openvpn_client_key_url, &v.client_key_url),
        (&mut phone.openvpn_client_key_value, &v.client_key_value),
        (&mut phone.openvpn_logging, &v.logging),
    ] {
        set(field, value);
    }
}

/// A server and port (the default port for a server without one).
fn server(address: &mut Vec<u8>, port_field: &mut Vec<u8>, h: &pb::Host) {
    if let Some(v) = bytes(&h.server) {
        *address = v;
        if port_field.is_empty() {
            *port_field = b"5060".to_vec();
        }
    }
    if let Some(v) = port(h.port) {
        *port_field = v;
    }
}

/// Line `l` of open_dpma.txtpb.
pub fn apply_line(line: &mut Line, l: &srv::Line) {
    line.delme = false;
    set(&mut line.secret, &l.secret);
    set(&mut line.callerid, &l.callerid);
    if let Some(v) = &l.mailbox {
        options::set_line_mailbox(line, v.as_bytes());
    }
    set(&mut line.exten, &l.exten);
    set(&mut line.context, &l.context);
    set(&mut line.subscribecontext, &l.subscribecontext);
    set(&mut line.first_name, &l.first_name);
    set(&mut line.last_name, &l.last_name);
    set(&mut line.title, &l.title);
    set(&mut line.line_label, &l.line_label);
    set(&mut line.location, &l.location);
    set(&mut line.digit_map, &l.digit_map);
    if let Some(v) = l.register {
        line.no_register = !v;
    }
    set(&mut line.userid, &l.userid);
    set(&mut line.authname, &l.authname);
    set(&mut line.voicemail_uri, &l.voicemail_uri);
    if let Some(v) = bytes(&l.outboundproxy_address) {
        line.outboundproxy_address = v;
        if line.outboundproxy_port.is_empty() {
            line.outboundproxy_port = b"5060".to_vec();
        }
    }
    if let Some(v) = port(l.outboundproxy_port) {
        line.outboundproxy_port = v;
    }
    set(&mut line.plar_number, &l.plar_number);
    set(&mut line.tech, &l.tech);
    set(&mut line.pjsip_auth, &l.pjsip_auth);

    let h = &l.primary;
    transport(&mut line.transport, h.transport);
    set_name(
        &mut line.media_encryption,
        media_encryption_name(h.media_encryption),
    );
    server(&mut line.server_address, &mut line.server_port, h);
    set_number(&mut line.reregistration_timeout, h.reregister_seconds);
    set_number(&mut line.registration_retry_interval, h.retry_seconds);
    set_number(&mut line.registration_max_retries, h.retries);
    let h = &l.alternate;
    transport(&mut line.secondary_server_transport, h.transport);
    set_name(
        &mut line.secondary_media_encryption,
        media_encryption_name(h.media_encryption),
    );
    server(
        &mut line.secondary_server_address,
        &mut line.secondary_server_port,
        h,
    );
}

/// Network `n` of open_dpma.txtpb.
pub(super) fn apply_network(net: &mut Network, n: &srv::Network, overrides: &Arc<Overrides>) {
    set(&mut net.alias, &n.alias);
    set(&mut net.cidr, &n.cidr);
    let r = &n.registration;
    set(&mut net.registration_address, &r.server);
    if let Some(v) = port(r.port) {
        net.registration_port = v;
    }
    transport(&mut net.transport, r.transport);
    let r = &n.alternate_registration;
    set(&mut net.alternate_registration_address, &r.server);
    if let Some(v) = port(r.port) {
        net.alternate_registration_port = v;
    }
    transport(&mut net.alternate_transport, r.transport);
    if let Some(v) = &n.file_url_prefix {
        net.file_url_prefix = options::with_slash(v.as_bytes());
    }
    if let Some(v) = &n.public_firmware_url_prefix {
        net.public_firmware_url_prefix = options::with_slash(v.as_bytes());
    }
    net.overrides = Some(overrides.clone());
}

/// The data of application `a`, and whether it passes the checks of
/// `options::app_post_setup`; `None` when it has no kind.
pub(super) fn application(a: &srv::Application) -> Option<(AppKind, bool)> {
    use srv::__buffa::oneof::application::Kind;
    let kind = match a.kind.as_ref()? {
        Kind::Queue(q) => {
            let mut app = options::queue_app();
            set(&mut app.queue, &q.queue);
            set(&mut app.membername, &q.membername);
            set(&mut app.location, &q.location);
            set_flag(&mut app.member, q.member);
            match q.permission.and_then(|p| p.as_known()) {
                Some(srv::QueuePermission::QUEUE_PERMISSION_OVERVIEW) => {
                    app.permission = QueuePermission::Overview
                }
                Some(srv::QueuePermission::QUEUE_PERMISSION_DETAILS) => {
                    app.permission = QueuePermission::Details
                }
                _ => {}
            }
            set(&mut app.login_exten, &q.login_exten);
            set(&mut app.logout_exten, &q.logout_exten);
            AppKind::Queue(app)
        }
        Kind::Status(s) => {
            let mut app = StatusApp::default();
            if let Some(v) = &s.status {
                let _ = options::set_status(&mut app, v.as_bytes());
            }
            app.substatuses = s.substatus.iter().map(|v| v.as_bytes().to_vec()).collect();
            if let Some(v) = s.send486 {
                app.send486 = if v { Send486::Yes } else { Send486::No };
            }
            AppKind::Status(app)
        }
        Kind::Parking(p) => AppKind::Parking(ParkingApp {
            parkinglots: p.parkinglot.iter().map(|v| v.as_bytes().to_vec()).collect(),
        }),
        Kind::Voicemail(v) => {
            let mut app = VoicemailApp::default();
            if let Some(t) = &v.translation {
                options::set_translation(&mut app, t.as_bytes());
            }
            set_flag(&mut app.require_password, v.require_password);
            AppKind::Voicemail(app)
        }
        Kind::Custom(c) => AppKind::Custom(CustomApp {
            name: bytes(&c.name).unwrap_or_default(),
            filename: bytes(&c.filename).unwrap_or_default(),
            md5: bytes(&c.md5sum).unwrap_or_default(),
            autostart: c.autostart.unwrap_or(false),
            idlescreen_softkey: c.idlescreen_softkey.unwrap_or(false),
            settings: c
                .setting
                .iter()
                .map(|s| {
                    (
                        bytes(&s.name).unwrap_or_default(),
                        bytes(&s.value).unwrap_or_default(),
                    )
                })
                .collect(),
        }),
    };
    let ok = options::app_post_setup(&kind, a.name.as_bytes()).is_ok();
    Some((kind, ok))
}

pub(super) fn firmware(f: &srv::Firmware) -> FirmwareOpt {
    let fw = &f.firmware;
    FirmwareOpt {
        name: f.name.as_bytes().to_vec(),
        model: bytes(&fw.model).unwrap_or_default().to_ascii_uppercase(),
        version: bytes(&fw.version).unwrap_or_default(),
        file: bytes(&fw.url).unwrap_or_default(),
        public_firmware: fw.public.unwrap_or(false),
        delme: false,
    }
}

pub(super) fn ringtone(r: &srv::Ringtone) -> Ringtone {
    Ringtone {
        name: r.name.as_bytes().to_vec(),
        alias: bytes(&r.tone.display).unwrap_or_default(),
        filename: bytes(&r.tone.file.url).unwrap_or_default(),
        delme: false,
    }
}

pub(super) fn alert(a: &srv::Alert) -> Alert {
    let al = &a.alert;
    Alert {
        name: a.name.as_bytes().to_vec(),
        alert_info: bytes(&al.alert_info).unwrap_or_default(),
        ring_type: ring_type_name(al.ring_type).unwrap_or("").into(),
        ringtone: bytes(&al.ringtone).unwrap_or_default(),
        delme: false,
    }
}

pub(super) fn page(p: &srv::MulticastPage) -> Page {
    let l = &p.listener;
    let interrupt = match l.interrupt_calls.and_then(|v| v.as_known()) {
        Some(pb::PageInterrupt::PAGE_INTERRUPT_HOLD) => "1",
        Some(pb::PageInterrupt::PAGE_INTERRUPT_DROP) => "2",
        _ => "0",
    };
    Page {
        name: p.name.as_bytes().to_vec(),
        alias: bytes(&l.name).unwrap_or_default(),
        address: bytes(&l.address).unwrap_or_default(),
        port: port(l.port).unwrap_or_default(),
        priority: port(l.priority).unwrap_or_default(),
        interrupt: interrupt.into(),
        delme: false,
    }
}
