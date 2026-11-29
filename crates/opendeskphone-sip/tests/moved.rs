//! A phone whose address changes under a registration and a call, against
//! a hand-written UDP registrar and peer.

mod common;

use common::{Msg, Server, base_config, phone_with, wait};
use opendeskphone_sip::AccountConfig;
use opendeskphone_state::{AccountId, Accounts, CallState, Calls, Command, Registration, Reply};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

const SDP: &str = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio 30000 RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=sendrecv\r\n";

#[tokio::test(flavor = "current_thread")]
async fn registration_and_call_follow_a_new_address() {
    let me = Arc::new(Mutex::new(None::<SocketAddr>));
    let me2 = me.clone();
    let server = Server::start(Box::new(move |m: &Msg| match m.method() {
        "REGISTER" => {
            // On the old network the registrar sees the phone behind a NAT.
            let mut m = m.clone();
            for (name, value) in &mut m.headers {
                if name.eq_ignore_ascii_case("via") && value.contains("127.0.0.1:") {
                    *value = value.replace(";rport", ";rport=5999;received=192.0.2.1");
                }
            }
            vec![m.reply(
                200,
                "OK",
                &[("Contact", m.header("Contact").unwrap().to_string())],
                "",
            )]
        }
        "INVITE" => {
            let contact = format!("<sip:200@{}>", me2.lock().unwrap().expect("address set"));
            vec![m.reply(
                200,
                "OK",
                &[
                    ("Contact", contact),
                    ("Content-Type", "application/sdp".into()),
                ],
                SDP,
            )]
        }
        "ACK" => vec![],
        _ => vec![m.reply(200, "OK", &[], "")],
    }))
    .await;
    *me.lock().unwrap() = Some(server.addr);

    let mut cfg = base_config();
    let mut a = AccountConfig::new(AccountId(0), "100", "pw", "127.0.0.1");
    a.primary.port = server.addr.port();
    a.mwi_subscribe = false;
    cfg.accounts.push(a);
    let p = phone_with("100", cfg.clone(), 4000).await;
    let registered = || {
        matches!(
            p.store
                .get::<Accounts>()
                .get(AccountId(0))
                .map(|a| a.registration.clone()),
            Some(Registration::Registered { .. })
        )
    };
    wait("registration", || registered().then_some(())).await;
    let call = match p
        .store
        .send(Command::Dial {
            target: "200".into(),
            account: None,
            path: None,
        })
        .await
    {
        Ok(Reply::Call(id)) => id,
        other => panic!("{other:?}"),
    };
    wait("active", || {
        (p.store.get::<Calls>().get(call).map(|c| c.state.clone()) == Some(CallState::Active))
            .then_some(())
    })
    .await;
    let call_id = server.requests("INVITE")[0]
        .header("Call-ID")
        .unwrap()
        .to_string();

    // Loopback stands in for the new network: the socket stays where it
    // is, and what the phone writes names the new address.
    cfg.local_ip = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
    p.handle.reconfigure(cfg);
    let here = format!("127.0.0.2:{}", p.handle.local_port());
    let names_here = |m: &Msg| {
        m.header("Via").unwrap().contains(&here) && m.header("Contact").unwrap().contains(&here)
    };
    let register = wait("a REGISTER from the new address", || {
        server.requests("REGISTER").into_iter().find(names_here)
    })
    .await;
    assert_ne!(
        register.header("Call-ID"),
        server.requests("REGISTER")[0].header("Call-ID"),
        "a new binding"
    );
    let reinvite = wait("a re-INVITE from the new address", || {
        server
            .requests("INVITE")
            .into_iter()
            .find(|m| m.header("Call-ID") == Some(call_id.as_str()) && names_here(m))
    })
    .await;
    assert!(
        reinvite.body.contains("c=IN IP4 127.0.0.2"),
        "{}",
        reinvite.body
    );
    wait("registration again", || registered().then_some(())).await;
    assert_eq!(
        p.store.get::<Calls>().get(call).map(|c| c.state.clone()),
        Some(CallState::Active)
    );
}
