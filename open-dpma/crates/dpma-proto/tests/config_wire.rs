use buffa::Message as _;
use dpma_proto::config::wire::{self, WireError};
use dpma_proto::config::*;
use dpma_proto::headers as h;
use dpma_proto::message::{Collector, Incoming, Outgoing, Request, SendContext, Sender};

const PASSWORD: &[u8] = b"0123456789abcdef";

/// `out` as a phone receives it: encrypted, chunked, reassembled, and
/// decrypted.
fn deliver(out: &Outgoing) -> Incoming {
    let ctx = SendContext {
        password: PASSWORD,
        session_id: b"9999",
        origination_network: b"",
        chain_certificate: false,
    };
    let mut c = Collector::new();
    for m in out.encode(&ctx).unwrap() {
        c.add(m, ());
    }
    c.decode(Sender::Server, Some(PASSWORD)).unwrap()
}

fn config_response(body: Vec<u8>, format: &str) -> Outgoing {
    Outgoing {
        id: b"7".to_vec(),
        response_type: b"ConfigResponse".to_vec(),
        body,
        config_format: format.as_bytes().to_vec(),
        ..Default::default()
    }
}

#[test]
fn server_picks_the_first_known_format() {
    let mut request = Request::default();
    wire::advertise(&mut request);
    let (name, value) = &request.headers[0];
    assert_eq!(name, h::CONFIG_FORMAT);
    assert_eq!(wire::choose(value), Some(wire::V1));
    assert_eq!(
        wire::choose(b"opendeskphone.config.v9, opendeskphone.config.v1"),
        Some(wire::V1)
    );
    assert_eq!(wire::choose(b"opendeskphone.config.v9"), None);
    assert_eq!(wire::choose(b""), None);
}

#[test]
fn phone_config_survives_the_wire() {
    let mut config = Config::default();
    for (path, value) in [
        ("time.time_zone", "America/Denver"),
        ("sip.udp_port", "5060"),
        ("audio.ringer_volume", "0"),
    ] {
        config.set_path(path, value).unwrap();
    }
    let phone = PhoneConfig {
        config: config.into(),
        networks: vec![NetworkProfile {
            id: "office".into(),
            cidr: "10.0.0.0/8".into(),
            ..Default::default()
        }],
        locked: vec![LockedPath {
            path: "audio".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    // Long enough for several chunks, with NUL bytes in the encoding.
    let mut big = phone.clone();
    big.networks.extend((0..200).map(|i| NetworkProfile {
        id: format!("n{i}"),
        ..Default::default()
    }));
    for p in [phone, big] {
        let bytes = p.encode_to_vec();
        let reply = deliver(&config_response(bytes, wire::V1));
        assert_eq!(wire::decode_phone_config(&reply), Ok(p));
    }
}

#[test]
fn empty_message_survives_the_wire() {
    let reply = deliver(&config_response(Vec::new(), wire::V1));
    assert_eq!(
        wire::decode_contact_list(&reply),
        Ok(ContactList::default())
    );
}

#[test]
fn reply_without_the_echo_is_not_read() {
    let reply = deliver(&config_response(b"<config>\n</config>\n".to_vec(), ""));
    assert_eq!(wire::decode_phone_config(&reply), Err(WireError::NotServed));
    let reply = deliver(&config_response(Vec::new(), "opendeskphone.config.v9"));
    assert_eq!(wire::served(&reply), Err(WireError::NotServed));
}

#[test]
fn refusal_comes_before_the_format() {
    let mut out = config_response(Vec::new(), "");
    out.error = -192;
    let reply = deliver(&out);
    assert_eq!(
        wire::decode_phone_config(&reply),
        Err(WireError::Refused(-192))
    );
}

#[test]
fn garbage_is_undecodable() {
    let reply = deliver(&config_response(vec![0xff; 3], wire::V1));
    assert!(matches!(
        wire::decode_phone_config(&reply),
        Err(WireError::Undecodable(_))
    ));
}
