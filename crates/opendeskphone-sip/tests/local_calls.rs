//! `accept_local_calls`: which calls the phone takes besides those from
//! its registrar, by the address a call comes from.

mod common;

use common::{Msg, Server, base_config, phone_with, wait};
use opendeskphone_sip::{AccountConfig, LocalCalls};
use opendeskphone_state::{AccountId, Accounts, Registration};
use std::net::SocketAddr;
use tokio::net::UdpSocket;

/// Sends an INVITE for `user` to `phone` from `ip`; returns the status
/// of the first response.
async fn invite(ip: &str, phone: SocketAddr, user: &str, n: u32) -> u16 {
    let socket = UdpSocket::bind((ip, 0)).await.unwrap();
    let me = socket.local_addr().unwrap();
    let request = format!(
        "INVITE sip:{user}@{phone} SIP/2.0\r\nVia: SIP/2.0/UDP {me};branch=z9hG4bKlocal{n};rport\r\n\
         Max-Forwards: 70\r\nFrom: <sip:200@{me}>;tag=caller{n}\r\nTo: <sip:{user}@{phone}>\r\n\
         Call-ID: local{n}@test\r\nCSeq: 1 INVITE\r\nContact: <sip:200@{me}>\r\nContent-Length: 0\r\n\r\n"
    );
    socket.send_to(request.as_bytes(), phone).await.unwrap();
    let mut buf = vec![0u8; 4096];
    loop {
        let (len, _) = tokio::time::timeout(
            std::time::Duration::from_secs(8),
            socket.recv_from(&mut buf),
        )
        .await
        .expect("an answer")
        .unwrap();
        let text = String::from_utf8_lossy(&buf[..len]).into_owned();
        let msg = Msg::parse(&text, phone).unwrap();
        let code: u16 = msg.start.split(' ').nth(1).unwrap().parse().unwrap();
        if code != 100 {
            return code;
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn local_calls() {
    let registrar = Server::start(Box::new(|m: &Msg| match m.method() {
        "REGISTER" => vec![m.reply(
            200,
            "OK",
            &[("Contact", m.header("Contact").unwrap().to_string())],
            "",
        )],
        _ => Vec::new(),
    }))
    .await;
    let mut cfg = base_config();
    let mut a = AccountConfig::new(AccountId(0), "100", "pw", "127.0.0.1");
    a.primary.port = registrar.addr.port();
    a.mwi_subscribe = false;
    cfg.accounts.push(a);
    // An account that does not register, with a server of its own.
    let mut b = AccountConfig::new(AccountId(1), "101", "pw", "127.0.0.3");
    b.register = false;
    b.mwi_subscribe = false;
    cfg.accounts.push(b);
    cfg.local_calls = LocalCalls::Refused;
    let p = phone_with("100", cfg.clone(), 40000).await;
    wait("registered", || {
        p.store.read::<Accounts, _>(|a| {
            a.accounts
                .first()
                .is_some_and(|a| matches!(a.registration, Registration::Registered { .. }))
                .then_some(())
        })
    })
    .await;
    let addr: SocketAddr = format!("127.0.0.1:{}", p.handle.local_port())
        .parse()
        .unwrap();

    assert_eq!(invite("127.0.0.2", addr, "100", 1).await, 403);
    assert_eq!(invite("127.0.0.3", addr, "101", 2).await, 403);
    assert_eq!(invite("127.0.0.1", addr, "100", 3).await, 180);

    // The new rule applies once the servers are resolved again.
    cfg.local_calls = LocalCalls::Servers;
    p.handle.reconfigure(cfg);
    let mut n = 4;
    while invite("127.0.0.3", addr, "101", n).await != 180 {
        assert!(n < 40, "calls from the second account's server are refused");
        n += 1;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(invite("127.0.0.2", addr, "100", n + 1).await, 403);
}
