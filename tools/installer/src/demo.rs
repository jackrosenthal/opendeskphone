//! The stand-ins that the installer's screenshots show: a stock D65, a
//! stock Poly Edge B10 with an admin password, a stock HT502, and GitHub,
//! which serves the release.  Each test serves one stand-in until stopped;
//! `docs/screenshots/installer.sh` runs each test in a separate network
//! namespace.
//!
//!     ODP_DEMO_DIR=DIR cargo test -- --ignored --exact demo::github
//!     cargo test -- --ignored --exact demo::d65
//!     ODP_DEMO_MAC=MAC cargo test -- --ignored --exact demo::b10
//!     ODP_DEMO_MAC=MAC cargo test -- --ignored --exact demo::ht502
//!
//! `demo::github` serves the latest release on api.github.com's address,
//! over HTTPS with a certificate from a CA, which the test writes to
//! `DIR/ca.pem`.  The devices' stand-ins serve on port 80 and take an
//! installation as the devices do, a little slower than the tests let them.
//! `ODP_DEMO_MAC` is the MAC of the namespace's interface: the B10's, or the
//! HT502's WAN port's.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::{Response, StatusCode};
use hyper_util::rt::TokioIo;
use odp_edge_b_migrate::protocol::{LOADER, RECOVERY, Status, Step, TOOL};
use opendeskphone_ota::Input;
use opendeskphone_ota::proto::{Loader, MigrationProgram, Partition, Version};
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, UdpSocket};
use tokio_rustls::rustls;

use crate::edge_b_migrate::tests::{Phone as Program, running};
use crate::grandstream::fake::{self as ata, Fake};
use crate::model::Model;
use crate::neighbors::{self, Mac};
use crate::{fake, mock_phone};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const EDGE_B_PASSWORD: &str = "s3cret";
/// How long each step of the migration program takes.
const STEP: Duration = Duration::from_secs(3);
const HTTP: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED), 80);

fn mac() -> Mac {
    let mac = std::env::var("ODP_DEMO_MAC").expect("ODP_DEMO_MAC");
    mac.parse().unwrap()
}

/// A firmware package for the B10, with what the migration takes from it.
fn package() -> Vec<u8> {
    let [major, minor, patch] =
        [0, 1, 2].map(|i| VERSION.split('.').nth(i).unwrap().parse().unwrap());
    let version = Version {
        major,
        minor,
        patch,
        ..Default::default()
    };
    let recovery = Partition {
        name: "recovery".into(),
        ..Default::default()
    };
    let images = [
        Input {
            entry: "recovery.uimage",
            target: recovery.into(),
            data: b"recovery",
        },
        Input {
            entry: "edge-b-boot0.bin",
            target: Loader::default().into(),
            data: b"loader",
        },
        Input {
            entry: "odp-edge-b-migrate",
            target: MigrationProgram::default().into(),
            data: &[9; 1500],
        },
    ];
    let mut out = std::io::Cursor::new(Vec::new());
    opendeskphone_ota::write(&mut out, &["B10"], version, None, &images).unwrap();
    out.into_inner()
}

fn ht502_bundle() -> Vec<u8> {
    use opendeskphone_ht5xx_image::build::{Image, bundle};
    let raw: Vec<u8> = (0..65_536u32).map(|i| (i * 7) as u8).collect();
    let image = Image {
        raw: &raw,
        load: 0x8000_2000,
        entry: 0x8000_2000,
        footprint: 0x10_0000,
    };
    let version = odp_smol_image::slot::parse_version(VERSION).unwrap();
    bundle(
        opendeskphone_ht5xx_image::gs::HT502,
        &image,
        &image,
        version,
        0,
    )
    .unwrap()
}

/// The release's files, by name.
fn assets() -> Vec<(String, Bytes)> {
    let version = VERSION.parse().unwrap();
    let asset = |model| Model::find(model).unwrap().asset_name(version);
    let v = version.underscored();
    let ota = eff::ota::pack(b"kernel", b"rootfs", "date", "name").unwrap();
    let header = eff::EffHeader::new("D65", &v).unwrap();
    [
        (
            asset("D65"),
            eff::envelope::pack(&header, &ota, [7; 8]).unwrap(),
        ),
        (asset("B10"), package()),
        (asset("HT502"), ht502_bundle()),
    ]
    .into_iter()
    .map(|(name, data)| (name, data.into()))
    .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "serves the release until it is stopped"]
async fn github() {
    let dir = std::path::PathBuf::from(std::env::var("ODP_DEMO_DIR").expect("ODP_DEMO_DIR"));
    let tag = format!("v{VERSION}");
    let assets = assets();
    let release = serde_json::json!({
        "tag_name": tag,
        "assets": assets.iter().map(|(name, data)| serde_json::json!({
            "name": name,
            "size": data.len(),
            "browser_download_url": format!(
                "https://github.com/jackrosenthal/opendeskphone/releases/download/{tag}/{name}"
            ),
            "digest": format!("sha256:{}", hex::encode(Sha256::digest(data))),
        })).collect::<Vec<_>>(),
    });
    // By the last part of the path: `latest` of the API's
    // `.../releases/latest`, and each asset's name.
    let mut files: HashMap<String, Bytes> = assets.into_iter().collect();
    files.insert("latest".into(), release.to_string().into());
    let files = Arc::new(files);

    let mut ca = rcgen::CertificateParams::default();
    ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca = rcgen::CertifiedIssuer::self_signed(ca, rcgen::KeyPair::generate().unwrap()).unwrap();
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(["api.github.com".into(), "github.com".into()])
        .unwrap()
        .signed_by(&key, &ca)
        .unwrap();
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    let tls = rustls::ServerConfig::builder_with_provider(provider.into())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
    let tls = tokio_rustls::TlsAcceptor::from(Arc::new(tls));

    let addr = tokio::net::lookup_host("api.github.com:443")
        .await
        .unwrap()
        .next()
        .unwrap();
    let listener = TcpListener::bind(addr).await.unwrap();
    std::fs::write(dir.join("ca.pem"), ca.pem()).unwrap();
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        let (tls, files) = (tls.clone(), files.clone());
        tokio::spawn(async move {
            let Ok(stream) = tls.accept(stream).await else {
                return;
            };
            let service = hyper::service::service_fn(move |req| {
                let name = req.uri().path().rsplit('/').next().unwrap_or_default();
                let mut r = Response::new(Full::new(files.get(name).cloned().unwrap_or_default()));
                if !files.contains_key(name) {
                    *r.status_mut() = StatusCode::NOT_FOUND;
                }
                async move { Ok::<_, Infallible>(r) }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "serves the D65 until it is stopped"]
async fn d65() {
    let phone = fake::Phone {
        prefetch_login: true,
        installed: VERSION,
        ..fake::Phone::new("D65", "2_9_28")
    };
    let _d65 = fake::Server::start_at(phone, HTTP).await;
    std::future::pending::<()>().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "serves the HT502 until it is stopped"]
async fn ht502() {
    let options = ata::Options {
        fetch_at_boot: true,
        mac: Some(neighbors::offset(mac(), -1).into_array()),
        version: Some("1.0.16.3"),
        ..Default::default()
    };
    let _ht502 = Fake::start_at(HTTP, options, VERSION).await;
    std::future::pending::<()>().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "serves the B10 until it is stopped"]
async fn b10() {
    let phone = Arc::new(mock_phone::Phone::start_at(HTTP).await.unwrap());
    phone.set_admin_password(Some(EDGE_B_PASSWORD));
    phone.set_product(&hex::encode_upper(mac().as_bytes()), "1.1.0 (Build: 6823)");
    let (payloads, started) = tokio::sync::mpsc::unbounded_channel();
    phone.start_in_background(move |payload| {
        let _ = payloads.send(payload);
    });
    migrate(phone, started).await;
}

/// Plays the migration program on `phone` through both runs, then restarts
/// the phone into a recovery system, which takes the firmware package and
/// announces itself by broadcast.
async fn migrate(
    phone: Arc<mock_phone::Phone>,
    mut started: tokio::sync::mpsc::UnboundedReceiver<String>,
) {
    let recovered = Arc::new(fake::OpenDeskPhone::new("B10", VERSION, true));

    let program = Program::new(&started.recv().await.unwrap());
    program.tftp(TOOL).await;
    program
        .report(&running(Step::Check, "Checking the phone"))
        .await;
    program.get(LOADER).await;
    program.get(RECOVERY).await;
    tokio::time::sleep(STEP).await;
    program.report(&running(Step::Backup, "Backing up")).await;
    program.backup("mtd0-u-boot.bin", b"block 0").await;
    tokio::time::sleep(STEP).await;
    program
        .report(&Status::Armed(Step::Spare).to_string())
        .await;
    phone.restart(STEP);

    let program = Program::new(&started.recv().await.unwrap());
    phone.xml_at_restart();
    program.tftp(TOOL).await;
    program
        .report(&running(Step::Check, "Checking the phone"))
        .await;
    program.get(LOADER).await;
    program
        .report(&running(Step::VerifySpare, "Checking the front copy"))
        .await;
    tokio::time::sleep(STEP).await;
    program.report(&running(Step::Flip, "Arming")).await;
    tokio::time::sleep(STEP).await;
    program.report(&Status::Armed(Step::Flip).to_string()).await;
    phone.restart_into(recovered);

    let (address, broadcast) = if_addrs::get_if_addrs()
        .unwrap()
        .into_iter()
        .find_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) if !i.is_loopback() => Some((v4.ip, v4.broadcast?)),
            _ => None,
        })
        .unwrap();
    let socket = UdpSocket::bind("0.0.0.0:0").await.unwrap();
    socket.set_broadcast(true).unwrap();
    let beacon = format!("opendeskphone-recovery B10 {VERSION} odp {address} block0=h0\n");
    loop {
        let _ = socket.send_to(beacon.as_bytes(), (broadcast, 50005)).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}
