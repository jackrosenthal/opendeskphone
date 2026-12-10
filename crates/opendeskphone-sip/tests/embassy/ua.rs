//! The user agent against a scripted peer over loopback sockets.  One test
//! walks through the scenarios in order, because rsipstack keeps its
//! spawner and connectors in process globals.

mod common;

use common::*;
use opendeskphone_sip::{
    AccountConfig, AccountId, CallEvent, CallId, Codec, Dial, EndCause, Incoming, Media,
    MediaOffer, OutMessage, SrtpMode, Transport, UaEvent,
};
use std::io::{Read, Write};

fn account(id: u8, peer_port: u16) -> AccountConfig {
    let mut a = AccountConfig::new(AccountId(id), "100", "secret", "127.0.0.1");
    a.display_name = "Line One".into();
    a.primary.port = peer_port;
    a.primary.expires_secs = 120;
    a.mwi_subscribe = false;
    a
}

fn offer(port: u16) -> MediaOffer {
    MediaOffer {
        local_rtp: format!("127.0.0.1:{port}").parse().unwrap(),
        codecs: vec![Codec::Pcmu, Codec::Pcma],
        ptime_ms: 20,
        t38: true,
    }
}

#[track_caller]
fn call_event(h: &Harness, id: CallId) -> CallEvent {
    match h.event() {
        UaEvent::Call(i, e) if i == id => e,
        e => panic!("expected an event of call {id:?}, got {e:?}"),
    }
}

#[track_caller]
fn answered(h: &Harness, id: CallId) -> Media {
    match call_event(h, id) {
        CallEvent::Answered { media, .. } => media,
        e => panic!("expected Answered, got {e:?}"),
    }
}

#[track_caller]
fn incoming(h: &Harness) -> Box<Incoming> {
    match h.event() {
        UaEvent::Incoming(i) => i,
        e => panic!("expected Incoming, got {e:?}"),
    }
}

#[track_caller]
fn ringing(h: &Harness, id: CallId) {
    match call_event(h, id) {
        CallEvent::Progress {
            media: None,
            early_media: false,
            ..
        } => {}
        e => panic!("expected ringing, got {e:?}"),
    }
}

#[track_caller]
fn registered(h: &Harness, account: AccountId, expires: u32) {
    let mut e = h.event();
    if e == (UaEvent::Registering { account }) {
        e = h.event();
    }
    assert_eq!(
        e,
        UaEvent::Registered {
            account,
            alternate: false,
            expires
        }
    );
}

#[track_caller]
/// The media after an offer and answer, past the hold state.
fn media(h: &Harness, id: CallId) -> Media {
    loop {
        match call_event(h, id) {
            CallEvent::Hold { .. } => {}
            CallEvent::Media(m) => return m,
            e => panic!("expected Media, got {e:?}"),
        }
    }
}

fn check_digest(value: &str, method: &str, nonce: &str) {
    let uri = digest_param(value, "uri").unwrap();
    assert_eq!(digest_param(value, "username"), Some("100"));
    assert_eq!(
        digest_param(value, "response").unwrap(),
        digest("100", "pbx", "secret", method, uri, nonce)
    );
}

fn incoming_invite(
    peer: &Peer,
    ua_port: u16,
    call_id: &str,
    tag: &str,
    extra: &str,
    body: &str,
) -> String {
    format!(
        "INVITE sip:100@127.0.0.1:{ua_port} SIP/2.0\r\nVia: {}\r\nMax-Forwards: 70\r\n\
         From: \"Front Desk\" <sip:300@127.0.0.1>;tag={tag}\r\nTo: <sip:100@127.0.0.1>\r\n\
         Call-ID: {call_id}\r\nCSeq: 1 INVITE\r\nContact: {}\r\n{extra}\
         Content-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}",
        peer.via(),
        peer.contact("300"),
        body.len()
    )
}

/// An incoming call that the UA answers; returns the call, the 200, and
/// the peer's dialog.
fn answered_incoming(
    h: &Harness,
    peer: &Peer,
    call_id: &str,
    tag: &str,
    rtp: u16,
) -> (CallId, PeerDialog) {
    let inv = incoming_invite(
        peer,
        h.port,
        call_id,
        tag,
        "",
        &sdp(22000, "PCMU telephone-event", ""),
    );
    peer.send(&inv);
    let call = incoming(h).call;
    assert!(
        h.with(move |ua| ua.answer(call, offer(rtp)))
            .unwrap()
            .is_some()
    );
    let ok = final_response(peer, "INVITE");
    assert_eq!(ok.status(), Some(200));
    let mut dlg = PeerDialog::from_uac(&ok);
    peer.send(&dlg.request(peer, "ACK", &[], ""));
    (call, dlg)
}

/// An outgoing call to `user` that the peer answers; returns the call and
/// the peer's dialog.
fn answered_outgoing(
    h: &Harness,
    peer: &Peer,
    user: &'static str,
    rtp: u16,
) -> (CallId, PeerDialog) {
    let id = h.call(AccountId(0), user, offer(rtp)).unwrap();
    let inv = peer.recv_req("INVITE");
    let ok = inv.reply(
        200,
        "OK",
        &[
            ("Contact", &peer.contact(user)),
            ("Content-Type", "application/sdp"),
        ],
        &sdp(23000, "PCMU telephone-event", ""),
    );
    peer.send(&ok);
    peer.recv_req("ACK");
    answered(h, id);
    (id, PeerDialog::from_uas(&inv, &Msg::parse(&ok)))
}

fn final_response(peer: &Peer, method: &str) -> Msg {
    loop {
        let r = peer.recv_resp(method);
        if r.status().unwrap() >= 200 {
            return r;
        }
    }
}

fn register_over_stream(
    h: &Harness,
    index: AccountId,
    transport: Transport,
    host: &str,
) -> std::net::TcpStream {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut cfg = account(index.0, port);
    cfg.primary.transport = transport;
    cfg.primary.server = host.into();
    h.set_account(cfg);
    let (mut s, _) = listener.accept().unwrap();
    s.set_read_timeout(Some(WAIT)).unwrap();
    let mut buf = Vec::new();
    let reg = loop {
        let mut chunk = [0u8; 4096];
        let n = s.read(&mut chunk).unwrap();
        assert!(n > 0, "the stream closed");
        buf.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&buf);
        if text.contains("\r\n\r\n") {
            break Msg::parse(&text);
        }
    };
    assert_eq!(reg.method(), "REGISTER");
    let token = match transport {
        Transport::Tcp => "SIP/2.0/TCP",
        _ => "SIP/2.0/TLS",
    };
    assert!(reg.header("Via").unwrap().starts_with(token), "{reg:?}");
    let contact = reg.header("Contact").unwrap().to_string();
    let ok = reg.reply(
        200,
        "OK",
        &[("Contact", &format!("{contact};expires=60"))],
        "",
    );
    s.write_all(ok.as_bytes()).unwrap();
    registered(h, index, 60);
    s
}

#[test]
fn scripted_peer() {
    let h = Harness::start();
    let peer = Peer::new(h.port);
    let pp = peer.port();

    // Registration: the first REGISTER is lost, then challenged.
    h.set_account(account(0, pp));
    let lost = peer.recv_req("REGISTER");
    let reg = peer.recv_req("REGISTER");
    assert_eq!(lost.header("Via"), reg.header("Via"), "a retransmission");
    peer.send(&reg.reply(
        401,
        "Unauthorized",
        &[(
            "WWW-Authenticate",
            r#"Digest realm="pbx", nonce="n1", algorithm=MD5"#,
        )],
        "",
    ));
    let reg = peer.recv_req("REGISTER");
    check_digest(reg.header("Authorization").unwrap(), "REGISTER", "n1");
    let contact = reg.header("Contact").unwrap().to_string();
    peer.send(&reg.reply(
        200,
        "OK",
        &[("Contact", &format!("{contact};expires=120"))],
        "",
    ));
    registered(&h, AccountId(0), 120);
    assert!(h.with(|ua| ua.account(AccountId(0)).unwrap().registered));

    // An outgoing call: the INVITE is lost once and challenged, then rings
    // and is answered.
    let id = h.call(AccountId(0), "200", offer(16384)).unwrap();
    let lost = peer.recv_req("INVITE");
    let inv = peer.recv_req("INVITE");
    assert_eq!(lost.header("Via"), inv.header("Via"), "a retransmission");
    assert!(
        inv.body.contains("m=audio 16384 RTP/AVP 0 8 101"),
        "{}",
        inv.body
    );
    assert_eq!(inv.uri(), "sip:200@127.0.0.1");
    assert!(inv.header("From").unwrap().contains("\"Line One\""));
    peer.send(&inv.reply(
        407,
        "Proxy Authentication Required",
        &[("Proxy-Authenticate", r#"Digest realm="pbx", nonce="n2""#)],
        "",
    ));
    peer.recv_req("ACK");
    let inv = peer.recv_req("INVITE");
    check_digest(inv.header("Proxy-Authorization").unwrap(), "INVITE", "n2");
    peer.send(&inv.reply(100, "Trying", &[], ""));
    peer.send(&inv.reply(180, "Ringing", &[("Contact", &peer.contact("200"))], ""));
    ringing(&h, id);
    let ok = inv.reply(
        200,
        "OK",
        &[
            ("Contact", &peer.contact("200")),
            ("Content-Type", "application/sdp"),
        ],
        &sdp(20000, "PCMA PCMU telephone-event", ""),
    );
    peer.send(&ok);
    peer.recv_req("ACK");
    let m = answered(&h, id);
    assert_eq!((m.codec, m.tx_pt), (Codec::Pcma, 8));
    assert_eq!(m.remote_rtp, "127.0.0.1:20000".parse().unwrap());
    assert_eq!(m.telephone_event_tx_pt, Some(101));
    assert!(m.send && m.recv);
    let mut out = PeerDialog::from_uas(&inv, &Msg::parse(&ok));

    // Hold and resume.
    h.with(move |ua| ua.hold(id)).unwrap();
    let re = peer.recv_req("INVITE");
    assert!(re.body.contains("a=sendonly"), "{}", re.body);
    peer.send(&re.reply(
        200,
        "OK",
        &[
            ("Contact", &peer.contact("200")),
            ("Content-Type", "application/sdp"),
        ],
        &sdp(20000, "PCMA telephone-event", "a=recvonly\r\n"),
    ));
    peer.recv_req("ACK");
    let m = media(&h, id);
    assert!(!m.send && !m.recv, "{m:?}");
    h.with(move |ua| ua.resume(id)).unwrap();
    let re = peer.recv_req("INVITE");
    assert!(re.body.contains("a=sendrecv"), "{}", re.body);
    peer.send(&re.reply(
        200,
        "OK",
        &[
            ("Contact", &peer.contact("200")),
            ("Content-Type", "application/sdp"),
        ],
        &sdp(20000, "PCMA telephone-event", ""),
    ));
    peer.recv_req("ACK");
    let m = media(&h, id);
    assert!(m.send && m.recv);

    // The peer switches the call to T.38.
    let t38 = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=peer\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\n\
               m=image 21000 udptl t38\r\na=T38FaxVersion:0\r\na=T38MaxBitRate:14400\r\n\
               a=T38FaxRateManagement:transferredTCF\r\na=T38FaxMaxDatagram:200\r\na=T38FaxUdpEC:t38UDPRedundancy\r\n";
    peer.send(&out.request(&peer, "INVITE", &[("Content-Type", "application/sdp")], t38));
    let ok = peer.recv_resp("INVITE");
    assert_eq!(ok.status(), Some(200));
    assert!(ok.body.contains("m=image 16384 udptl t38"), "{}", ok.body);
    peer.send(&out.request(&peer, "ACK", &[], ""));
    match call_event(&h, id) {
        CallEvent::T38(t) => {
            assert_eq!(t.remote, "127.0.0.1:21000".parse().unwrap());
            assert_eq!(t.max_datagram, 200);
        }
        e => panic!("expected T38, got {e:?}"),
    }

    // Back to audio after the fax.
    peer.send(&out.request(
        &peer,
        "INVITE",
        &[("Content-Type", "application/sdp")],
        &sdp(20000, "PCMA telephone-event", ""),
    ));
    assert_eq!(peer.recv_resp("INVITE").status(), Some(200));
    peer.send(&out.request(&peer, "ACK", &[], ""));
    assert_eq!(media(&h, id).codec, Codec::Pcma);

    // Our switch to T.38: refused, then accepted.
    h.with(move |ua| ua.request_t38(id)).unwrap();
    let re = peer.recv_req("INVITE");
    assert!(
        re.body.contains("m=image 16384 udptl t38\r\n"),
        "{}",
        re.body
    );
    assert!(
        re.body
            .contains("a=T38FaxRateManagement:transferredTCF\r\n")
    );
    peer.send(&re.reply(488, "Not Acceptable Here", &[], ""));
    assert_eq!(call_event(&h, id), CallEvent::T38Refused(488));
    h.with(move |ua| ua.request_t38(id)).unwrap();
    let re = peer.recv_req("INVITE");
    let answer = t38.replace("T38FaxMaxDatagram:200", "T38FaxMaxDatagram:300");
    peer.send(&re.reply(
        200,
        "OK",
        &[
            ("Contact", &peer.contact("200")),
            ("Content-Type", "application/sdp"),
        ],
        &answer,
    ));
    peer.recv_req("ACK");
    match call_event(&h, id) {
        CallEvent::T38(t) => {
            assert_eq!(t.remote, "127.0.0.1:21000".parse().unwrap());
            assert_eq!(t.max_datagram, 300);
        }
        e => panic!("expected T38, got {e:?}"),
    }
    // A peer that relays only with localTCF gets a refusal.
    peer.send(&out.request(
        &peer,
        "INVITE",
        &[("Content-Type", "application/sdp")],
        &t38.replace("transferredTCF", "localTCF"),
    ));
    assert_eq!(peer.recv_resp("INVITE").status(), Some(488));
    peer.send(&out.request(&peer, "ACK", &[], ""));
    // The peer ends the fax by closing the T.38 stream and offering no
    // other: the call stays up with no media.
    let closed = "v=0\r\no=- 1 3 IN IP4 127.0.0.1\r\ns=peer\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\n\
                  m=image 0 udptl t38\r\n";
    peer.send(&out.request(
        &peer,
        "INVITE",
        &[("Content-Type", "application/sdp")],
        closed,
    ));
    let ok = peer.recv_resp("INVITE");
    assert_eq!(ok.status(), Some(200));
    assert!(
        ok.body.ends_with("t=0 0\r\nm=image 0 udptl t38\r\n"),
        "{}",
        ok.body
    );
    peer.send(&out.request(&peer, "ACK", &[], ""));
    let m = media(&h, id);
    assert!(!m.send && !m.recv, "{m:?}");

    // We hang up.
    h.with(move |ua| ua.hangup(id)).unwrap();
    let bye = peer.recv_req("BYE");
    peer.send(&bye.reply(200, "OK", &[], ""));

    // An incoming call with caller ID and a session timer.
    let body = sdp(22000, "PCMA PCMU telephone-event", "");
    peer.send(&incoming_invite(
        &peer,
        h.port,
        "in1@peer",
        "caller1",
        "P-Asserted-Identity: \"Alice\" <sip:5551234@127.0.0.1>\r\nSupported: timer\r\nSession-Expires: 120\r\n",
        &body,
    ));
    let inc = incoming(&h);
    assert_eq!((inc.account, inc.replaces), (AccountId(0), None));
    assert_eq!(
        (inc.caller.name.as_str(), inc.caller.number.as_str()),
        ("Alice", "5551234")
    );
    let call = inc.call;
    h.with(move |ua| ua.ring(call)).unwrap();
    loop {
        let r = peer.recv_resp("INVITE");
        if r.status() == Some(180) {
            break;
        }
    }
    let m = h
        .with(move |ua| ua.answer(call, offer(16386)))
        .unwrap()
        .unwrap();
    assert_eq!(m.codec, Codec::Pcmu, "our preference wins");
    let ok = peer.recv_resp("INVITE");
    assert_eq!(ok.status(), Some(200));
    assert!(
        ok.body.contains("m=audio 16386 RTP/AVP 0 101"),
        "{}",
        ok.body
    );
    assert_eq!(ok.header("Session-Expires"), Some("120;refresher=uac"));
    let mut inc = PeerDialog::from_uac(&ok);
    peer.send(&inc.request(&peer, "ACK", &[], ""));

    // The peer holds.
    peer.send(&inc.request(
        &peer,
        "INVITE",
        &[("Content-Type", "application/sdp")],
        &sdp(22000, "PCMU telephone-event", "a=sendonly\r\n"),
    ));
    let ok = peer.recv_resp("INVITE");
    assert!(ok.body.contains("a=recvonly"), "{}", ok.body);
    peer.send(&inc.request(&peer, "ACK", &[], ""));
    let m = media(&h, call);
    assert!(!m.send && m.recv);
    // The same offer again, as a session refresh: no news.
    peer.send(&inc.request(
        &peer,
        "INVITE",
        &[("Content-Type", "application/sdp")],
        &sdp(22000, "PCMU telephone-event", "a=sendonly\r\n"),
    ));
    assert_eq!(final_response(&peer, "INVITE").status(), Some(200));
    peer.send(&inc.request(&peer, "ACK", &[], ""));
    h.no_event();

    // The peer transfers us (REFER): we call the target and report.
    peer.send(&inc.request(
        &peer,
        "REFER",
        &[
            ("Refer-To", &format!("<sip:400@127.0.0.1:{pp}>")),
            ("Referred-By", "<sip:300@127.0.0.1>"),
        ],
        "",
    ));
    assert_eq!(peer.recv_resp("REFER").status(), Some(202));
    let (target, referred_by) = match call_event(&h, call) {
        CallEvent::Referred {
            target,
            replaces: None,
            referred_by,
        } => (target, referred_by),
        e => panic!("expected Referred, got {e:?}"),
    };
    assert_eq!(target, format!("sip:400@127.0.0.1:{pp}"));
    let mut dial = Dial::new(AccountId(0), target, offer(16388));
    dial.referred_by = referred_by;
    dial.refer_from = Some(call);
    let new = h.dial(dial).unwrap();
    let (mut notifies, mut invite) = (Vec::new(), None);
    while invite.is_none() || notifies.is_empty() {
        let m = peer.recv();
        match m.method() {
            "NOTIFY" => {
                peer.send(&m.reply(200, "OK", &[], ""));
                notifies.push(m);
            }
            "INVITE" => invite = Some(m),
            _ => {}
        }
    }
    assert!(
        notifies[0].body.starts_with("SIP/2.0 100"),
        "{}",
        notifies[0].body
    );
    let inv = invite.unwrap();
    assert_eq!(inv.uri(), format!("sip:400@127.0.0.1:{pp}"));
    assert_eq!(inv.header("Referred-By"), Some("<sip:300@127.0.0.1>"));
    let ok = inv.reply(
        200,
        "OK",
        &[
            ("Contact", &peer.contact("400")),
            ("Content-Type", "application/sdp"),
        ],
        &sdp(24000, "PCMU telephone-event", ""),
    );
    peer.send(&ok);
    let mut to400 = PeerDialog::from_uas(&inv, &Msg::parse(&ok));
    let notify = loop {
        let m = peer.recv();
        if m.method() == "NOTIFY" {
            peer.send(&m.reply(200, "OK", &[], ""));
            break m;
        }
    };
    assert!(notify.body.starts_with("SIP/2.0 200"), "{}", notify.body);
    assert!(
        notify
            .header("Subscription-State")
            .unwrap()
            .starts_with("terminated")
    );
    answered(&h, new);
    // The transferor ends the old call.
    peer.send(&inc.request(&peer, "BYE", &[], ""));
    assert_eq!(peer.recv_resp("BYE").status(), Some(200));
    assert_eq!(
        call_event(&h, call),
        CallEvent::Ended(EndCause::RemoteHangup)
    );

    // We transfer the new call (blind).
    h.with(move |ua| ua.transfer(new, "500")).unwrap();
    let refer = peer.recv_req("REFER");
    assert_eq!(refer.header("Refer-To"), Some("<sip:500@127.0.0.1>"));
    peer.send(&refer.reply(202, "Accepted", &[], ""));
    peer.send(&to400.request(
        &peer,
        "NOTIFY",
        &[
            ("Event", "refer"),
            ("Subscription-State", "terminated;reason=noresource"),
            ("Content-Type", "message/sipfrag"),
        ],
        "SIP/2.0 200 OK\r\n",
    ));
    assert_eq!(peer.recv_resp("NOTIFY").status(), Some(200));
    assert_eq!(call_event(&h, new), CallEvent::Ended(EndCause::Transferred));
    let bye = peer.recv_req("BYE");
    peer.send(&bye.reply(200, "OK", &[], ""));

    // The caller cancels.
    let inv = incoming_invite(
        &peer,
        h.port,
        "in2@peer",
        "caller2",
        "",
        &sdp(22000, "PCMU", ""),
    );
    peer.send(&inv);
    let call = incoming(&h).call;
    let invite = Msg::parse(&inv);
    let cancel = format!(
        "CANCEL {} SIP/2.0\r\nVia: {}\r\nMax-Forwards: 70\r\nFrom: {}\r\nTo: {}\r\nCall-ID: in2@peer\r\nCSeq: 1 CANCEL\r\nContent-Length: 0\r\n\r\n",
        invite.uri(),
        invite.header("Via").unwrap(),
        invite.header("From").unwrap(),
        invite.header("To").unwrap(),
    );
    peer.send(&cancel);
    let (mut c200, mut i487) = (None, None);
    while c200.is_none() || i487.is_none() {
        let m = peer.recv();
        match (m.cseq().1.as_str(), m.status()) {
            ("CANCEL", Some(200)) => c200 = Some(m),
            ("INVITE", Some(487)) => i487 = Some(m),
            _ => {}
        }
    }
    let i487 = i487.unwrap();
    peer.send(&format!(
        "ACK {} SIP/2.0\r\nVia: {}\r\nMax-Forwards: 70\r\nFrom: {}\r\nTo: {}\r\nCall-ID: in2@peer\r\nCSeq: 1 ACK\r\nContent-Length: 0\r\n\r\n",
        invite.uri(),
        invite.header("Via").unwrap(),
        invite.header("From").unwrap(),
        i487.header("To").unwrap(),
    ));
    assert_eq!(
        call_event(&h, call),
        CallEvent::Ended(EndCause::Canceled {
            answered_elsewhere: false
        })
    );

    // We cancel.
    let id = h.call(AccountId(0), "600", offer(16388)).unwrap();
    let inv = peer.recv_req("INVITE");
    peer.send(&inv.reply(180, "Ringing", &[("Contact", &peer.contact("600"))], ""));
    ringing(&h, id);
    h.with(move |ua| ua.hangup(id)).unwrap();
    let cancel = peer.recv_req("CANCEL");
    peer.send(&cancel.reply(200, "OK", &[], ""));
    peer.send(&inv.reply(487, "Request Terminated", &[], ""));
    peer.recv_req("ACK");

    // A refused call.
    peer.send(&incoming_invite(
        &peer,
        h.port,
        "in3@peer",
        "caller3",
        "",
        &sdp(22000, "PCMU", ""),
    ));
    let call = incoming(&h).call;
    h.with(move |ua| ua.reject(call, 486)).unwrap();
    let busy = loop {
        let r = peer.recv_resp("INVITE");
        if r.status() != Some(100) {
            break r;
        }
    };
    assert_eq!(busy.status(), Some(486));

    // MESSAGE out and in.
    let (tx, rx) = std::sync::mpsc::channel();
    let msg = OutMessage {
        account: None,
        to: format!("sip:proxy@127.0.0.1:{pp}"),
        from_user: Some("000fd3aabbcc".into()),
        headers: vec![("X-Digium-AppServer-Handshake".into(), "1".into())],
        content_type: String::new(),
        body: b"hello".to_vec(),
    };
    h.with(move |ua| {
        ua.send_message(msg, move |r| {
            let _ = tx.send(r);
        })
    });
    let m = peer.recv_req("MESSAGE");
    assert!(
        m.header("From")
            .unwrap()
            .contains("sip:000fd3aabbcc@127.0.0.1")
    );
    assert_eq!(m.header("X-Digium-AppServer-Handshake"), Some("1"));
    assert_eq!(m.header("Content-Type"), Some("text/plain"));
    assert_eq!(m.body, "hello");
    peer.send(&m.reply(200, "OK", &[], ""));
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), Ok(200));
    peer.send(&format!(
        "MESSAGE sip:000fd3aabbcc@127.0.0.1:{} SIP/2.0\r\nVia: {}\r\nMax-Forwards: 70\r\n\
         From: <sip:proxy@127.0.0.1>;tag=m1\r\nTo: <sip:000fd3aabbcc@127.0.0.1>\r\nCall-ID: msg1@peer\r\n\
         CSeq: 1 MESSAGE\r\nX-Digium-AppServer-Ping: 1\r\nContent-Type: text/plain\r\nContent-Length: 4\r\n\r\nping",
        h.port,
        peer.via()
    ));
    assert_eq!(peer.recv_resp("MESSAGE").status(), Some(200));
    let m = h.messages.recv_timeout(WAIT).unwrap();
    assert_eq!(m.body, b"ping");
    assert_eq!(m.from_uri, "sip:proxy@127.0.0.1");
    assert!(
        m.headers
            .iter()
            .any(|(k, v)| k == "X-Digium-AppServer-Ping" && v == "1")
    );

    // An INVITE with Replaces takes over an answered call.
    let (old, mut old_dlg) = answered_incoming(&h, &peer, "in4@peer", "caller4", 16390);
    let ua_tag = Msg::tag(&old_dlg.remote).unwrap().to_string();
    let replaces = format!("Replaces: in4@peer;to-tag={ua_tag};from-tag=caller4\r\n");
    peer.send(&incoming_invite(
        &peer,
        h.port,
        "in5@peer",
        "caller5",
        &replaces,
        &sdp(22000, "PCMU", ""),
    ));
    let inc = incoming(&h);
    assert_eq!(inc.replaces, Some(old));
    let call = inc.call;
    assert!(
        h.with(move |ua| ua.answer(call, offer(16390)))
            .unwrap()
            .is_some()
    );
    assert_eq!(call_event(&h, old), CallEvent::Ended(EndCause::Transferred));
    let (mut bye, mut ok) = (None, None);
    while bye.is_none() || ok.is_none() {
        let m = peer.recv();
        if m.method() == "BYE" {
            peer.send(&m.reply(200, "OK", &[], ""));
            bye = Some(m);
        } else if m.status() == Some(200) && m.cseq().1 == "INVITE" {
            ok = Some(m);
        }
    }
    assert_eq!(bye.unwrap().header("Call-ID"), Some("in4@peer"));
    let mut new_dlg = PeerDialog::from_uac(&ok.unwrap());
    peer.send(&new_dlg.request(&peer, "ACK", &[], ""));
    let _ = &mut old_dlg;
    peer.send(&new_dlg.request(&peer, "BYE", &[], ""));
    assert_eq!(peer.recv_resp("BYE").status(), Some(200));
    assert_eq!(
        call_event(&h, call),
        CallEvent::Ended(EndCause::RemoteHangup)
    );

    // Attended transfer: the peer of one call is asked to replace the
    // other.
    let (x, mut x_dlg) = answered_outgoing(&h, &peer, "700", 16392);
    let (y, y_dlg) = answered_outgoing(&h, &peer, "800", 16394);
    h.with(move |ua| ua.transfer_attended(x, y)).unwrap();
    let refer = peer.recv_req("REFER");
    let to = refer.header("Refer-To").unwrap();
    let y_ua_tag = Msg::tag(&y_dlg.remote).unwrap();
    let y_peer_tag = Msg::tag(&y_dlg.local).unwrap();
    assert!(
        to.contains(&format!(
            "?Replaces={}%3Bto-tag%3D{y_peer_tag}%3Bfrom-tag%3D{y_ua_tag}>",
            y_dlg.call_id.replace('@', "%40")
        )),
        "{to}"
    );
    peer.send(&refer.reply(202, "Accepted", &[], ""));
    peer.send(&x_dlg.request(
        &peer,
        "NOTIFY",
        &[
            ("Event", "refer"),
            ("Subscription-State", "terminated;reason=noresource"),
            ("Content-Type", "message/sipfrag"),
        ],
        "SIP/2.0 200 OK\r\n",
    ));
    assert_eq!(call_event(&h, x), CallEvent::Ended(EndCause::Transferred));
    assert_eq!(call_event(&h, y), CallEvent::Ended(EndCause::Transferred));
    let mut byes = 0;
    while byes < 2 {
        let m = peer.recv();
        if m.method() == "BYE" {
            peer.send(&m.reply(200, "OK", &[], ""));
            byes += 1;
        }
    }

    // SRTP, offered and agreed.
    let mut cfg = account(0, pp);
    cfg.primary.srtp = SrtpMode::Required;
    h.set_account(cfg);
    // The changed account un-registers the old binding and registers anew.
    let mut expires = Vec::new();
    for _ in 0..2 {
        let reg = peer.recv_req("REGISTER");
        expires.push(reg.header("Expires").map(str::to_string));
        let contact = reg.header("Contact").unwrap().to_string();
        peer.send(&reg.reply(
            200,
            "OK",
            &[("Contact", &format!("{contact};expires=120"))],
            "",
        ));
    }
    assert!(expires.contains(&Some("0".into())), "{expires:?}");
    registered(&h, AccountId(0), 120);
    let id = h.call(AccountId(0), "900", offer(16396)).unwrap();
    let inv = peer.recv_req("INVITE");
    assert!(inv.body.contains("RTP/SAVP"), "{}", inv.body);
    let key = inv
        .body
        .lines()
        .find_map(|l| l.strip_prefix("a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:"))
        .unwrap()
        .to_string();
    let answer = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=peer\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio 25000 RTP/SAVP 0\r\n\
         a=rtpmap:0 PCMU/8000\r\na=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:WVNfX19zZW1jdGwgKCkgewkyMjA7fQp9CnVubGVz\r\n";
    peer.send(&inv.reply(
        200,
        "OK",
        &[
            ("Contact", &peer.contact("900")),
            ("Content-Type", "application/sdp"),
        ],
        answer,
    ));
    peer.recv_req("ACK");
    let m = answered(&h, id);
    let keys = m.srtp.expect("SRTP keys");
    assert_eq!(keys.rx[..4], *b"YS__");
    assert_eq!(
        base64_encode(&keys.tx),
        key.trim(),
        "we send with the key we offered"
    );
    h.with(move |ua| ua.hangup(id)).unwrap();
    let bye = peer.recv_req("BYE");
    peer.send(&bye.reply(200, "OK", &[], ""));

    // Registration over TCP and over TLS, whose connections the user
    // agent keeps open.
    let done = h.spawn(|ua| async move {
        let mut c = ua.config();
        c.stream_keepalive_secs = 1;
        ua.reconfigure(c).await
    });
    done.recv_timeout(WAIT).expect("reconfigured");
    let mut s = register_over_stream(&h, AccountId(1), Transport::Tcp, "127.0.0.1");
    let mut ping = [0u8; 4];
    s.read_exact(&mut ping).unwrap();
    assert_eq!(&ping, b"\r\n\r\n");
    let _tls = register_over_stream(&h, AccountId(2), Transport::Tls, "pbx.test");
    assert_eq!(*TLS_SERVER_NAME.lock().unwrap(), "pbx.test");

    h.no_event();
}

fn base64_encode(b: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &x)| n | (x as u32) << (16 - 8 * i));
        for i in 0..4 {
            if i <= c.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}
