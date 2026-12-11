//! Remote syslog: the application's records reach a server as the
//! datagrams the phone firmware sends, at the level the settings choose.

mod common;

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use opendeskphone_logs::Level;
use opendeskphone_logs::syslog::Destination;
use opendeskphone_web_services::pb;

fn set(c: &common::Client, changes: &[(&str, &str)]) {
    let req = pb::SetSettingsRequest {
        changes: changes
            .iter()
            .map(|(id, value)| pb::SettingChange {
                id: (*id).into(),
                value: (*value).into(),
            })
            .collect(),
    };
    let _: pb::SetSettingsResponse = c.call("ConfigService/SetSettings", &req);
}

fn last_seq(c: &common::Client) -> u64 {
    let r: pb::GetLogsResponse = c.call("LogsService/GetLogs", &pb::GetLogsRequest::default());
    r.entries.last().map_or(0, |e| e.seq)
}

/// Refuses an upload, and returns its records as the phone firmware sends
/// them, but without the process ID: an Info record at the Info level,
/// then a Warn record.
fn upload(c: &common::Client) -> Vec<String> {
    let at = last_seq(c);
    let (status, _) = c.upload(b"not ht502fw.bin");
    assert_eq!(status, 400);
    let req = pb::GetLogsRequest {
        after_seq: at,
        ..Default::default()
    };
    let r: pb::GetLogsResponse = c.call("LogsService/GetLogs", &req);
    let phone = Destination {
        addr: "127.0.0.1:514".parse().unwrap(),
        level: Level::Trace,
    };
    r.entries
        .iter()
        .filter(|e| e.message.contains("firmware"))
        .map(|e| {
            let level = match e.level.as_known().unwrap() {
                pb::LogLevel::LOG_LEVEL_INFO => Level::Info,
                pb::LogLevel::LOG_LEVEL_WARN => Level::Warn,
                l => panic!("{l:?}"),
            };
            let secs = (e.unix_ms / 1000) as i64;
            let pid = std::process::id();
            let line = phone.datagram(level, secs, Some(pid), &e.target, &e.message);
            line.unwrap()
                .replacen(&format!("dphone[{pid}]"), "dphone", 1)
        })
        .collect()
}

/// Datagrams through `last`.
fn receive_until(server: &UdpSocket, last: &str) -> Vec<String> {
    let start = Instant::now();
    let mut got = Vec::new();
    let mut buf = [0u8; 2048];
    while !got.last().is_some_and(|l: &String| l == last) {
        assert!(start.elapsed() < common::HANG, "no {last:?} in {got:?}");
        if let Ok(n) = server.recv(&mut buf) {
            got.push(String::from_utf8(buf[..n].to_vec()).unwrap());
        }
    }
    got
}

#[test]
fn records_reach_the_server() {
    let ip = "127.0.0.9";
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind((ip, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (_sim, c) = common::start(dir.path(), ip, port, &[]);
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    server
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    // A name, which the simulator resolves with the host's resolver.
    set(
        &c,
        &[
            ("logging.enabled", "true"),
            ("logging.server", "localhost"),
            (
                "logging.port",
                &server.local_addr().unwrap().port().to_string(),
            ),
            ("logging.level", "LOG_LEVEL_INFORMATION"),
        ],
    );
    // The name resolves after the settings change returns, so upload until
    // a datagram arrives.
    let start = Instant::now();
    let mut buf = [0u8; 2048];
    while server.recv(&mut buf).is_err() {
        assert!(start.elapsed() < common::HANG, "nothing sent");
        upload(&c);
    }
    while server.recv(&mut buf).is_ok() {}

    let sent = upload(&c);
    assert!(sent[0].starts_with("<14>") && sent[1].starts_with("<12>"));
    let got = receive_until(&server, &sent[1]);
    assert!(got.contains(&sent[0]), "{:?} not in {got:?}", sent[0]);

    set(&c, &[("logging.level", "LOG_LEVEL_WARNING")]);
    let sent = upload(&c);
    assert_eq!(sent.len(), 1);
    let got = receive_until(&server, &sent[0]);
    assert!(
        !got.iter().any(|l| l.starts_with("<14>")),
        "Info sent at Warn: {got:?}"
    );

    let at = last_seq(&c);
    set(
        &c,
        &[
            ("logging.level", "LOG_LEVEL_INFORMATION"),
            ("logging.enabled", "false"),
        ],
    );
    let start = Instant::now();
    let req = pb::GetLogsRequest {
        after_seq: at,
        ..Default::default()
    };
    loop {
        let r: pb::GetLogsResponse = c.call("LogsService/GetLogs", &req);
        if r.entries
            .iter()
            .any(|e| e.message == "syslog: remote logging off")
        {
            break;
        }
        assert!(start.elapsed() < common::HANG, "still on");
    }
    let sent = upload(&c);
    std::thread::sleep(Duration::from_millis(500));
    while let Ok(n) = server.recv(&mut buf) {
        let got = std::str::from_utf8(&buf[..n]).unwrap();
        assert!(!sent.iter().any(|l| l == got), "{got:?} sent while off");
    }
}
