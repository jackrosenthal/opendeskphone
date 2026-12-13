//! The Connect services, the upload, and the static files, with the
//! request shapes the frontend sends.

#![allow(clippy::needless_update)]

mod common;

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::sync::atomic::Ordering;
use std::time::Duration;

use buffa::Message;
use dpma_proto::config as cfg;
use opendeskphone_web_services::pb;
use ureq::Agent;
use ureq::http::Response;

fn agent() -> Agent {
    Agent::config_builder()
        .max_redirects(0)
        .max_idle_connections(0)
        .max_idle_connections_per_host(0)
        .http_status_as_error(false)
        .build()
        .into()
}

struct Client {
    base: String,
    origin: String,
    agent: Agent,
    cookie: Option<String>,
    csrf: String,
}

impl Client {
    fn new(server: &common::Server) -> Self {
        let base = format!("http://127.0.0.1:{}", server.https);
        Client {
            origin: base.clone(),
            base,
            agent: agent(),
            cookie: None,
            csrf: String::new(),
        }
    }

    fn keep_cookie<B>(&mut self, r: &Response<B>) {
        if let Some(c) = r.headers().get("set-cookie") {
            let value = c.to_str().unwrap().split(';').next().unwrap().to_string();
            self.cookie = (!value.ends_with('=')).then_some(value);
        }
    }

    fn post(&mut self, path: &str, content_type: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut req = self
            .agent
            .post(format!("{}{path}", self.base))
            .header("Content-Type", content_type)
            .header("Origin", &self.origin)
            .header("X-Csrf-Token", &self.csrf);
        if let Some(c) = &self.cookie {
            req = req.header("Cookie", c);
        }
        let mut r = req.send(body).unwrap();
        self.keep_cookie(&r);
        let body = r.body_mut().read_to_vec().unwrap();
        (r.status().as_u16(), body)
    }

    /// A unary call; `Err` holds the status and the JSON error.
    fn call<R: Message + Default>(
        &mut self,
        method: &str,
        req: &impl Message,
    ) -> Result<R, (u16, String)> {
        let path = format!("/opendeskphone.v1.{method}");
        let (status, body) = self.post(&path, "application/proto", &req.encode_to_vec());
        match status {
            200 => Ok(R::decode_from_slice(&body).unwrap()),
            s => Err((s, String::from_utf8(body).unwrap())),
        }
    }

    fn login(&mut self, password: &str) -> Result<pb::Session, (u16, String)> {
        let req = pb::LoginRequest {
            password: password.into(),
            ..Default::default()
        };
        let r: pb::LoginResponse = self.call("AuthService/Login", &req)?;
        let session = r.session.as_option().unwrap().clone();
        self.csrf = session.csrf_token.clone();
        Ok(session)
    }

    fn get(&self, path: &str, accept_encoding: &str) -> Response<Vec<u8>> {
        let mut r = self
            .agent
            .get(format!("{}{path}", self.base))
            .header("Accept-Encoding", accept_encoding)
            .call()
            .unwrap();
        let body = r.body_mut().read_to_vec().unwrap();
        r.map(|_| body)
    }

    /// Opens a server stream; reads its messages with [`next_message`].
    fn stream(&self, method: &str, req: &impl Message) -> Response<ureq::Body> {
        let req = req.encode_to_vec();
        let mut envelope = vec![0];
        envelope.extend_from_slice(&(req.len() as u32).to_be_bytes());
        envelope.extend_from_slice(&req);
        let r = self
            .agent
            .post(format!("{}/opendeskphone.v1.{method}", self.base))
            .header("Content-Type", "application/connect+proto")
            .header("X-Csrf-Token", &self.csrf)
            .header("Cookie", self.cookie.as_deref().unwrap())
            .send(&envelope[..])
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()["content-type"], "application/connect+proto");
        r
    }
}

fn next_message<M: Message>(body: &mut impl std::io::Read) -> M {
    let mut head = [0; 5];
    body.read_exact(&mut head).unwrap();
    assert_eq!(head[0], 0);
    let mut message = vec![0; u32::from_be_bytes(head[1..].try_into().unwrap()) as usize];
    body.read_exact(&mut message).unwrap();
    M::decode_from_slice(&message).unwrap()
}

fn logged_in() -> (Client, common::Server) {
    let server = common::start();
    let mut c = Client::new(&server);
    c.login("789").unwrap();
    (c, server)
}

fn list_accounts(c: &mut Client) -> Result<pb::ListAccountsResponse, (u16, String)> {
    c.call(
        "AccountsService/ListAccounts",
        &pb::ListAccountsRequest::default(),
    )
}

fn change_password(c: &mut Client, current: &str, new: &str) -> Result<(), (u16, String)> {
    let req = pb::ChangePasswordRequest {
        current_password: current.into(),
        new_password: new.into(),
        ..Default::default()
    };
    c.call::<pb::ChangePasswordResponse>("AuthService/ChangePassword", &req)
        .map(drop)
}

#[test]
fn sessions_and_passwords() {
    let server = common::start();
    let mut c = Client::new(&server);
    let r: pb::GetSessionResponse = c
        .call("AuthService/GetSession", &pb::GetSessionRequest::default())
        .unwrap();
    let session = r.session.as_option().unwrap();
    assert!(!session.authenticated);
    assert_eq!(session.hostname, "ht502-000001");
    let (status, body) = list_accounts(&mut c).unwrap_err();
    assert_eq!(status, 401, "{body}");
    assert!(body.contains("\"code\":\"unauthenticated\""), "{body}");

    let (status, body) = c.login("wrong").unwrap_err();
    assert_eq!(status, 401);
    assert!(body.contains("Incorrect password."), "{body}");
    assert!(c.cookie.is_none());

    // The factory default, until DPMA sets one.
    let session = c.login("789").unwrap();
    assert!(session.authenticated && session.default_password);
    let cookie = c.cookie.clone().unwrap();
    assert!(cookie.starts_with("opendeskphone_session="));
    let csrf = std::mem::take(&mut c.csrf);
    assert_eq!(list_accounts(&mut c).unwrap_err().0, 403);
    c.csrf = csrf;
    list_accounts(&mut c).unwrap();

    server
        .seen
        .settings
        .lock()
        .unwrap()
        .update_provisioning(|p| {
            let c = p
                .config
                .get_or_insert_default()
                .config
                .get_or_insert_default();
            c.access.get_or_insert_default().admin_password = Some("pbx-set".into());
        });
    let mut other = Client::new(&server);
    assert_eq!(other.login("789").unwrap_err().0, 401);
    assert!(!other.login("pbx-set").unwrap().default_password);

    // A password the user sets wins over DPMA's, and changing it ends the
    // other sessions.
    assert_eq!(
        change_password(&mut c, "nope", "newpass").unwrap_err().0,
        403
    );
    assert_eq!(
        change_password(&mut c, "pbx-set", "abc").unwrap_err().0,
        400
    );
    change_password(&mut c, "pbx-set", "newpass").unwrap();
    list_accounts(&mut c).unwrap();
    assert_eq!(list_accounts(&mut other).unwrap_err().0, 401);
    assert_eq!(other.login("pbx-set").unwrap_err().0, 401);
    other.login("newpass").unwrap();

    c.call::<pb::LogoutResponse>("AuthService/Logout", &pb::LogoutRequest::default())
        .unwrap();
    assert!(c.cookie.is_none());
}

#[test]
fn cross_origin_refused() {
    let (mut c, _server) = logged_in();
    c.origin = "https://attacker.example".into();
    assert_eq!(list_accounts(&mut c).unwrap_err().0, 403);
}

#[test]
fn status() {
    let (mut c, _server) = logged_in();
    let r: pb::GetStatusResponse = c
        .call("StatusService/GetStatus", &pb::GetStatusRequest::default())
        .unwrap();
    let s = r.status.as_option().unwrap();
    let system = s.system.as_option().unwrap();
    assert_eq!(system.model.as_known(), Some(pb::Model::MODEL_HT502));
    assert_eq!(system.fxs_lines, 2);
    assert_eq!(system.mac, "00:0b:82:00:00:01");
    assert_eq!(s.fxs_lines.len(), 2);
    assert_eq!(s.fxs_lines[0].remote, "Alice <200>");
    assert!(s.fxs_lines[1].ringing);
}

#[test]
fn watch_status() {
    let (mut c, _server) = logged_in();
    let mut r = c.stream(
        "StatusService/WatchStatus",
        &pb::WatchStatusRequest::default(),
    );
    let w: pb::WatchStatusResponse = next_message(&mut r.body_mut().as_reader());
    assert_eq!(w.status.as_option().unwrap().fxs_lines.len(), 2);
    drop(r);

    // Without a session, the stream ends at once with an error.
    c.call::<pb::LogoutResponse>("AuthService/Logout", &pb::LogoutRequest::default())
        .unwrap();
    let (status, body) = c.post(
        "/opendeskphone.v1.StatusService/WatchStatus",
        "application/connect+proto",
        &[0, 0, 0, 0, 0],
    );
    assert_eq!((status, body[0]), (200, 2));
    assert!(String::from_utf8_lossy(&body[5..]).contains("\"unauthenticated\""));
}

#[test]
fn logs() {
    use opendeskphone_logs::Level;
    let (mut c, server) = logged_in();
    let logs = server.seen.store.log();
    logs.push(Level::Info, "app", "one".into(), 1, 1_000);
    logs.push(Level::Debug, "sip", "two".into(), 2, 2_000);
    let r: pb::GetLogsResponse = c
        .call(
            "LogsService/GetLogs",
            &pb::GetLogsRequest {
                min_level: pb::LogLevel::Info.into(),
                ..Default::default()
            },
        )
        .unwrap();
    let info: Vec<_> = r
        .entries
        .iter()
        .filter(|e| e.target == "app")
        .map(|e| (e.message.as_str(), e.unix_ms))
        .collect();
    assert_eq!(info, [("one", 1_000)]);
    assert!(r.entries.iter().all(|e| e.message != "two"));

    let req = pb::TailLogsRequest {
        backlog: 100,
        ..Default::default()
    };
    let mut r = c.stream("LogsService/TailLogs", &req);
    let mut body = r.body_mut().as_reader();
    let mut next = || {
        let m: pb::TailLogsResponse = next_message(&mut body);
        m.entries
            .iter()
            .filter(|e| e.target != "web")
            .map(|e| e.message.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(next(), ["one", "two"]);
    logs.push(Level::Warn, "app", "three".into(), 3, 3_000);
    assert_eq!(next(), ["three"]);
}

#[test]
fn settings() {
    let (mut c, server) = logged_in();
    let req = pb::ListSettingsRequest {
        prefix: "lines.1.".into(),
        ..Default::default()
    };
    let r: pb::ListSettingsResponse = c.call("ConfigService/ListSettings", &req).unwrap();
    let get = |id: &str| r.settings.iter().find(|s| s.id == id).unwrap().clone();
    assert_eq!(get("lines.1.hold").value, "true");
    assert!(r.settings.iter().all(|s| s.id.starts_with("lines.1.")));
    let r: pb::ListSettingsResponse = c
        .call(
            "ConfigService/ListSettings",
            &pb::ListSettingsRequest::default(),
        )
        .unwrap();
    let get = |id: &str| r.settings.iter().find(|s| s.id == id).unwrap().clone();
    assert_eq!(get("region.line_country").choices[1].label, "Germany");
    let password = get("accounts.1.password");
    assert!(password.secret && password.provisioned && password.value.is_empty());

    let set = |c: &mut Client, id: &str, value: &str| {
        let req = pb::SetSettingsRequest {
            changes: vec![pb::SettingChange {
                id: id.into(),
                value: value.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        c.call::<pb::SetSettingsResponse>("ConfigService/SetSettings", &req)
    };
    set(&mut c, "region.line_country", "deu").unwrap();
    set(&mut c, "lines.2.hold", "false").unwrap();
    let local = server
        .seen
        .settings
        .lock()
        .unwrap()
        .config()
        .local()
        .clone();
    assert_eq!(local.region.line_country.as_deref(), Some("deu"));
    assert_eq!(local.lines.items[0].hold, Some(false));
    assert_eq!(set(&mut c, "nonsense", "1").unwrap_err().0, 400);
    assert_eq!(
        set(&mut c, "access.admin_password", "x").unwrap_err().0,
        400
    );
}

#[test]
fn accounts() {
    let (mut c, server) = logged_in();
    let r = list_accounts(&mut c).unwrap();
    assert!(!r.local);
    assert_eq!((r.accounts.len(), r.max_accounts), (1, 2));
    assert!(r.accounts[0].has_password);

    let account = pb::AccountConfig {
        index: 1,
        username: "201".into(),
        password: "pw".into(),
        server: "sip.example".into(),
        port: 5070,
        transport: pb::SipTransport::SIP_TRANSPORT_TCP.into(),
        outbound_proxy: "proxy.example".into(),
        outbound_port: 5080,
        register: true,
        enabled: true,
        ..Default::default()
    };
    let req = pb::SetAccountsRequest {
        accounts: vec![account.clone()],
        ..Default::default()
    };
    c.call::<pb::SetAccountsResponse>("AccountsService/SetAccounts", &req)
        .unwrap();
    let account_2 = |server: &common::Server| {
        let r = server.seen.settings.lock().unwrap().config();
        r.config
            .accounts
            .items
            .iter()
            .find(|a| a.index == Some(2))
            .cloned()
            .unwrap()
    };
    let a = account_2(&server);
    assert_eq!(
        (a.username.as_deref(), a.password.as_deref()),
        (Some("201"), Some("pw"))
    );
    assert_eq!(
        a.primary.transport.and_then(|t| t.as_known()),
        Some(cfg::Transport::TRANSPORT_TCP)
    );
    // The provisioned account on line 1 is gone.
    let r = list_accounts(&mut c).unwrap();
    assert!(r.local);
    assert_eq!(r.accounts.len(), 1);
    assert_eq!(r.accounts[0].index, 1);

    // An empty password with `has_password` keeps the stored one.
    let req = pb::SetAccountsRequest {
        accounts: vec![pb::AccountConfig {
            password: String::new(),
            has_password: true,
            ..account
        }],
        ..Default::default()
    };
    c.call::<pb::SetAccountsResponse>("AccountsService/SetAccounts", &req)
        .unwrap();
    assert_eq!(account_2(&server).password.as_deref(), Some("pw"));

    // Clearing them brings the provisioned account back.
    c.call::<pb::ClearLocalAccountsResponse>(
        "AccountsService/ClearLocalAccounts",
        &pb::ClearLocalAccountsRequest::default(),
    )
    .unwrap();
    let r = list_accounts(&mut c).unwrap();
    assert!(!r.local);
    assert_eq!(r.accounts[0].username, "100");
}

/// Waits for the server to have rebooted `n` times in all.
fn wait_reboots(server: &common::Server, n: u32) {
    let start = std::time::Instant::now();
    while server.seen.reboots.load(Ordering::SeqCst) < n {
        assert!(start.elapsed() < Duration::from_secs(10), "no reboot");
        std::thread::yield_now();
    }
    assert_eq!(server.seen.reboots.load(Ordering::SeqCst), n);
}

fn firmware_status(c: &mut Client) -> pb::FirmwareStatus {
    let r: pb::GetFirmwareResponse = c
        .call(
            "FirmwareService/GetFirmware",
            &pb::GetFirmwareRequest::default(),
        )
        .unwrap();
    r.status.as_option().unwrap().clone()
}

#[test]
fn firmware() {
    let (mut c, server) = logged_in();
    let f = firmware_status(&mut c);
    assert_eq!(f.running_bank.as_known(), Some(pb::Bank::BANK_B));
    assert_eq!(f.trial.as_known(), Some(pb::TrialBoot::Pending));

    let image: Vec<u8> = (0..300_000u32).map(|i| (i * 7) as u8).collect();
    let upload = |c: &mut Client, image: &[u8]| {
        let (status, body) = c.post("/upload/firmware", "application/octet-stream", image);
        let body = String::from_utf8(body).unwrap();
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("\"version\":\"3.1.9\""), "{body}");
        let up = firmware_status(c).uploaded.as_option().unwrap().clone();
        assert!(body.contains(&format!("\"uploadId\":\"{}\"", up.upload_id)));
        assert_eq!(up.size, image.len() as u64);
        up
    };
    let install = |c: &mut Client, up: &pb::UploadedFirmware, allow_stock| {
        let req = pb::InstallFirmwareRequest {
            upload_id: up.upload_id.clone(),
            allow_stock,
            ..Default::default()
        };
        c.call::<pb::InstallFirmwareResponse>("FirmwareService/InstallFirmware", &req)
            .map(drop)
            .map_err(|e| e.0)
    };

    let up = upload(&mut c, &image);
    assert!(!up.is_stock);
    let discard = pb::DiscardUploadRequest {
        upload_id: up.upload_id.clone(),
        ..Default::default()
    };
    let _: pb::DiscardUploadResponse = c.call("FirmwareService/DiscardUpload", &discard).unwrap();
    assert!(firmware_status(&mut c).uploaded.as_option().is_none());
    assert!(server.seen.received.lock().unwrap().is_none());
    assert_eq!(install(&mut c, &up, false), Err(404));

    let up = upload(&mut c, &image);
    let f = firmware_status(&mut c);
    assert_eq!(f.phase.as_known(), Some(pb::UpdatePhase::UPDATE_PHASE_IDLE));
    assert_eq!(server.seen.reboots.load(Ordering::SeqCst), 0);
    install(&mut c, &up, false).unwrap();
    assert!(server.seen.firmware.lock().unwrap().as_ref() == Some(&image));
    wait_reboots(&server, 1);
    let f = firmware_status(&mut c);
    assert_eq!(
        f.phase.as_known(),
        Some(pb::UpdatePhase::UPDATE_PHASE_COMPLETE)
    );
    assert_eq!(f.incoming_version, "3.1.9");
    assert!(f.uploaded.as_option().is_none());

    let up = upload(&mut c, b"stock image");
    assert!(up.is_stock);
    assert_eq!(install(&mut c, &up, false), Err(403));
    install(&mut c, &up, true).unwrap();
    wait_reboots(&server, 2);

    let (status, _) = c.post(
        "/upload/firmware",
        "application/octet-stream",
        b"other model",
    );
    assert_eq!(status, 400);
    let (status, _) = c.post(
        &format!(
            "/upload/firmware?{}",
            opendeskphone_web_services::ALLOW_OTHER_MODEL
        ),
        "application/octet-stream",
        b"other model",
    );
    assert_eq!(status, 200);

    let (status, body) = c.post("/upload/firmware", "application/octet-stream", b"bad image");
    assert_eq!(status, 400);
    assert!(
        String::from_utf8(body)
            .unwrap()
            .contains("not a firmware image")
    );

    let csrf = std::mem::take(&mut c.csrf);
    let (status, _) = c.post("/upload/firmware", "application/octet-stream", &image);
    assert_eq!(status, 403);
    c.csrf = csrf;
}

#[test]
fn reboot_and_factory_reset() {
    let (mut c, server) = logged_in();
    let wrong = pb::FactoryResetRequest {
        confirm: "D60".into(),
        ..Default::default()
    };
    assert_eq!(
        c.call::<pb::FactoryResetResponse>("SystemService/FactoryReset", &wrong)
            .unwrap_err()
            .0,
        400
    );
    let req = pb::FactoryResetRequest {
        confirm: "ht502".into(),
        ..Default::default()
    };
    c.call::<pb::FactoryResetResponse>("SystemService/FactoryReset", &req)
        .unwrap();
    c.call::<pb::RebootResponse>("SystemService/Reboot", &pb::RebootRequest::default())
        .unwrap();
    // The actions run once the connection closes.
    wait_reboots(&server, 1);
    assert_eq!(server.seen.resets.load(Ordering::SeqCst), 1);
}

#[test]
fn static_files() {
    let server = common::start();
    let c = Client::new(&server);
    let r = c.get("/", "gzip, deflate, br, zstd");
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-encoding"], "zstd");
    assert_eq!(r.headers()["vary"], "Accept-Encoding");
    assert!(r.headers().contains_key("content-security-policy"));
    let html = zstd::decode_all(&r.body()[..]).unwrap();
    assert!(String::from_utf8(html).unwrap().contains("<html"));
    let etag = r.headers()["etag"].to_str().unwrap().to_string();
    let r = c
        .agent
        .get(format!("{}/accounts", c.base))
        .header("Accept-Encoding", "zstd")
        .header("If-None-Match", &etag)
        .call()
        .unwrap();
    assert_eq!(r.status(), 304);

    // A browser without zstd.
    let r = c.get("/", "gzip, deflate, br");
    assert_eq!(r.status(), 200);
    assert!(String::from_utf8_lossy(r.body()).contains("Here's a nickel, kid."));
    assert_eq!(c.get("/", "gzip, zstd;q=0").status(), 200);
    assert_eq!(c.get("/nothing.png", "zstd").status(), 404);
}

/// A plain HTTP request on port 80; the status and the whole response.
fn plain_http(server: &common::Server, method: &str, path: &str) -> (u16, String) {
    let mut s = TcpStream::connect(("127.0.0.1", server.http)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 192.0.2.9:8080\r\n\r\n"
    )
    .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let status = out.split(' ').nth(1).unwrap().parse().unwrap();
    (status, out)
}

#[test]
fn redirect() {
    let server = common::start();
    let (status, out) = plain_http(&server, "GET", "/system?x=1");
    assert_eq!(status, 301, "{out}");
    assert!(
        out.contains("\r\nLocation: https://192.0.2.9/system?x=1\r\n"),
        "{out}"
    );
}

#[test]
fn metrics() {
    let (mut c, server) = logged_in();
    let scrape = |accept: &str| {
        let mut r = agent()
            .get(format!("http://127.0.0.1:{}/metrics", server.https))
            .header("Accept", accept)
            .call()
            .unwrap();
        let body = r.body_mut().read_to_string().unwrap();
        let header = |name| {
            r.headers()
                .get(name)
                .map_or(String::new(), |v| v.to_str().unwrap().to_owned())
        };
        (
            r.status().as_u16(),
            header("content-type"),
            header("cache-control"),
            body,
        )
    };

    // No session needed.
    let (status, content_type, cache, body) = scrape("*/*");
    assert_eq!(status, 200);
    assert_eq!(content_type, "text/plain; version=0.0.4; charset=utf-8");
    assert_eq!(cache, "no-store");
    assert!(body.ends_with("# EOF\n"), "{body}");
    for line in [
        r#"opendeskphone_build_info{version="3.1.1",model="HT502"} 1"#,
        r#"opendeskphone_system_phase{phase="running"} 1"#,
        r#"opendeskphone_network_link_speed_bytes{port="lan"} 12500000"#,
        r#"opendeskphone_network_address_present{family="ipv4"} 1"#,
        r#"opendeskphone_firmware_running_bank{bank="b"} 1"#,
        r#"opendeskphone_firmware_update_phase{phase="idle"} 1"#,
        r#"opendeskphone_firmware_trial{state="pending"} 1"#,
        "opendeskphone_web_sessions 1",
    ] {
        assert!(body.lines().any(|l| l == line), "{line} is not in:\n{body}");
    }
    for family in [
        "ipv6",
        "subsystem_health",
        "process_",
        "opendeskphone_calls",
    ] {
        assert!(!body.contains(family), "{family} is in:\n{body}");
    }

    let (_, content_type, _, _) = scrape("application/openmetrics-text;version=1.0.0,*/*;q=0.1");
    assert!(content_type.starts_with("application/openmetrics-text"));

    // Port 80 serves it too, rather than redirecting.
    let (status, head) = plain_http(&server, "HEAD", "/metrics");
    assert_eq!(status, 200);
    assert!(head.ends_with("\r\n\r\n"), "{head}");
    assert_eq!(plain_http(&server, "GET", "/metrics").0, 200);
    assert_eq!(plain_http(&server, "POST", "/metrics").0, 301);

    let set = |c: &mut Client, on: bool| {
        let req = pb::SetMetricsEnabledRequest {
            metrics_enabled: on,
            ..Default::default()
        };
        let r: pb::SetMetricsEnabledResponse =
            c.call("SystemService/SetMetricsEnabled", &req).unwrap();
        r.metrics_enabled.as_option().unwrap().clone()
    };
    let off = set(&mut c, false);
    assert!(!off.value);
    assert_eq!(scrape("*/*").0, 404);
    assert_eq!(plain_http(&server, "GET", "/metrics").0, 404);
    assert!(set(&mut c, true).value);
    assert_eq!(scrape("*/*").0, 200);
}
