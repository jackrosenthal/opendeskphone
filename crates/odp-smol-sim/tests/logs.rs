//! The application's log through the web UI's `LogsService`, at the
//! level the settings choose.

mod common;

use opendeskphone_web_services::pb;

fn level(c: &common::Client, level: &str) {
    let req = pb::SetSettingsRequest {
        changes: vec![pb::SettingChange {
            id: "logging.level".into(),
            value: level.into(),
        }],
    };
    let _: pb::SetSettingsResponse = c.call("ConfigService/SetSettings", &req);
}

/// The entries after `after_seq`, by level.
fn logs(c: &common::Client, after_seq: u64) -> Vec<(pb::LogLevel, String)> {
    let req = pb::GetLogsRequest {
        after_seq,
        ..Default::default()
    };
    let r: pb::GetLogsResponse = c.call("LogsService/GetLogs", &req);
    r.entries
        .iter()
        .map(|e| (e.level.as_known().unwrap(), e.message.clone()))
        .collect()
}

fn last_seq(c: &common::Client) -> u64 {
    let r: pb::GetLogsResponse = c.call("LogsService/GetLogs", &pb::GetLogsRequest::default());
    r.entries.last().map_or(0, |e| e.seq)
}

#[test]
fn level_setting() {
    let ip = "127.0.0.8";
    let dir = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind((ip, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (_sim, c) = common::start(dir.path(), ip, port, &[]);
    assert!(!logs(&c, 0).is_empty(), "the log since boot");

    // A refused upload logs an Info record, then a Warn record.
    let upload = || {
        let at = last_seq(&c);
        let (status, _) = c.upload(b"not ht502fw.bin");
        assert_eq!(status, 400);
        logs(&c, at)
            .into_iter()
            .filter(|(_, m)| m.contains("firmware"))
            .map(|(l, _)| l)
            .collect::<Vec<_>>()
    };
    assert_eq!(upload(), [pb::LogLevel::Info, pb::LogLevel::Warn]);
    level(&c, "LOG_LEVEL_WARNING");
    assert_eq!(upload(), [pb::LogLevel::Warn]);
    level(&c, "LOG_LEVEL_ERROR");
    assert_eq!(upload(), []);
}
