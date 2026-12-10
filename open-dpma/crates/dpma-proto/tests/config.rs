use buffa::Message;
use dpma_proto::config::layers::{self, Source};
use dpma_proto::config::stock::{self, Conversion};
use dpma_proto::config::*;

fn config(settings: &[(&str, &str)]) -> Config {
    let mut c = Config::default();
    for (path, value) in settings {
        c.set_path(path, value).unwrap();
    }
    c
}

fn locked(paths: &[&str]) -> Vec<LockedPath> {
    paths
        .iter()
        .map(|p| LockedPath {
            path: p.to_string(),
            ..Default::default()
        })
        .collect()
}

fn profile(id: &str, cidr: &str, settings: &[(&str, &str)]) -> NetworkProfile {
    NetworkProfile {
        id: id.into(),
        cidr: cidr.into(),
        config: config(settings).into(),
        ..Default::default()
    }
}

#[test]
fn local_over_provisioned_over_defaults() {
    let defaults = config(&[
        ("audio.ringer_volume", "5"),
        ("audio.handset_volume", "5"),
        ("audio.speaker_volume", "5"),
    ]);
    let phone = PhoneConfig {
        config: config(&[("audio.handset_volume", "6"), ("audio.speaker_volume", "6")]).into(),
        ..Default::default()
    };
    let local = config(&[("audio.speaker_volume", "7")]);
    let r = layers::resolve(&defaults, &phone, None, &local);
    let c = &r.config;
    assert_eq!(
        c.get_path("audio.ringer_volume").unwrap().as_deref(),
        Some("5")
    );
    assert_eq!(
        c.get_path("audio.handset_volume").unwrap().as_deref(),
        Some("6")
    );
    assert_eq!(
        c.get_path("audio.speaker_volume").unwrap().as_deref(),
        Some("7")
    );
    assert_eq!(r.source("audio.ringer_volume"), Ok(Source::Default));
    assert_eq!(r.source("audio.handset_volume"), Ok(Source::Provisioned));
    assert_eq!(r.source("audio.speaker_volume"), Ok(Source::Local));
    assert_eq!(r.source("audio.nonsense"), Err(PathError::Unknown));
}

#[test]
fn longest_matching_profile_overlays_the_base() {
    let phone = PhoneConfig {
        config: config(&[("time.ntp_server", "base"), ("sip.udp_port", "5060")]).into(),
        networks: vec![
            profile("any", "0.0.0.0/0", &[("time.ntp_server", "any")]),
            profile("office", "10.1.0.0/16", &[("time.ntp_server", "office")]),
            profile("lab", "10.1.2.0/24", &[("time.ntp_server", "lab")]),
            profile("broken", "10.1.2.0/40", &[("time.ntp_server", "broken")]),
        ],
        ..Default::default()
    };
    let ntp = |address: Option<&str>| {
        let r = layers::resolve(
            &Config::default(),
            &phone,
            address.map(|a| a.parse().unwrap()),
            &Config::default(),
        );
        assert_eq!(
            r.config.get_path("sip.udp_port").unwrap().as_deref(),
            Some("5060")
        );
        (
            r.profile,
            r.config.get_path("time.ntp_server").unwrap().unwrap(),
        )
    };
    assert_eq!(ntp(Some("10.1.2.3")), (Some("lab".into()), "lab".into()));
    assert_eq!(
        ntp(Some("10.1.9.3")),
        (Some("office".into()), "office".into())
    );
    assert_eq!(ntp(Some("192.0.2.1")), (Some("any".into()), "any".into()));
    assert_eq!(ntp(None), (Some("any".into()), "any".into()));
}

#[test]
fn keyed_list_merges_by_key() {
    let phone = PhoneConfig {
        config: config(&[
            ("lines.1.call_waiting", "true"),
            ("lines.1.hold", "true"),
            ("lines.2.call_waiting", "true"),
        ])
        .into(),
        ..Default::default()
    };
    let local = config(&[("lines.2.call_waiting", "false"), ("lines.3.hold", "false")]);
    let c = layers::resolve(&Config::default(), &phone, None, &local).config;
    let get = |p: &str| c.get_path(p).unwrap();
    assert_eq!(get("lines.1.call_waiting").as_deref(), Some("true"));
    assert_eq!(get("lines.1.hold").as_deref(), Some("true"));
    assert_eq!(get("lines.2.call_waiting").as_deref(), Some("false"));
    assert_eq!(get("lines.3.hold").as_deref(), Some("false"));
    let ports: Vec<_> = c.lines.items.iter().map(|l| l.port).collect();
    assert_eq!(ports, [Some(1), Some(2), Some(3)]);
}

#[test]
fn unkeyed_list_replaces_whole() {
    let codec = |name: &str| Codec {
        name: Some(name.into()),
        ..Default::default()
    };
    let defaults = Config {
        codecs: Codecs {
            items: vec![codec("PCMU"), codec("PCMA")],
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let mut local = Config::default();
    local.codecs.get_or_insert_default().items = vec![codec("G722")];
    let c = layers::resolve(&defaults, &PhoneConfig::default(), None, &local).config;
    assert_eq!(c.codecs.items, [codec("G722")]);

    // A layer that sets an empty list empties the list.
    let mut local = Config::default();
    local.codecs.get_or_insert_default();
    let c = layers::resolve(&defaults, &PhoneConfig::default(), None, &local).config;
    assert!(c.codecs.items.is_empty());
}

#[test]
fn higher_layer_removes_a_keyed_item() {
    let defaults = config(&[
        ("accounts.1.username", "a"),
        ("accounts.2.username", "b"),
        ("accounts.3.username", "c"),
    ]);
    let phone = PhoneConfig {
        config: config(&[("accounts.2.removed", "true"), ("accounts.3.username", "C")]).into(),
        networks: vec![profile(
            "any",
            "0.0.0.0/0",
            &[("accounts.1.removed", "true")],
        )],
        ..Default::default()
    };
    let users = |local: &Config| {
        let c = layers::resolve(&defaults, &phone, None, local).config;
        c.accounts
            .items
            .iter()
            .map(|a| (a.index.unwrap(), a.username.clone().unwrap()))
            .collect::<Vec<_>>()
    };
    assert_eq!(users(&Config::default()), [(3, "C".to_string())]);
    // The local layer removes what the server provisions, and adds back
    // what the server removed.
    let local = config(&[("accounts.3.removed", "true"), ("accounts.2.username", "B")]);
    assert_eq!(users(&local), [(2, "B".to_string())]);
}

#[test]
fn locks_take_the_provisioned_value() {
    let defaults = config(&[("audio.handset_volume", "5")]);
    let phone = PhoneConfig {
        config: config(&[
            ("audio.ringer_volume", "3"),
            ("lines.1.hold", "true"),
            ("lines.2.hold", "true"),
        ])
        .into(),
        locked: locked(&[
            "audio.ringer_volume",
            "audio.handset_volume",
            "lines.2",
            "wifi.\"Home.Net\"",
            "no.such",
        ]),
        networks: vec![NetworkProfile {
            locked: locked(&["network"]),
            ..profile("any", "0.0.0.0/0", &[])
        }],
        ..Default::default()
    };
    let local = config(&[
        ("audio.ringer_volume", "9"),
        ("audio.handset_volume", "9"),
        ("audio.speaker_volume", "9"),
        ("lines.1.hold", "false"),
        ("lines.2.hold", "false"),
        ("lines.2.transfer", "false"),
        ("network.dhcp", "false"),
    ]);
    let r = layers::resolve(&defaults, &phone, None, &local);
    let get = |p: &str| r.config.get_path(p).unwrap();
    assert_eq!(get("audio.ringer_volume").as_deref(), Some("3"));
    // Locked with nothing provisioned: the default.
    assert_eq!(get("audio.handset_volume").as_deref(), Some("5"));
    assert_eq!(get("audio.speaker_volume").as_deref(), Some("9"));
    assert_eq!(get("lines.1.hold").as_deref(), Some("false"));
    // A locked item: none of its local settings apply.
    assert_eq!(get("lines.2.hold").as_deref(), Some("true"));
    assert_eq!(get("lines.2.transfer"), None);
    // The profile's lock.
    assert_eq!(get("network.dhcp"), None);

    assert!(r.is_locked("audio.ringer_volume"));
    assert!(r.is_locked("lines.2.transfer"));
    assert!(r.is_locked("lines.02.transfer"));
    assert!(r.is_locked("wifi.\"Home.Net\".passphrase"));
    assert!(!r.is_locked("wifi.Home"));
    assert!(r.is_locked("network.vlan.id"));
    assert!(!r.is_locked("lines.20.hold"));
    assert!(!r.is_locked("audio.speaker_volume"));
    assert_eq!(r.source("lines.2.hold"), Ok(Source::Provisioned));
    assert_eq!(r.source("audio.handset_volume"), Ok(Source::Default));
}

#[test]
fn paths() {
    let mut c = Config::default();
    assert_eq!(c.set_path("sip.udp_port", "x"), Err(PathError::BadValue));
    assert_eq!(c.set_path("sip.nonsense", "1"), Err(PathError::Unknown));
    assert_eq!(c.set_path("sip", "1"), Err(PathError::NotALeaf));
    assert_eq!(c.set_path("accounts", "1"), Err(PathError::NotALeaf));
    assert_eq!(c.set_path("codecs.0.name", "1"), Err(PathError::Unknown));
    for malformed in [
        "",
        "sip.",
        "wifi.\"Office",
        "wifi.\"Office\"x.hidden",
        "wifi.Off\"ice.hidden",
        "wifi.\"a\\b\".hidden",
    ] {
        assert_eq!(
            c.set_path(malformed, "1"),
            Err(PathError::Malformed),
            "{malformed}"
        );
    }
    assert_eq!(c.set_path("lines.x.hold", "1"), Err(PathError::Unknown));
    assert_eq!(c.set_path("lines.1.port", "2"), Err(PathError::Unknown));
    assert_eq!(c.set_path("lines.1", "1"), Err(PathError::NotALeaf));
    // A refused write leaves no empty message behind.
    assert_eq!(c, Config::default());

    c.set_path("sip.tls_enabled", "1").unwrap();
    c.set_path("logging.level", "LOG_LEVEL_DEBUG").unwrap();
    assert_eq!(
        c.set_path("logging.level", "debug"),
        Err(PathError::BadValue)
    );
    c.set_path("wifi.Office.passphrase", "correct horse")
        .unwrap();
    c.set_path("wifi.\"Home.Net\".passphrase", "battery staple")
        .unwrap();
    c.set_path(r#"wifi."say \"hi\" \\o/".hidden"#, "1").unwrap();
    c.set_path("lines.02.hold", "0").unwrap();
    assert_eq!(c.lines.items[0].port, Some(2));
    assert_eq!(c.wifi.networks[1].ssid.as_deref(), Some("Home.Net"));
    assert_eq!(c.wifi.networks[2].ssid.as_deref(), Some(r#"say "hi" \o/"#));
    let settings = c.settings();
    assert_eq!(
        settings,
        [
            ("sip.tls_enabled".to_string(), "true".to_string()),
            ("logging.level".into(), "LOG_LEVEL_DEBUG".into()),
            ("wifi.Office.passphrase".into(), "correct horse".into()),
            (
                "wifi.\"Home.Net\".passphrase".into(),
                "battery staple".into()
            ),
            (r#"wifi."say \"hi\" \\o/".hidden"#.into(), "true".into()),
            ("lines.2.hold".into(), "false".into()),
        ]
    );
    for (path, value) in &settings {
        assert_eq!(c.get_path(path).unwrap().as_ref(), Some(value), "{path}");
    }

    assert_eq!(c.get_path("lines.3.hold"), Ok(None));
    assert_eq!(c.get_path("lines.3.nonsense"), Err(PathError::Unknown));
    assert_eq!(c.get_path("display.wallpaper"), Err(PathError::NotALeaf));
    assert_eq!(
        c.clear_path("display.wallpaper.nonsense"),
        Err(PathError::Unknown)
    );
    c.clear_path("wifi.\"Home.Net\"").unwrap();
    assert_eq!(c.wifi.networks.len(), 2);
    c.clear_path("sip").unwrap();
    assert!(c.sip.is_unset());
}

#[test]
fn unknown_fields_survive_a_rewrite() {
    let mut newer = config(&[("audio.ringer_volume", "4")]).encode_to_vec();
    // Field 99 of Config, and field 99 of Audio (inside field 10), as a
    // newer schema might add them.
    newer.extend_from_slice(&[0x98, 0x06, 0x01]);
    newer.extend_from_slice(&[0x52, 0x03, 0x98, 0x06, 0x02]);
    let mut c = Config::decode_from_slice(&newer).unwrap();
    c.set_path("audio.handset_volume", "6").unwrap();
    let again = c.encode_to_vec();
    for unknown in [&[0x98, 0x06, 0x01][..], &[0x98, 0x06, 0x02][..]] {
        assert!(again.windows(3).any(|w| w == unknown), "{again:x?}");
    }
    let c = Config::decode_from_slice(&again).unwrap();
    assert_eq!(
        c.get_path("audio.ringer_volume").unwrap().as_deref(),
        Some("4")
    );
    assert_eq!(
        c.get_path("audio.handset_volume").unwrap().as_deref(),
        Some("6")
    );
}

#[test]
fn stock_table_round_trips() {
    for s in stock::SETTINGS {
        let samples: &[&str] = match s.conversion {
            Conversion::Text => &["some text"],
            Conversion::StaticDns(_) => &["192.0.2.53"],
            Conversion::Number | Conversion::UnsetIfNegative => &["7"],
            Conversion::Bool | Conversion::InvertedBool => &["1", "0"],
            Conversion::Netmask => &["255.255.255.0", "0.0.0.0", "255.255.255.255"],
            Conversion::Enum(spellings) => &spellings.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
        };
        for sample in samples {
            let mut c = Config::default();
            stock::apply(&mut c, s.id, sample).unwrap_or_else(|e| panic!("{}: {e}", s.id));
            assert_eq!(
                stock::render(&c),
                [(s.id, sample.to_string())],
                "{} = {sample}",
                s.id
            );
        }
    }
    let mut ids: Vec<_> = stock::SETTINGS.iter().map(|s| s.id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(
        ids.len(),
        stock::SETTINGS.len(),
        "an ID is in the table twice"
    );
    let mut paths: Vec<_> = stock::SETTINGS
        .iter()
        .map(|s| match s.conversion {
            Conversion::StaticDns(n) => (s.path, Some(n)),
            _ => (s.path, None),
        })
        .collect();
    paths.sort();
    paths.dedup();
    assert_eq!(
        paths.len(),
        stock::SETTINGS.len(),
        "a path is in the table twice"
    );
}

#[test]
fn stock_values() {
    let mut c = Config::default();
    stock::apply(&mut c, "network_secondary_dns_server", "192.0.2.2").unwrap();
    let dns = |c: &Config| c.get_path("network.static_ipv4.dns").unwrap();
    assert_eq!(dns(&c).as_deref(), Some(r#"["", "192.0.2.2"]"#));
    stock::apply(&mut c, "network_secondary_dns_server", "").unwrap();
    assert_eq!(dns(&c).as_deref(), Some("[]"));
    stock::apply(&mut c, "network_disable_arping", "yes").unwrap();
    assert_eq!(
        c.get_path("network.arp_probe").unwrap().as_deref(),
        Some("false")
    );
    stock::apply(&mut c, "network_vlan_discovery_mode", "lldp").unwrap();
    assert_eq!(
        c.get_path("network.vlan.discovery").unwrap().as_deref(),
        Some("VLAN_DISCOVERY_LLDP")
    );
    stock::apply(&mut c, "sip_qos", " 3 ").unwrap();
    assert_eq!(
        c.get_path("network.qos.sip_priority").unwrap().as_deref(),
        Some("3")
    );
    stock::apply(&mut c, "rtp_dscp_with_lldp_override", "40").unwrap();
    stock::apply(&mut c, "rtp_dscp_with_lldp_override", "-1").unwrap();
    assert_eq!(c.get_path("network.qos.rtp_dscp_lldp"), Ok(None));
    stock::apply(&mut c, "ntp_server", "").unwrap();
    assert_eq!(c.get_path("time.ntp_server"), Ok(None));

    assert_eq!(
        stock::apply(&mut c, "network_subnet_mask", "255.0.255.0"),
        Err(stock::StockError::BadValue)
    );
    assert_eq!(
        stock::apply(&mut c, "ringer_volume", "-2"),
        Err(stock::StockError::BadValue)
    );
    assert_eq!(
        stock::apply(&mut c, "lan_port_mode", "fast"),
        Err(stock::StockError::BadValue)
    );
    assert_eq!(
        stock::apply(&mut c, "keymap_softkey_state", "1"),
        Err(stock::StockError::UnknownId)
    );
}

#[test]
fn locked_change_finds_writes_under_a_lock() {
    let phone = PhoneConfig {
        locked: locked(&["codecs", "lines.2.hold", "wifi.\"Home.Net\""]),
        ..Default::default()
    };
    let r = layers::resolve(&Config::default(), &phone, None, &Config::default());
    let old = config(&[("lines.2.transfer", "true")]);
    let change = |paths: &[(&str, &str)]| {
        let mut new = old.clone();
        for (path, value) in paths {
            new.set_path(path, value).unwrap();
        }
        r.locked_change(&old, &new)
    };
    assert_eq!(
        change(&[("lines.2.transfer", "false"), ("lines.1.hold", "true")]),
        None
    );
    assert_eq!(
        change(&[("lines.02.hold", "true")]),
        Some("lines.2.hold".into())
    );
    assert_eq!(
        change(&[("wifi.\"Home.Net\".hidden", "true")]),
        Some("wifi.\"Home.Net\"".into())
    );
    let mut new = old.clone();
    new.codecs.get_or_insert_default();
    assert_eq!(r.locked_change(&old, &new), Some("codecs".into()));
}

#[test]
fn a_list_of_scalars_is_one_setting() {
    const DNS: &str = "network.static_ipv4.dns";
    let mut c = Config::default();
    for bad in ["", "10.0.0.1", "[10.0.0.1]", "[\"a\"] v: [\"b\"]", "{}"] {
        assert_eq!(c.set_path(DNS, bad), Err(PathError::BadValue), "{bad}");
    }
    assert_eq!(c, Config::default());
    assert_eq!(c.get_path(DNS), Ok(None));
    assert_eq!(
        c.set_path("network.static_ipv4.dns.0", "x"),
        Err(PathError::Unknown)
    );

    c.set_path(DNS, r#"["10.0.0.1",'a "b"\\']"#).unwrap();
    assert_eq!(c.network.static_ipv4.dns.items, ["10.0.0.1", r#"a "b"\"#]);
    let text = r#"["10.0.0.1", "a \"b\"\\"]"#;
    assert_eq!(c.get_path(DNS).unwrap().as_deref(), Some(text));
    assert_eq!(c.settings(), [(DNS.to_string(), text.to_string())]);

    let defaults = config(&[(DNS, r#"["10.0.0.1", "10.0.0.2"]"#)]);
    let phone = PhoneConfig {
        config: config(&[(DNS, "[]")]).into(),
        locked: locked(&["network.static_ipv4.dns"]),
        ..Default::default()
    };
    let local = config(&[(DNS, r#"["10.0.0.3"]"#)]);
    let r = layers::resolve(&defaults, &phone, None, &local);
    assert!(r.config.network.static_ipv4.dns.items.is_empty());
    assert_eq!(r.source(DNS), Ok(Source::Provisioned));
    assert!(r.is_locked(DNS));
    let new = config(&[(DNS, r#"["10.0.0.4"]"#)]);
    assert_eq!(r.locked_change(&Config::default(), &new), Some(DNS.into()));

    let r = layers::resolve(&defaults, &PhoneConfig::default(), None, &local);
    assert_eq!(
        r.config.get_path(DNS).unwrap().as_deref(),
        Some(r#"["10.0.0.3"]"#)
    );
    assert_eq!(r.source(DNS), Ok(Source::Local));
}
