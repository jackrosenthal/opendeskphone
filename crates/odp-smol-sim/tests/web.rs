//! The services only the application serves, and what the recovery image
//! serves instead.

mod common;

use std::time::{Duration, Instant};

use common::start;
use opendeskphone_web_services::pb;

fn setting(c: &common::Client, id: &str) -> String {
    let r: pb::ListSettingsResponse = c.call(
        "ConfigService/ListSettings",
        &pb::ListSettingsRequest { prefix: id.into() },
    );
    r.settings
        .iter()
        .find(|s| s.id == id)
        .unwrap()
        .value
        .clone()
}

fn phase(c: &common::Client) -> Option<pb::ProvisionPhase> {
    c.status()
        .provisioning
        .as_option()
        .unwrap()
        .phase
        .as_known()
}

#[test]
fn provisioning() {
    let ip = "127.0.0.9";
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind((ip, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (_sim, c) = start(dir.path(), ip, port, &[]);
    let _: pb::SkipProvisioningResponse = c.call(
        "ProvisioningService/SkipProvisioning",
        &pb::SkipProvisioningRequest::default(),
    );
    assert_eq!(setting(&c, "provisioning.enabled"), "false");
    let start = Instant::now();
    while phase(&c) != Some(pb::ProvisionPhase::PROVISION_PHASE_STANDALONE) {
        assert!(start.elapsed() < Duration::from_secs(10), "DPMA still on");
        std::thread::sleep(Duration::from_millis(50));
    }
    // Kept for when DPMA is on.
    let _: pb::SelectUserResponse = c.call(
        "ProvisioningService/SelectUser",
        &pb::SelectUserRequest {
            id: "100".into(),
            pin: "1234".into(),
        },
    );
    let _: pb::StartProvisioningResponse = c.call(
        "ProvisioningService/StartProvisioning",
        &pb::StartProvisioningRequest {
            server: "127.0.0.1:9".into(),
        },
    );
    assert_eq!(setting(&c, "provisioning.enabled"), "true");
    let _: pb::ForgetProvisioningResponse = c.call(
        "ProvisioningService/ForgetProvisioning",
        &pb::ForgetProvisioningRequest::default(),
    );
    let _: pb::ReregisterResponse = c.call(
        "AccountsService/Reregister",
        &pb::ReregisterRequest::default(),
    );
}

#[test]
fn recovery_refuses() {
    let ip = "127.0.0.10";
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind((ip, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (_sim, c) = start(dir.path(), ip, port, &["--recovery"]);
    for method in [
        "ProvisioningService/StartProvisioning",
        "AccountsService/SetAccounts",
    ] {
        let (status, body) = c.post(
            &format!("/opendeskphone.v1.{method}"),
            "application/proto",
            &[],
        );
        assert!(body.contains("\"unimplemented\""), "{status} {body}");
    }
    assert_eq!(
        phase(&c),
        Some(pb::ProvisionPhase::PROVISION_PHASE_STANDALONE)
    );
    // The System page's Log level shows the level in use.
    assert_eq!(setting(&c, "logging.level"), "LOG_LEVEL_INFORMATION");
}

fn last_reboot_reason(c: &common::Client) -> String {
    c.status()
        .system
        .as_option()
        .unwrap()
        .last_reboot_reason
        .clone()
}

/// A reboot from the web UI shows as the last reboot's reason, for that
/// boot only.
#[test]
fn reboot_reason() {
    let ip = "127.0.0.11";
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind((ip, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (mut sim, c) = start(dir.path(), ip, port, &[]);
    assert_eq!(last_reboot_reason(&c), "");
    let _: pb::RebootResponse = c.call("SystemService/Reboot", &pb::RebootRequest::default());
    sim.wait_reboot();
    let (sim, c) = start(dir.path(), ip, port, &[]);
    assert_eq!(last_reboot_reason(&c), "web interface");
    // Killed: a reset the firmware did not ask for.
    drop(sim);
    let (_sim, c) = start(dir.path(), ip, port, &[]);
    assert_eq!(last_reboot_reason(&c), "");
}
