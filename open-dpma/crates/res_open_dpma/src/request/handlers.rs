//! The request handlers.

use super::{error_response_json, error_response_xml, register_handler};
use crate::method::{self, MethodCall};
use crate::session::{Outgoing, Transaction};
use crate::users;
use dpma_ast::dpma_bytes::ByteSlice;
use dpma_ast::{astxml, bformat, dpma_debug, dpma_log, json};
use dpma_proto::config::{wire, ContactList};
use dpma_proto::errors;
use dpma_proto::message::md5_hex;
use std::io::Read;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Register the request handlers.
pub fn load() -> Result<(), ()> {
    use dpma_proto::types::*;
    let mut res = Ok(());
    let table: [(&'static str, Option<&'static str>, bool, super::Handler); 11] = [
        (ECHO, None, false, handle_echo),
        (
            HANDSHAKE,
            Some("HandshakeResponse"),
            false,
            crate::session::handshake::handle_handshake,
        ),
        (
            HTTP_REQUEST,
            Some("HTTPResponse"),
            true,
            handle_http_or_asterisk,
        ),
        (
            ASTERISK_REQUEST,
            Some("AsteriskResponse"),
            true,
            handle_http_or_asterisk,
        ),
        (
            USERLIST_REQUEST,
            Some("UserlistResponse"),
            true,
            handle_userlist,
        ),
        (TOKEN_REQUEST, Some("TokenResponse"), true, handle_token),
        (CONFIG_REQUEST, Some("ConfigResponse"), true, handle_config),
        (FILE_REQUEST, Some("FileResponse"), true, handle_file),
        (VERIFY_REQUEST, Some("VerifyResponse"), true, handle_verify),
        (PING_REQUEST, Some("PingResponse"), true, handle_ping),
        (
            APP_DATA_REQUEST,
            Some(dpma_proto::appdata::RESPONSE),
            true,
            handle_app_data,
        ),
    ];
    for (req, resp, session, h) in table {
        if register_handler(req, resp, session, h).is_err() {
            res = Err(());
        }
    }
    if res.is_err() {
        dpma_ast::ast_log!(
            dpma_ast::log::LOG_ERROR,
            "DPMA: Unable to load all phone request handlers"
        );
    }
    res
}

/// Answer an Echo directly (not through the session layer, so unencrypted
/// and in one message) with an EchoResponse carrying Error-ID 0, the
/// request's ID and origination network, and its body.
pub fn handle_echo(tx: Arc<Transaction>) -> i32 {
    use dpma_proto::headers as h;
    let var = |name: &str| tx.first_msg.as_ref().and_then(|m| m.get_var(name));
    let uri = var(h::RESPONSE_URI);
    let Some(mut m) = crate::transport::new_outgoing(uri.as_deref().unwrap_or(b"")) else {
        dpma_ast::ast_log!(dpma_ast::log::LOG_ERROR, "Unable to allocate msg");
        return 0;
    };
    m.set_exten(crate::transport::SEND_EXTEN);
    m.set_var(h::RESPONSE_TYPE, "EchoResponse");
    m.set_var(h::ERROR_ID, "0");
    if let Some(uri) = uri.filter(|u| !u.is_empty()) {
        let uri = dpma_proto::framing::response_uri(
            &uri,
            var(h::PJSIP_TRANSPORT).as_deref(),
            dpma_proto::framing::RESPONSE_URI_BUF,
        );
        m.set_var(h::RESPONSE_URI, &uri);
    }
    if let Some(id) = var(h::APPSERVER_ID).filter(|i| !i.is_empty()) {
        m.set_var(h::APPSERVER_ID, &id);
    }
    if let Some(net) = var(h::ORIGINATION_NETWORK).filter(|n| !n.is_empty()) {
        m.set_var(h::ORIGINATION_NETWORK, &net);
    }
    m.set_body(&tx.body);
    let _ = crate::transport::write_msg(m);
    0
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Run `f` on the transaction's reply (allocated by
/// `request::handle_incoming`), if it has one.
fn with_out(tx: &Transaction, f: impl FnOnce(&mut Outgoing)) {
    let mut g = tx.outgoing.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(o) = g.as_mut() {
        f(o);
    }
}

/// Set the reply's message error (`X-Digium-AppServer-Error-ID`, with
/// `<error msg="..." />` appended to the body when it is sent).
fn set_error(tx: &Transaction, code: i32) {
    with_out(tx, |o| o.error = code);
}

/// Append `data` to the reply's body.
fn append(tx: &Transaction, data: &[u8]) {
    with_out(tx, |o| o.append(data));
}

/// The id of the transaction's session (empty without one).
fn session_id(tx: &Transaction) -> Vec<u8> {
    tx.session
        .as_ref()
        .map(|s| s.id.clone())
        .unwrap_or_default()
}

/// The session's authentication flags, as the official DPMA's signed int
/// (the handlers reject negative flags as an invalid session).
fn session_auth_flags(tx: &Transaction) -> i32 {
    tx.session.as_ref().map_or(0, |s| s.auth_flags() as i32)
}

/// `dpma_config_password(dpma_config_get())`: the global pin as the
/// official DPMA's configuration object holds it (at most 255 bytes).
fn config_password() -> Vec<u8> {
    crate::util::truncate(&crate::config::get().globalpin, 0x100)
}

/// Size of the official DPMA's path buffers.
const PATH_BUF: usize = 0x1000;

/// `dpma_append_config_file_dir(buf, 0x1000, file, NULL)`: `file` inside
/// the file directory (`"%s/%s"`), or the directory itself when `file` is
/// empty.
fn config_file_dir(file: &[u8]) -> Vec<u8> {
    let dir = crate::util::truncate(&crate::config::get().file_directory, PATH_BUF);
    if file.is_empty() {
        dir
    } else {
        crate::util::truncate(&bformat!("{}/{}", dir, file), PATH_BUF)
    }
}

/// The transaction's body as the official DPMA's handlers see it: a C
/// string, so it ends at the first NUL.
fn body_cstr(tx: &Transaction) -> &[u8] {
    let b = &tx.body;
    &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]
}

/// `strstr` on bytes.
fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The C string starting at `pos` of `b` (up to the next NUL).
fn cstr_at(b: &[u8], pos: usize) -> &[u8] {
    let s = &b[pos.min(b.len())..];
    &s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]
}

/// `ast_skip_blanks` and `ast_trim_blanks` (bytes 1 to 32 are blanks).
fn strip_blanks(s: &[u8]) -> &[u8] {
    let start = s
        .iter()
        .position(|c| !(1..=0x20).contains(c))
        .unwrap_or(s.len());
    let s = &s[start..];
    let end = s.iter().rposition(|&c| c > 0x20).map_or(0, |i| i + 1);
    &s[..end]
}

// ---------------------------------------------------------------------------
// FileRequest
// ---------------------------------------------------------------------------

/// The body answering `file://null`.
const NULL_CONTACTS: &str = "<contacts group_name=\"null\" editable=\"0\" />\n";

/// Answer a FileRequest: the body names a file as `file://<name>` (up to
/// the end of the line).  `default` is the default contacts document (every
/// phone with a primary line), `null` an empty contacts list, and anything
/// else a file inside `file_directory`, sent as it is.  A body without
/// `file://` or a file that cannot be opened is answered with error -98
/// (File Not Found).
///
/// Deviation: a name with a `..` component is answered with the same
/// error as a missing file.  The official DPMA opens
/// `<file_directory>/<name>` whatever the name, so `..` reaches any file
/// the Asterisk process can read.  Every other name is served as the
/// official DPMA serves it: names in subdirectories, and absolute names,
/// which the join keeps inside `file_directory` (`file:///x.xml` reads
/// `<file_directory>//x.xml`).
pub fn handle_file(tx: Arc<Transaction>) -> i32 {
    file_reply(&tx);
    crate::session::send_and_destroy(&tx);
    0
}

fn file_reply(tx: &Transaction) {
    let body = body_cstr(tx);
    let Some(pos) = find_bytes(body, b"file://") else {
        set_error(tx, errors::msg::FILE_NOT_FOUND);
        return;
    };
    // strsep(&p, "\r\n")
    let rest = &body[pos + 7..];
    let name = &rest[..rest
        .iter()
        .position(|&c| c == b'\r' || c == b'\n')
        .unwrap_or(rest.len())];
    let format = config_format(tx);
    if name.eq_ignore_ascii_case(b"default") {
        match format {
            Some(format) => append_settings(
                tx,
                format,
                &wire::encode_contact_list(&crate::users::contacts::default_contacts_proto()),
            ),
            None => {
                let mut buf = Vec::with_capacity(0x400);
                crate::users::contacts::default_contacts_xml(&mut buf);
                append(tx, &buf);
            }
        }
        return;
    }
    if name.eq_ignore_ascii_case(b"null") {
        match format {
            Some(format) => append_settings(
                tx,
                format,
                &wire::encode_contact_list(&ContactList::default()),
            ),
            None => append(tx, NULL_CONTACTS.as_bytes()),
        }
        return;
    }
    if escapes_file_dir(name) {
        dpma_log!(
            "File request for '{}' outside the file directory refused",
            name
        );
        set_error(tx, errors::msg::FILE_NOT_FOUND);
        return;
    }
    let path = config_file_dir(name);
    if path.is_empty() {
        dpma_log!("File request with null filename");
        set_error(tx, errors::msg::FILE_NOT_FOUND);
        return;
    }
    let mut f = match std::fs::File::open(crate::util::path(&path)) {
        Ok(f) => f,
        Err(_) => {
            dpma_log!("Failed to open file {}", path);
            set_error(tx, errors::msg::FILE_NOT_FOUND);
            return;
        }
    };
    // fread in 2047-byte pieces until the end of the file or an error (a
    // directory opens but reads nothing); every byte is kept.
    let mut data = Vec::new();
    let mut chunk = [0u8; 0x7ff];
    loop {
        match f.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => data.extend_from_slice(&chunk[..n]),
        }
    }
    let contacts = format.and_then(|format| {
        Some((
            format,
            crate::users::contacts::contact_list_from_xml(&data)?,
        ))
    });
    match contacts {
        Some((format, list)) => append_settings(tx, format, &wire::encode_contact_list(&list)),
        None => append(tx, &data),
    }
}

/// Answer with `body`, settings in the format `format`, which the reply
/// names.
fn append_settings(tx: &Transaction, format: &'static str, body: &[u8]) {
    append(tx, body);
    with_out(tx, |o| o.config_format = format.as_bytes().to_vec());
}

/// The settings format of an Open Desk Phone device: the first of the
/// formats its request names that this module writes
/// (`dpma_proto::config::wire`).  `None` for a phone of the stock
/// firmware, which gets XML.
fn config_format(tx: &Transaction) -> Option<&'static str> {
    wire::choose(&tx.var(dpma_proto::headers::CONFIG_FORMAT)?)
}

/// True for a FileRequest name with a `..` component, the only kind that
/// can leave the file directory: the official DPMA joins every name to it
/// with a `/`, so an absolute name stays inside.
fn escapes_file_dir(name: &[u8]) -> bool {
    name.split(|&c| c == b'/').any(|c| c == b"..")
}

// ---------------------------------------------------------------------------
// ConfigRequest and VerifyRequest
// ---------------------------------------------------------------------------

/// The phone the transaction's `Config-Token` belongs to
/// (`users::runtime::find_by_token`).
fn phone_for_token(tx: &Transaction) -> Option<Vec<u8>> {
    users::runtime::find_by_token(
        &tx.config_token,
        &tx.mac,
        &session_id(tx),
        &tx.response_uri,
        &config_password(),
    )
    .phone
}

/// The configuration document of `phone` for the transaction's model, as
/// a ConfigResponse carries it.
fn config_document(tx: &Transaction, phone: &[u8]) -> Vec<u8> {
    // The official DPMA builds the document in an ast_str of 0x400
    // bytes; get_config reproduces that buffer's behavior.
    let mut buf = Vec::with_capacity(crate::users::build_config::INITIAL_BUF);
    let dir = config_file_dir(b"");
    let _ = crate::users::build_config::get_config(phone, &mut buf, &dir, &tx.model);
    buf
}

/// The configuration document for a phone being migrated by
/// [`crate::d80_migrate`]: the ordinary document with the migration
/// payload in `lan_port_mode` and no firmware offer.
fn migration_document(tx: &Transaction, phone: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(crate::users::build_config::INITIAL_BUF);
    let dir = config_file_dir(b"");
    let _ = crate::users::build_config::get_config_migration(
        phone,
        &mut buf,
        &dir,
        &tx.model,
        opendeskphone_recovery::migrate::LAN_PORT_MODE.as_bytes(),
    );
    buf
}

/// The configuration of `phone` for the transaction's device: settings in
/// the format its request names (see [`config_format`]), or else the stock
/// firmware's document.
fn configuration(tx: &Transaction, phone: &[u8]) -> (Vec<u8>, Option<&'static str>) {
    match config_format(tx) {
        Some(format) => {
            let dir = config_file_dir(b"");
            let config = crate::users::build_proto::get_phone_config(phone, &dir, &tx.model)
                .unwrap_or_default();
            (wire::encode_phone_config(&config), Some(format))
        }
        None => (config_document(tx, phone), None),
    }
}

/// State the digest of configuration `doc` in the reply's
/// `X-Digium-AppServer-MD5`, and its settings format, if any, in
/// `X-Digium-AppServer-Config-Format`.  No configuration, no digest: a
/// phone then downloads.
fn set_digest(tx: &Transaction, doc: &[u8], format: Option<&'static str>) {
    with_out(tx, |o| {
        if !doc.is_empty() {
            o.md5 = md5_hex(doc);
        }
        if let Some(format) = format {
            o.config_format = format.as_bytes().to_vec();
        }
    });
}

/// Answer with the configuration of the phone the `Config-Token` belongs
/// to (built for the model in the request's user agent); error -192
/// (Invalid Token) when the token does not match.  A successful answer
/// marks the session configured.
///
/// Deviation: the answer states the configuration's digest in
/// `X-Digium-AppServer-MD5` (see `handle_verify`).  The official DPMA
/// never sets the header.
///
/// Deviation: an Open Desk Phone device that names a settings format it
/// reads in `X-Digium-AppServer-Config-Format` gets its settings in that
/// format (`users::build_proto`), and the answer names the format.
///
/// Deviation (migration): when the firmware package contains an Open
/// Desk Phone image, a phone running stock firmware receives the
/// migration document; the server first uploads the migration file to
/// the phone (see [`crate::d80_migrate`]).
pub fn handle_config(tx: Arc<Transaction>) -> i32 {
    match phone_for_token(&tx) {
        None => set_error(&tx, errors::msg::INVALID_TOKEN),
        Some(phone) => {
            let migrating = config_format(&tx)
                .is_none()
                .then(|| crate::d80_migrate::plan(&tx))
                .flatten();
            let (doc, format) = match &migrating {
                Some(_) => (migration_document(&tx, &phone), None),
                None => configuration(&tx, &phone),
            };
            // The file must be on the phone before the document that
            // runs it arrives, so the upload (a POST to the phone's web
            // server) happens here, before the reply.
            if let Some(kit) = &migrating {
                match crate::d80_migrate::phone_ip(&tx) {
                    Some(ip) => crate::d80_migrate::stage(&tx.mac, ip, kit),
                    None => dpma_log!(
                        "Migration of {:#?}: the address of the phone is not known, so nothing is uploaded",
                        String::from_utf8_lossy(&tx.mac)
                    ),
                }
            }
            append(&tx, &doc);
            set_digest(&tx, &doc, format);
            tx.configured.store(true, Ordering::SeqCst);
        }
    }
    crate::session::send_and_destroy(&tx);
    0
}

/// Check the `Config-Token`; error -192 (Invalid Token) when it is missing
/// or does not match.  The session is marked configured whenever a token
/// was presented, even one that does not match (as in the official DPMA).
///
/// Deviation: an accepted token is answered with the digest of the phone's
/// configuration as a ConfigRequest would get it now (in the same format),
/// in `X-Digium-AppServer-MD5`.  A phone compares the value with the one it
/// kept from its last download (the header of that ConfigResponse, or
/// without one the MD5 of the document's bytes, which is the same value)
/// and downloads the configuration only when they differ.  The official
/// DPMA has the header in its messages (it sends it when it is set) but
/// never sets it, so a phone logs "md5sum_missing" and downloads its
/// configuration at every start.
pub fn handle_verify(tx: Arc<Transaction>) -> i32 {
    if tx.config_token.is_empty() {
        dpma_log!("Verify request with null token");
        set_error(&tx, errors::msg::INVALID_TOKEN);
        crate::session::send_and_destroy(&tx);
        return 0;
    }
    match phone_for_token(&tx) {
        None => set_error(&tx, errors::msg::INVALID_TOKEN),
        Some(phone) => {
            // Deviation (migration): a phone being migrated gets no
            // digest, so it always downloads its configuration: the
            // download is what uploads the migration file, and a phone
            // whose installation failed has the migration document
            // already.
            if config_format(&tx).is_some() || crate::d80_migrate::plan(&tx).is_none() {
                let (doc, format) = configuration(&tx, &phone);
                set_digest(&tx, &doc, format);
            }
        }
    }
    tx.configured.store(true, Ordering::SeqCst);
    crate::session::send_and_destroy(&tx);
    0
}

// ---------------------------------------------------------------------------
// TokenRequest
// ---------------------------------------------------------------------------

/// Size of the official DPMA's buffer for the phone name.
const NAME_BUF: usize = 0x80;

/// Issue a configuration token.
///
/// The phone is selected by `users::runtime::username_for_token` from the
/// `Username` (a primary line's name or extension, or a phone name) or,
/// without one, the MAC.  Then every check the session's authentication
/// flags require must pass:
///
/// - GLOBALPIN: the `ConfigPassword` is the global pin, or the phone's
///   `group_pin`;
/// - MAC: the request's MAC is the phone's `mac`;
/// - PIN: the `Password` is the phone's `pin`.
///
/// A failed GLOBALPIN check is answered with -198 (Invalid Config
/// Password), any other failure (no such phone, MAC or pin mismatch)
/// with -195 (User Not Found).  A failed GLOBALPIN or PIN check records an
/// auth incident ("invalid config pass", "invalid pin"); the official DPMA
/// records none for a token request, so that guessing a PIN leaves no
/// trace.  On success the token goes back in
/// `Config-Token`, the phone's last MAC, URI, and session are updated, and
/// the session is marked configured.
///
/// Deviation: while `config_auth` has an invalid value
/// (`General::invalid_config_auth`), every request is answered with -195
/// and records no auth incident, since the phone did nothing wrong.  A
/// session created in that time is checked with the flags of the
/// configuration in effect (`auth::USE_CURRENT`).
pub fn handle_token(tx: Arc<Transaction>) -> i32 {
    token_reply(&tx);
    crate::session::send_and_destroy(&tx);
    0
}

fn token_reply(tx: &Transaction) {
    use crate::config::auth;
    let flags = session_auth_flags(tx);
    if flags < 0 {
        set_error(tx, errors::msg::USER_NOT_FOUND);
        dpma_log!("Token request with invalid session id ");
        return;
    }
    let general = crate::config::get();
    if let Some(bad) = &general.invalid_config_auth {
        set_error(tx, errors::msg::USER_NOT_FOUND);
        dpma_log!(
            "Token request refused: config_auth at line {} of {} has the invalid value '{}'",
            bad.lineno,
            crate::server_config::file(),
            bad.value
        );
        return;
    }
    let flags = general.effective_auth_flags(flags as u32);
    if tx.mac.is_empty() && tx.username.is_empty() {
        set_error(tx, errors::msg::USER_NOT_FOUND);
        dpma_log!("The MAC and USERNAME headers are required in a token request. ");
        return;
    }
    let Some(name) = users::runtime::username_for_token(&tx.username, &tx.mac) else {
        set_error(tx, errors::msg::USER_NOT_FOUND);
        return;
    };
    let name = crate::util::truncate(&name, NAME_BUF);
    let global_pin = config_password();

    // The official DPMA runs these lookups in a tangle of branches; each
    // check is a pure lookup, so only their results matter: a configpass
    // failure wins over the others.
    let configpass_ok = flags & auth::GLOBALPIN == 0
        || (!global_pin.is_empty() && tx.config_password == global_pin)
        || users::runtime::find_w_grouppin(&name, &tx.config_password).is_some();
    let mac_ok = flags & auth::MAC == 0 || users::runtime::find_w_mac(&name, &tx.mac).is_some();
    let pin_ok =
        flags & auth::PIN == 0 || users::runtime::find_authenticated(&name, &tx.password).is_some();
    if !configpass_ok {
        set_error(tx, errors::msg::INVALID_CONFIG_PASSWORD);
        crate::auth::issue_alert(tx, "invalid config pass");
        return;
    }
    if !(mac_ok && pin_ok) {
        set_error(tx, errors::msg::USER_NOT_FOUND);
        if !pin_ok {
            crate::auth::issue_alert(tx, "invalid pin");
        }
        return;
    }
    match users::runtime::config_token_build(
        &name,
        &tx.mac,
        &session_id(tx),
        &tx.response_uri,
        &global_pin,
    ) {
        Some(token) => {
            with_out(tx, |o| o.config_token = token);
            tx.configured.store(true, Ordering::SeqCst);
        }
        None => set_error(tx, errors::msg::USER_NOT_FOUND),
    }
}

// ---------------------------------------------------------------------------
// UserlistRequest
// ---------------------------------------------------------------------------

/// Answer with the user list as JSON
/// (`users::userlist::build_userlist_json`).  With USERLIST_GLOBALPIN in
/// the session's flags and a `ConfigPassword` other than the global pin,
/// only the phones whose `group_pin` is that password are listed.  An empty
/// list is answered with -198 (Invalid Config Password) and records an auth
/// incident.  The session becomes unconfigured either way.
///
/// Deviation: while `userlist_auth` has an invalid value
/// (`General::invalid_userlist_auth`), every request is answered with -198
/// and records no auth incident.  A session created in that time is
/// checked with the flags of the configuration in effect
/// (`auth::USE_CURRENT`).
pub fn handle_userlist(tx: Arc<Transaction>) -> i32 {
    userlist_reply(&tx);
    crate::session::send_and_destroy(&tx);
    0
}

fn userlist_reply(tx: &Transaction) {
    let flags = session_auth_flags(tx);
    if flags < 0 {
        set_error(tx, errors::msg::USER_NOT_FOUND);
        dpma_log!("Userlist request with invalid session id ");
        return;
    }
    let general = crate::config::get();
    if let Some(bad) = &general.invalid_userlist_auth {
        set_error(tx, errors::msg::INVALID_CONFIG_PASSWORD);
        dpma_log!(
            "Userlist request refused: userlist_auth at line {} of {} has the invalid value '{}'",
            bad.lineno,
            crate::server_config::file(),
            bad.value
        );
        tx.unconfigured.store(true, Ordering::SeqCst);
        return;
    }
    let flags = general.effective_auth_flags(flags as u32);
    let differs = tx.config_password != config_password();
    let filter = differs && flags & crate::config::auth::USERLIST_GLOBALPIN != 0;
    let mut buf = Vec::with_capacity(0x400);
    match crate::users::userlist::build_userlist_json(&mut buf, filter, &tx.config_password) {
        Ok(n) if n >= 1 => append(tx, &buf),
        _ => {
            set_error(tx, errors::msg::INVALID_CONFIG_PASSWORD);
            crate::auth::issue_alert(tx, "invalid config pass");
            dpma_log!("Userlist request with invalid config password, or no users configured.");
        }
    }
    tx.unconfigured.store(true, Ordering::SeqCst);
}

// ---------------------------------------------------------------------------
// AsteriskRequest and HTTPRequest
// ---------------------------------------------------------------------------

/// The phone that `user:secret` authenticates (both parts stripped of
/// blanks; no colon means no secret): the phone named `user` with pin
/// `secret`, else the first phone with the line named `user` whose secret
/// is `secret`.
fn authenticate(credentials: &[u8]) -> Option<Vec<u8>> {
    let (user, secret) = match credentials.find_byte(b':') {
        Some(i) => (&credentials[..i], strip_blanks(&credentials[i + 1..])),
        // The official DPMA passes NULL, which matches only an empty pin or
        // secret (and crashes on a set one); "" does the same without the
        // crash.
        None => (credentials, &b""[..]),
    };
    if user.is_empty() {
        return None;
    }
    let user = strip_blanks(user);
    if let Some(phone) = users::runtime::find_authenticated(user, secret) {
        return Some(phone);
    }
    let line = users::runtime::line_find_authenticated(user, secret)?;
    users::runtime::phone_for_line(&line)
}

/// A request for a method that AMI registered: its reply waits for
/// `DPMAMessageResponse`.
struct Forwarded {
    method: Vec<u8>,
    /// The `Format` and `Parameters` of its `DPMAMessage` event; None: no
    /// event.
    event: Option<(&'static str, Vec<u8>)>,
}

/// The handler of both AsteriskRequest and HTTPRequest.
///
/// The body carries the credentials on a line
/// `X-Digium-AppServer-Digest-Auth=<user>:<secret>` and the request as
/// XML (`<request method="M"><parameters>...</parameters></request>`) or
/// JSON (`{"request": {"method": M, "parameters": ...}}`).  The method
/// runs for the authenticated phone (`authenticate`); a method that is
/// not built in but registered by AMI raises a `DPMAMessage` event and
/// the reply waits for `DPMAMessageResponse` (`ami::messages`).
///
/// The reply body is `HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\n\r\n`
/// followed, when there is one, by the method's response (or an XML or
/// JSON request error) and `\r\n\r\n`.
pub fn handle_http_or_asterisk(tx: Arc<Transaction>) -> i32 {
    append(&tx, crate::ami::messages::HTTP_PREAMBLE.as_bytes());
    // The official DPMA's response buffer (ast_str_create(0x400)).
    let mut buf = Vec::with_capacity(0x400);
    let forwarded = asterisk_request(&tx, &mut buf);
    if !buf.is_empty() {
        buf.extend_from_slice(b"\r\n\r\n");
        append(&tx, &buf);
    }
    match forwarded {
        Some(f) => forward_to_ami(&tx, f),
        None => crate::session::send_and_destroy(&tx),
    }
    0
}

/// Keep the reply until AMI answers, and raise the event
/// (`ami::messages::forward`).  When the reply cannot be kept, it is sent
/// at once with just the HTTP header.
fn forward_to_ami(tx: &Arc<Transaction>, f: Forwarded) {
    let event = f.event.as_ref().map(|(format, p)| (*format, p.as_slice()));
    if crate::ami::messages::forward(tx, &f.method, event).is_err() {
        crate::session::send_and_destroy(tx);
    }
}

/// Authenticate and run the request; the response (or error) goes to
/// `buf`.  Some when the request was forwarded to AMI.
fn asterisk_request(tx: &Arc<Transaction>, buf: &mut Vec<u8>) -> Option<Forwarded> {
    use dpma_proto::errors::request as rq;
    let mut body = body_cstr(tx).to_vec();
    let marker = dpma_proto::headers::DIGEST_AUTH_MARKER.as_bytes();
    let Some(auth) = find_bytes(&body, marker) else {
        dpma_log!("No auth credentials found in phone msg");
        error_response_json(buf, "", rq::PARSE, "missing authentication credentials");
        return None;
    };
    let (start, is_xml) = match find_bytes(&body, b"<request method") {
        Some(p) => (p, true),
        None => match find_bytes(&body, b"{\"request\":") {
            Some(p) => (p, false),
            None => {
                dpma_log!("No xml request body found in phone msg:");
                error_response_json(buf, "", rq::PARSE, "empty json body");
                return None;
            }
        },
    };

    // The credentials run to the end of their line, without trailing
    // blanks.  The official DPMA cuts the body in place to get them (a NUL
    // at the marker, at the line break, and over the trailing blanks), and
    // the request text then ends at the first of those cuts after it.
    body[auth] = 0;
    let cred_start = auth + marker.len();
    let mut cred_end = match body[cred_start..]
        .iter()
        .position(|&c| c == b'\r' || c == b'\n')
    {
        Some(i) => {
            body[cred_start + i] = 0;
            cred_start + i
        }
        None => body.len(),
    };
    while cred_end > cred_start && body[cred_end - 1] < 0x21 {
        cred_end -= 1;
        body[cred_end] = 0;
    }
    let credentials = body[cred_start..cred_end].to_vec();
    let Some(phone) = authenticate(&credentials) else {
        dpma_log!(
            "Authentication failed for user credentials: {}",
            credentials
        );
        error_response_json(
            buf,
            "",
            rq::AUTH_FAILED,
            &bformat!("authentication failed for {}", credentials),
        );
        return None;
    };
    let text = cstr_at(&body, start);
    if is_xml {
        xml_request(tx, &phone, text, buf)
    } else {
        json_request(tx, &phone, text, buf)
    }
}

/// Run an XML request for `phone`.
fn xml_request(
    tx: &Arc<Transaction>,
    phone: &[u8],
    text: &[u8],
    buf: &mut Vec<u8>,
) -> Option<Forwarded> {
    use dpma_proto::errors::request as rq;
    let Some(doc) = astxml::Doc::read_memory(text) else {
        error_response_xml(buf, "", rq::PARSE);
        return None;
    };
    let Some(root) = doc.root().filter(|r| !r.name().is_empty()) else {
        error_response_xml(buf, "", rq::PARSE);
        return None;
    };
    let name = root.name();
    // The official DPMA copies the attribute without checking it (a request
    // without one crashes it); a missing one is treated as empty here.
    let method = root.attribute("method").unwrap_or_default();
    dpma_debug!(3, "Asterisk {} method '{}' is using XML body", name, method);
    if !name.eq_ignore_ascii_case(b"request") {
        return None;
    }
    let code = 'code: {
        let Some(children) = root.children() else {
            break 'code rq::EMPTY;
        };
        if method.is_empty() {
            break 'code rq::MISSING_METHOD;
        }
        let Some(params) = children.find_element("parameters", None) else {
            break 'code rq::PARAMS_NOT_FOUND;
        };
        if let Some(f) = method::find_xml(&method) {
            // Methods get the <parameters> element as markup.
            let markup = doc.node_markup(&params).unwrap_or_default();
            let call = MethodCall {
                phone: phone.to_vec(),
                method: method.clone(),
                tx: Some(tx.clone()),
            };
            f(&call, &markup, buf);
            if !buf.is_empty() {
                return None;
            }
            break 'code rq::PARSE;
        }
        if method::is_ami(&method) {
            let text = params.text().unwrap_or_else(|| b"(null)".to_vec());
            return Some(Forwarded {
                method,
                event: Some(("XML", text)),
            });
        }
        rq::METHOD_NOT_FOUND
    };
    error_response_xml(buf, &method, code);
    None
}

/// Run a JSON request for `phone`.  The request is parsed
/// with Asterisk's JSON library (jansson), as the official DPMA does, so
/// the same documents are accepted and AMI sees the same parameter text;
/// methods get the parameters as a `serde_json::Value`.
fn json_request(
    tx: &Arc<Transaction>,
    phone: &[u8],
    text: &[u8],
    buf: &mut Vec<u8>,
) -> Option<Forwarded> {
    use dpma_proto::errors::request as rq;
    let Some(doc) = json::Json::load(text) else {
        error_response_json(buf, "", rq::PARSE, "json body");
        return None;
    };
    let Some(request) = doc.get("request").filter(|r| r.kind() == json::OBJECT) else {
        error_response_json(buf, "", rq::PARSE, "no request in body");
        return None;
    };
    let Some(method) = request
        .get("method")
        .filter(|m| m.kind() == json::STRING)
        .map(|m| m.string())
    else {
        error_response_json(buf, "", rq::PARSE, "no method in body");
        return None;
    };
    buf.clear();
    let Some(params) = request.get("parameters") else {
        error_response_json(buf, &method, rq::EMPTY, "request contains no parameters");
        return None;
    };
    if let Some(f) = method::find_json(&method) {
        // jansson accepted the document; serde_json reads the same one.
        let value = serde_json::from_slice::<serde_json::Value>(text)
            .ok()
            .and_then(|mut v| {
                v.get_mut("request")?
                    .get_mut("parameters")
                    .map(serde_json::Value::take)
            })
            .unwrap_or(serde_json::Value::Null);
        let call = MethodCall {
            phone: phone.to_vec(),
            method: method.clone(),
            tx: Some(tx.clone()),
        };
        f(&call, &value, buf);
        if buf.is_empty() {
            error_response_json(buf, &method, rq::PARSE, "empty response body");
        }
        return None;
    }
    if method::is_ami(&method) {
        // ast_json_dump_string fails for parameters that are not an object
        // or an array; then no event is raised, but the request still
        // waits for an answer.
        let event = params.dump().map(|p| ("JSON", p));
        return Some(Forwarded { method, event });
    }
    // The official DPMA passes the method name as the printf format of the
    // detail.
    error_response_json(buf, &method, rq::METHOD_NOT_FOUND, &method);
    None
}

/// Send the (empty) PingResponse.
pub fn handle_ping(tx: Arc<Transaction>) -> i32 {
    crate::session::send_and_destroy(&tx);
    0
}

// ---------------------------------------------------------------------------
// AppDataRequest (Open Desk Phone)
// ---------------------------------------------------------------------------

/// The app data of Open Desk Phone phones (`crate::appdata`; not a request
/// of the official DPMA): one operation on the store, for the phone the
/// `Config-Token` belongs to; error -192 (Invalid Token) when the token
/// does not match, as for a ConfigRequest.  The user and the tenant are
/// that phone section's, so neither is in the request.
pub fn handle_app_data(tx: Arc<Transaction>) -> i32 {
    match phone_for_token(&tx) {
        None => set_error(&tx, errors::msg::INVALID_TOKEN),
        Some(phone) => append(&tx, &crate::appdata::answer(&phone, &tx.body)),
    }
    crate::session::send_and_destroy(&tx);
    0
}
