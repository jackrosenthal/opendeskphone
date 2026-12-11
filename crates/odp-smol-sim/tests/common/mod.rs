//! The simulator as a process, and a client of its web UI.

#![allow(dead_code)]

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use buffa::Message;
use opendeskphone_web_services::pb;

/// How long a test waits for the simulator before it fails: only a
/// simulator that hangs takes this long, but a loaded build machine can
/// slow it to a minute or more.
pub const HANG: Duration = Duration::from_secs(300);

pub struct KillOnDrop(pub Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl KillOnDrop {
    pub fn wait_reboot(&mut self) {
        let start = Instant::now();
        while self.0.try_wait().unwrap().is_none() {
            assert!(start.elapsed() < HANG, "no reboot");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

pub struct Client {
    pub base: String,
    pub agent: ureq::Agent,
    pub cookie: String,
    pub csrf: String,
}

impl Client {
    pub fn post(&self, path: &str, content_type: &str, body: &[u8]) -> (u16, String) {
        let mut r = self
            .agent
            .post(format!("{}{path}", self.base))
            .header("Content-Type", content_type)
            .header("Cookie", &self.cookie)
            .header("X-Csrf-Token", &self.csrf)
            .send(body)
            .unwrap();
        let body = r.body_mut().read_to_vec().unwrap();
        (
            r.status().as_u16(),
            String::from_utf8_lossy(&body).into_owned(),
        )
    }

    pub fn upload(&self, body: &[u8]) -> (u16, String) {
        self.post("/upload/firmware", "application/octet-stream", body)
    }

    /// The upload that waits for its install.
    pub fn uploaded(&self) -> Option<pb::UploadedFirmware> {
        let r: pb::GetFirmwareResponse = self.call(
            "FirmwareService/GetFirmware",
            &pb::GetFirmwareRequest::default(),
        );
        r.status.as_option()?.uploaded.as_option().cloned()
    }

    /// Installs the upload that waits.
    pub fn install(&self) {
        let req = pb::InstallFirmwareRequest {
            upload_id: self.uploaded().expect("an upload").upload_id,
            ..Default::default()
        };
        let _: pb::InstallFirmwareResponse = self.call("FirmwareService/InstallFirmware", &req);
    }

    /// Uploads `body`, then installs the upload.
    pub fn upload_and_install(&self, body: &[u8]) {
        let (status, text) = self.upload(body);
        assert_eq!(status, 200, "{text}");
        self.install();
    }

    /// Calls the unary RPC `method` ("Service/Method").
    pub fn call<R: Message>(&self, method: &str, req: &impl Message) -> R {
        let mut r = self
            .agent
            .post(format!("{}/opendeskphone.v1.{method}", self.base))
            .header("Content-Type", "application/proto")
            .header("Cookie", &self.cookie)
            .header("X-Csrf-Token", &self.csrf)
            .send(&req.encode_to_vec()[..])
            .unwrap();
        assert_eq!(r.status(), 200);
        let body = r.body_mut().read_to_vec().unwrap();
        R::decode_from_slice(&body).unwrap()
    }

    pub fn status(&self) -> pb::StatusSnapshot {
        let r: pb::GetStatusResponse =
            self.call("StatusService/GetStatus", &pb::GetStatusRequest::default());
        r.status.as_option().unwrap().clone()
    }
}

/// Logs in with the factory password.
pub fn log_in(base: String) -> Result<Client, ureq::Error> {
    #[allow(deprecated)]
    let tls = ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(std::sync::Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .disable_verification(true)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .build()
        .into();
    let req = pb::LoginRequest {
        password: "789".into(),
        ..Default::default()
    };
    let mut r = agent
        .post(format!("{base}/opendeskphone.v1.AuthService/Login"))
        .header("Content-Type", "application/proto")
        .send(&req.encode_to_vec()[..])?;
    assert_eq!(r.status(), 200);
    let cookie = r.headers()["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_string();
    let body = r.body_mut().read_to_vec()?;
    let r = pb::LoginResponse::decode_from_slice(&body).unwrap();
    Ok(Client {
        base,
        agent,
        cookie,
        csrf: r.session.as_option().unwrap().csrf_token.clone(),
    })
}

/// Starts the simulator and logs in to its web UI.
pub fn start(state: &std::path::Path, ip: &str, port: u16, extra: &[&str]) -> (KillOnDrop, Client) {
    let sim = KillOnDrop(
        Command::new(env!("CARGO_BIN_EXE_odp-smol-sim"))
            .args(["--state", &state.display().to_string()])
            .args([
                "--ip",
                ip,
                "--web-port",
                "0",
                "--https-port",
                &port.to_string(),
            ])
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    // A bare TCP connect can succeed before the simulator listens: the
    // kernel may connect the socket to itself, since the port came from the
    // ephemeral range.  A login can't.
    let start = Instant::now();
    loop {
        match log_in(format!("https://{ip}:{port}")) {
            Ok(c) => return (sim, c),
            Err(e) => assert!(start.elapsed() < HANG, "no web UI: {e}"),
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
